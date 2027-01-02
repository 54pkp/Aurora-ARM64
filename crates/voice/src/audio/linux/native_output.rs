// SPDX-License-Identifier: MIT
//! Exact-stream PCM position to graph-clock bridge. Pure timing code is also
//! compiled for offline Windows tests; only the Linux SDK cfg opens an output.
use crate::audio::{
    PcmTime,
    presented::{ClockedWindow, PresentedQueue, WindowTicket},
};
use crate::codec::FRAME;
use crate::input_processing::PLAYED_WINDOW;
use std::time::Duration;

const RATE: u64 = 48_000;
// The C adapter negotiates at most 16 KiB of one interleaved S16 stereo
// plane. A graph quantum is not the codec's 960-sample mixer frame.
const MAX_QUANTUM: usize = 16_384 / (2 * size_of::<i16>());
const LIMIT: usize = 9_600; // strictly transient, at most 200ms, no persistence
const NS: u64 = 1_000_000_000;
const MAX_CLOCK_AGE: Duration = Duration::from_millis(60);
// Bound *unsubmitted* mix age independently of graph-clock availability.
// Allow even the largest negotiated quantum (~86 ms) plus ordinary jitter,
// but never replay a staged suffix after a longer gap on a still-live route.
const MAX_STAGED_AGE: Duration = Duration::from_millis(120);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Clock {
    observed_ns: u64,
    report_ns: i64,
    ticks: u64,
    delay: i64,
    queued: u64,
    buffered: u64,
    rate_num: u32,
    rate_denom: u32,
}
#[derive(Clone, Copy)]
struct Progress {
    frontier: u64,
    at: PcmTime,
}
#[derive(Clone, Copy, Default)]
struct Submission {
    first: u64,
    ns: u64,
}
#[derive(Default)]
struct Timeline {
    prior: Option<(Clock, PcmTime)>,
    presented: Option<Progress>,
    // Set only by distinct, time-validated reports on this stream.
    queue_end: Option<(u64, bool)>,
    // Monotonic floor of accepted samples already retired by a drain or PCM
    // epoch cut. Pre-cut driver buffers draining later cannot cut a new scope.
    cut_floor: u64,
    // Most recent validated report had an empty stream queue (queued == 0 &&
    // buffered == 0), even when downstream hardware/graph `delay` > 0.
    last_empty: bool,
    // True when `presented` came from an already-empty/early-drained report
    // whose finish time predates `at`; never publish `at` as played time.
    unproven_frontier: bool,
}
fn ns_for_frames(frames: u64) -> Option<u64> {
    frames.checked_mul(NS).map(|n| n / RATE)
}
fn subtract_time(t: PcmTime, delta: Duration) -> Option<PcmTime> {
    Some(PcmTime {
        monotonic: t.monotonic.checked_sub(delta)?,
        wall: t.wall.checked_sub(delta)?,
    })
}
fn elapsed(a: PcmTime, b: PcmTime) -> Option<Duration> {
    let m = a.monotonic.checked_duration_since(b.monotonic)?;
    let w = a.wall.duration_since(b.wall).ok()?;
    (m.abs_diff(w) < Duration::from_millis(5)).then_some(m)
}
impl Timeline {
    fn reset(&mut self) {
        let cut_floor = self.cut_floor;
        *self = Self::default();
        self.cut_floor = cut_floor;
    }

    /// A single end-of-queue observation can be the normal handoff between
    /// two buffers. Two advancing graph reports at the same accepted end
    /// prove an interval with no submitted PCM. Cut once, not on each poll.
    fn cut_drained(&mut self, frontier: u64, accepted: u64) -> bool {
        let empty = self.last_empty || frontier == accepted;
        if accepted <= self.cut_floor {
            if empty {
                self.queue_end = (accepted != 0).then_some((accepted, true));
            }
            return false;
        }
        if !empty {
            self.queue_end = None;
            return false;
        }
        if let Some((position, cut)) = self.queue_end.as_mut()
            && *position == accepted
        {
            if !std::mem::replace(cut, true) {
                self.cut_floor = self.cut_floor.max(accepted);
                return true;
            }
            return false;
        }
        self.queue_end = Some((accepted, false));
        false
    }

    fn observe_frontier(
        &mut self, p: Progress, accepted: u64, staged: &mut StagedFrame,
        stable: &mut usize, history: &mut History, source: &PresentedQueue,
    ) {
        if self.cut_drained(p.frontier, accepted) {
            Self::cut_buffered(staged, stable, history, source);
        } else if !self.unproven_frontier && history.publish(p, source).is_err() {
            // The frontier can arrive after capture armed a new scope. Lose
            // this history, never an unrelated replacement's first receipt.
            history.discard_ticket(source);
            // Losing the scope mapping does not undo a validated observation
            // of an empty queue. Keep that evidence for a subsequent clock
            // loss; otherwise it can replay the unsubmitted pre-gap suffix.
            let queue_end = self.queue_end;
            self.reset();
            self.queue_end = queue_end;
        }
    }

    // This worker can drop unsubmitted samples, but cannot recall samples
    // already accepted by PipeWire or change the call's gain/mute policy.
    fn cut_buffered(
        staged: &mut StagedFrame, stable: &mut usize, history: &mut History,
        source: &PresentedQueue,
    ) {
        if let Some(ticket) = staged.ticket { source.discard_ticket(ticket); }
        staged.reset();
        *stable = 0;
        history.discard_ticket(source);
    }

    fn mark_drained(&mut self, accepted: u64) {
        self.cut_floor = self.cut_floor.max(accepted);
        self.queue_end = (accepted != 0).then_some((accepted, true));
    }

    fn lose_clock(
        &mut self, accepted: u64, staged: &mut StagedFrame, stable: &mut usize,
        history: &mut History, source: &PresentedQueue,
    ) {
        if accepted > self.cut_floor && self.queue_end == Some((accepted, false)) {
            // Last validated frontier reached this exact nonzero submitted
            // end. No new buffer was accepted before its clock disappeared.
            // Break the pre-gap suffix/partial credit once, even under 120ms.
            Self::cut_buffered(staged, stable, history, source);
            self.cut_floor = self.cut_floor.max(accepted);
        } else {
            // An optional clock read failure with buffered (or newer) PCM is
            // not proof of a drain. Drop unproven reference history only.
            history.discard_ticket(source);
        }
        self.reset();
    }

    fn sync_pcm_epoch_at(
        &mut self, current: u64, accepted: u64, epoch: &mut u64, staged: &mut StagedFrame,
        stable: &mut usize, history: &mut History,
    ) {
        if current != *epoch {
            *epoch = current;
            staged.reset();
            history.clear();
            self.reset();
            self.mark_drained(accepted);
            *stable = 0;
            // OutputRetirement::discard_pcm invalidated the source before
            // advancing this epoch. Delayed worker cleanup is local: don't
            // invalidate the new scope already armed by capture on recovery,
            // and never treat pre-cut accepted samples as a new-epoch drain.
        }
    }

    #[cfg(test)]
    fn sync_pcm_epoch(
        &mut self, current: u64, epoch: &mut u64, staged: &mut StagedFrame,
        stable: &mut usize, history: &mut History,
    ) {
        self.sync_pcm_epoch_at(current, 0, epoch, staged, stable, history);
    }

    #[cfg(test)]
    fn sample(
        &mut self,
        c: Clock,
        accepted: u64,
        stamp: u64,
        before: PcmTime,
        after: PcmTime,
    ) -> Result<Option<Progress>, ()> {
        // The graph-only fixtures don't model a newest PCM submission.
        self.sample_submitted(c, accepted, stamp, Submission { first: accepted, ns: stamp }, before, after)
    }

    /// Only a *later* STREAMING report, after the last accepted submission,
    /// can establish a playback frontier. queued/buffered are app frames;
    /// delay and elapsed are graph ticks. No chosen frame is called played
    /// from its successful submission or from an unsupported timebase.
    fn sample_submitted(
        &mut self,
        c: Clock,
        accepted: u64,
        latest_ns: u64,
        bound: Submission,
        before: PcmTime,
        after: PcmTime,
    ) -> Result<Option<Progress>, ()> {
        let report = u64::try_from(c.report_ns).map_err(|_| ())?;
        let age = c.observed_ns.checked_sub(report).ok_or(())?;
        let span = elapsed(after, before).ok_or(())?;
        if report == 0
            || age > MAX_CLOCK_AGE.as_nanos() as u64
            || span > Duration::from_millis(1)
            || c.rate_num == 0
            || c.rate_denom == 0
            || c.delay < 0
        {
            return Err(());
        }
        // No extrapolating a previous report across an xrun/suspend/rate jump.
        let prior_empty = if let Some((old, old_at)) = self.prior {
            let local = elapsed(before, old_at).ok_or(())?;
            let pw_delta = c.observed_ns.checked_sub(old.observed_ns).ok_or(())?;
            if local.as_nanos().abs_diff(u128::from(pw_delta)) > 2_000_000 {
                return Err(());
            }
            if c.rate_num != old.rate_num || c.rate_denom != old.rate_denom || c.delay != old.delay
            {
                return Err(());
            }
            let old_report = u64::try_from(old.report_ns).map_err(|_| ())?;
            if report == old_report {
                if c.ticks != old.ticks {
                    return Err(());
                }
                return Ok(None);
            }
            let delta = report.checked_sub(old_report).ok_or(())?;
            let ticks = c.ticks.checked_sub(old.ticks).ok_or(())?;
            let ticks_ns = (u128::from(ticks) * u128::from(c.rate_num) * u128::from(NS))
                / u128::from(c.rate_denom);
            if ticks == 0
                || delta > MAX_CLOCK_AGE.as_nanos() as u64
                || ticks_ns.abs_diff(u128::from(delta)) > 2_000_000
            {
                return Err(());
            }
            old.queued == 0 && old.buffered == 0
        } else {
            self.prior = Some((c, before));
            return Ok(None);
        };
        self.prior = Some((c, before));
        // No accepted media newer than the time report; otherwise the
        // sample total and the graph snapshot are not a common observation.
        if latest_ns == 0 || report <= latest_ns {
            return Ok(None);
        }
        let delay = u128::from(u64::try_from(c.delay).map_err(|_| ())?);
        let graph_elapsed = (u128::from(age) * u128::from(c.rate_denom))
            / (u128::from(c.rate_num) * u128::from(NS));
        // Never extrapolate past the reported graph delay into unmeasured age:
        // anchor the frontier timestamp at report_ns + min(age, delay) so a
        // late non-RT poll cannot erroneously advance the played timestamp.
        let (remaining, unaccounted_ns) = if graph_elapsed <= delay {
            (delay - graph_elapsed, 0u64)
        } else {
            let delay_ns = delay
                .checked_mul(u128::from(c.rate_num))
                .ok_or(())?
                .checked_mul(u128::from(NS))
                .ok_or(())?
                / u128::from(c.rate_denom);
            let extra = u128::from(age).saturating_sub(delay_ns);
            (0, u64::try_from(extra).map_err(|_| ())?)
        };
        let graph_frames = remaining
            .checked_mul(u128::from(c.rate_num))
            .ok_or(())?
            .checked_mul(u128::from(RATE))
            .ok_or(())?
            .div_ceil(u128::from(c.rate_denom));
        let pending = c
            .queued
            .checked_add(c.buffered)
            .ok_or(())?
            .checked_add(u64::try_from(graph_frames).map_err(|_| ())?)
            .ok_or(())?;
        if pending > LIMIT as u64 {
            return Err(());
        }
        let Some(frontier) = accepted.checked_sub(pending) else {
            return Ok(None);
        };
        if frontier > bound.first {
            // A later short queue return cannot move the start of a burst
            // forward and hide an impossible frontier inside an earlier buffer.
            let played_ns = c.observed_ns.checked_sub(unaccounted_ns).ok_or(())?;
            let since_submit = played_ns.checked_sub(bound.ns).ok_or(())?;
            if u128::from(frontier - bound.first) * u128::from(NS)
                > (u128::from(since_submit) + 2_000_000) * u128::from(RATE)
            {
                if self.presented.is_some() {
                    // This live clock contradicted its submission boundary.
                    // Drop the suspect overlap through the usual loss path.
                    return Err(());
                }
                // No anchor yet: a fresh pair may still prove this media.
                self.prior = None;
                return Ok(None);
            }
        }
        // The exact stream clock sample was taken between before/after.
        // The measured sub-ms bracket bounds our local monotonic/wall map.
        let half = span / 2;
        let observed = PcmTime {
            monotonic: before.monotonic + half,
            wall: before.wall + half,
        };
        let at = subtract_time(observed, Duration::from_nanos(unaccounted_ns)).ok_or(())?;
        let queue_empty = c.queued == 0 && c.buffered == 0;
        let drained = queue_empty || frontier == accepted;
        let mut unproven = false;
        if let Some(prior) = self.presented {
            let advanced = frontier.checked_sub(prior.frontier).ok_or(())?;
            let dt = elapsed(at, prior.at).ok_or(())?;
            if dt > MAX_CLOCK_AGE {
                return Err(());
            }
            let adv_ns = ns_for_frames(advanced).ok_or(())?;
            let dt_ns = dt.as_nanos() as u64;
            // A jump larger than clock elapsed (with measured bracket/quantum
            // tolerance) means dropped/reset frames, not observed playback.
            if adv_ns > dt_ns + 2_000_000 {
                return Err(());
            }
            let resuming_from_cut = self.cut_floor != 0
                && accepted > self.cut_floor
                && prior.frontier <= self.cut_floor;
            if !drained {
                // While audio remains queued/buffered, a stalled or under-advancing
                // frontier means PipeWire dropped render cycles or paused; never
                // carry the old frontier forward to a newer timestamp.
                if !resuming_from_cut && adv_ns.abs_diff(dt_ns) > 2_000_000 {
                    return Err(());
                }
            } else if prior_empty || adv_ns + 2_000_000 < dt_ns {
                // The stream already ran dry before `at`; do not publish `at` as
                // the played time of samples that finished earlier.
                unproven = true;
            }
        } else if drained && (prior_empty || pending == 0) {
            // Without a prior live frontier, an already-empty queue (or zero
            // pending frames) cannot prove when the last sample actually played.
            unproven = true;
        }
        let p = Progress { frontier, at };
        self.last_empty = queue_empty;
        self.unproven_frontier = unproven;
        self.presented = Some(p);
        Ok(Some(p))
    }
}

/// Fixed scratch history contains only accepted samples of the identical
/// active scope, not mixer pulls, pre-proof silence or the system sink.
struct History {
    samples: [i16; LIMIT],
    ticket: Option<WindowTicket>,
    start: u64,
    end: u64,
    last_published: Option<u64>,
}
impl Default for History {
    fn default() -> Self {
        Self {
            samples: [0; LIMIT],
            ticket: None,
            start: 0,
            end: 0,
            last_published: None,
        }
    }
}
impl History {
    fn clear(&mut self) {
        self.samples.fill(0);
        self.ticket = None;
        self.start = 0;
        self.end = 0;
        self.last_published = None;
    }
    fn discard_ticket(&mut self, source: &PresentedQueue) {
        if let Some(ticket) = self.ticket {
            source.discard_ticket(ticket);
        }
        self.clear();
    }
    fn append(&mut self, first: u64, ticket: Option<WindowTicket>, stereo: &[i16]) {
        let Some(ticket) = ticket else {
            self.clear();
            return;
        };
        if stereo.len() % 2 != 0 || stereo.len() / 2 > MAX_QUANTUM {
            self.clear();
            return;
        }
        if !self.ticket.is_some_and(|old| old.same_scope(ticket)) || self.end != first {
            self.clear();
            self.ticket = Some(ticket);
            self.start = first;
            self.end = first;
        }
        for frame in stereo.chunks_exact(2) {
            if frame[0] != frame[1] {
                self.clear();
                return;
            }
            let Some(next) = self.end.checked_add(1) else {
                self.clear();
                return;
            };
            self.samples[(self.end % LIMIT as u64) as usize] = frame[0];
            self.end = next;
            if self.end - self.start > LIMIT as u64 {
                self.start = self.end - LIMIT as u64;
            }
        }
    }
    fn publish(&mut self, p: Progress, q: &PresentedQueue) -> Result<bool, ()> {
        let Some(ticket) = self.ticket else {
            return Ok(false);
        };
        let available = p.frontier.min(self.end);
        let minimum = self.start.checked_add(PLAYED_WINDOW as u64).ok_or(())?;
        if available < minimum {
            return Ok(false);
        }
        // Once a first window is anchored, each following window ends on the
        // same FRAME stride. Overlap contains the previous FIR tail.
        let end = match self.last_published {
            None => minimum + ((available - minimum) / FRAME as u64) * FRAME as u64,
            Some(last) => {
                if available <= last {
                    return Ok(false);
                }
                let count = (available - last) / FRAME as u64;
                if count == 0 {
                    return Ok(false);
                }
                last + count * FRAME as u64
            }
        };
        if end < minimum {
            return Err(());
        }
        let first = end - PLAYED_WINDOW as u64;
        let late =
            Duration::from_nanos(ns_for_frames(p.frontier.checked_sub(end).ok_or(())?).ok_or(())?);
        if late >= MAX_CLOCK_AGE {
            return Err(());
        }
        let ended = subtract_time(p.at, late).ok_or(())?;
        let started = subtract_time(
            ended,
            Duration::from_nanos(ns_for_frames(PLAYED_WINDOW as u64).ok_or(())?),
        )
        .ok_or(())?;
        let pcm = std::array::from_fn(|i| {
            f32::from(self.samples[((first + i as u64) % LIMIT as u64) as usize]) / 32768.0
        });
        if q.publish_clocked(
            ticket,
            ClockedWindow {
                first_sample: first,
                started,
                ended,
                observed: p.at,
            },
            &pcm,
        ) {
            self.last_published = Some(end);
            Ok(true)
        } else {
            Err(())
        }
    }
}

// One exact worker's partially consumed mix. PipeWire may request fewer
// than FRAME samples, so the remaining suffix must have the same PCM epoch
// as the next queue attempt. A cut never gets to consume a fresh mix into
// a buffer that will be zeroed under the old epoch.
struct StagedFrame {
    samples: [f32; FRAME],
    cursor: usize,
    ticket: Option<WindowTicket>,
    epoch: Option<u64>,
    mixed_at: Option<PcmTime>,
}
struct StagedChunk {
    ticket: Option<WindowTicket>,
    contiguous: bool,
    media_ok: bool,
    oldest_mix: Option<PcmTime>,
    cut_stale: bool,
}
fn mix_is_stale(at: PcmTime, mixed_at: PcmTime) -> bool {
    at.monotonic < mixed_at.monotonic || at.exceeds(mixed_at, MAX_STAGED_AGE)
}
impl StagedChunk {
    fn silent() -> Self {
        Self { ticket: None, contiguous: false, media_ok: false, oldest_mix: None, cut_stale: false }
    }
    fn mix_expired(&self, at: PcmTime) -> bool {
        self.oldest_mix.is_some_and(|stamp| mix_is_stale(at, stamp))
    }
    fn reject_stale(
        &mut self, at: PcmTime, staged: &mut StagedFrame, source: &PresentedQueue, pcm: &mut [i16],
    ) -> bool {
        if self.mix_expired(at) {
            // Only unsubmitted bytes are ours to discard. Cut only tickets
            // attached to this stale chunk/suffix, never a newer recovery scope.
            if let Some(ticket) = self.ticket { source.discard_ticket(ticket); }
            if let Some(ticket) = staged.ticket { source.discard_ticket(ticket); }
            staged.reset();
            pcm.fill(0);
            *self = Self { cut_stale: true, ..Self::silent() };
            return true;
        }
        false
    }
}
impl StagedFrame {
    fn new() -> Self {
        Self { samples: [0.0; FRAME], cursor: FRAME, ticket: None, epoch: None, mixed_at: None }
    }
    fn reset(&mut self) {
        self.samples.fill(0.0);
        self.cursor = FRAME;
        self.ticket = None;
        self.epoch = None;
        self.mixed_at = None;
    }
    fn fill(
        &mut self,
        pull: &mut super::Pull,
        signal: &super::Signal,
        source: &PresentedQueue,
        epoch: u64,
        verified: bool,
        pcm: &mut [i16],
    ) -> StagedChunk {
        self.fill_checked(pull, signal, source, epoch, verified, pcm, PcmTime::now)
    }
    fn fill_checked(
        &mut self, pull: &mut super::Pull, signal: &super::Signal, source: &PresentedQueue,
        epoch: u64, verified: bool, pcm: &mut [i16], mut now: impl FnMut() -> PcmTime,
    ) -> StagedChunk {
        // Check the actual worker clock, not merely the supervisor's latest
        // poll: a resumed worker may run first. Do not renew the last receipt
        // with an already stale suffix or consume another frame for it.
        let mut current = || {
            let at = now();
            signal.fail_overdue_pcm(super::Direction::Output, at);
            signal.playback_current(epoch).then_some(at)
        };
        pcm.fill(0);
        if pcm.is_empty() || pcm.len() % 2 != 0 || pcm.len() > MAX_QUANTUM * 2 || !verified {
            self.reset();
            return StagedChunk::silent();
        }
        let Some(started) = current() else {
            self.reset();
            return StagedChunk::silent();
        };
        let cut_stale = self.epoch == Some(epoch) && self.cursor < FRAME
            && self.mixed_at.is_some_and(|stamp| mix_is_stale(started, stamp));
        let stale_ticket = cut_stale.then_some(self.ticket).flatten();
        if self.epoch != Some(epoch) || cut_stale {
            self.reset();
            self.epoch = Some(epoch);
        }
        if let Some(ticket) = stale_ticket {
            // Same verified route, not a new session. Break only the old
            // reference ticket; a newer scope armed for recovery survives.
            source.discard_ticket(ticket);
        }
        let silent = || StagedChunk { cut_stale, ..StagedChunk::silent() };
        let mut result = StagedChunk { contiguous: true, media_ok: true, ..silent() };
        for i in 0..pcm.len() / 2 {
            if self.cursor == FRAME {
                let Some(mixed_at) = current() else {
                    self.reset();
                    pcm.fill(0);
                    return silent();
                };
                // A short suffix may have been fresh at entry but reached
                // its limit while copying. Do not dequeue a fresh codec
                // frame for a quantum we already know cannot be submitted.
                if result.reject_stale(mixed_at, self, source, pcm) {
                    return result;
                }
                self.samples.fill(0.0);
                self.ticket = source.begin_window(); // before Pull, never retrospectively
                let Some(_permit) = signal.admit_playback_callback(epoch) else {
                    self.reset();
                    pcm.fill(0);
                    return silent();
                };
                pull(&mut self.samples);
                // No second stale callback, even if this callback itself
                // caused the cut. The buffer has not been submitted yet.
                let Some(finished) = current() else {
                    self.reset();
                    pcm.fill(0);
                    return silent();
                };
                if mix_is_stale(finished, result.oldest_mix.unwrap_or(mixed_at)) {
                    // Stop filling here, rather than consume more current
                    // mixer data when this entire quantum must be zeroed.
                    if let Some(ticket) = result.ticket { source.discard_ticket(ticket); }
                    if let Some(ticket) = self.ticket { source.discard_ticket(ticket); }
                    self.reset();
                    pcm.fill(0);
                    return StagedChunk { cut_stale: true, ..StagedChunk::silent() };
                }
                self.mixed_at = Some(mixed_at);
                self.cursor = 0;
            }
            if i == 0 {
                result.ticket = self.ticket;
                result.oldest_mix = self.mixed_at;
            } else if !result.ticket.zip(self.ticket).is_some_and(|(a, b)| a.same_scope(b)) {
                result.contiguous = false;
            }
            let x = self.samples[self.cursor];
            self.cursor += 1;
            let x = if x.is_finite() { (x * 32768.0).round() as i16 } else { 0 };
            pcm[i * 2] = x;
            pcm[i * 2 + 1] = x;
        }
        // A cut may also race the copied suffix without another Pull.
        // Keep checks at chunk/callback boundaries rather than per sample;
        // the separate real queue admission checks once more before C.
        let Some(ready) = current() else {
            self.reset();
            pcm.fill(0);
            return silent();
        };
        result.reject_stale(ready, self, source, pcm);
        result
    }
}

// A queue return accounts for its actual frames; it is neither proof of
// presentation nor a complete mixer period. A trickle of tiny requests
// must not keep a pre-stall suffix alive by renewing the watchdog forever.
fn note_completed_mix(signal: &super::Signal, partial: &mut usize, n: usize, at: PcmTime) {
    let total = *partial + n; // n <= MAX_QUANTUM, partial < FRAME
    *partial = total % FRAME;
    let complete = total / FRAME;
    if complete != 0 {
        signal.note_pcm_transfer(at);
        signal.pulse.fetch_add(complete as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

// Per-stream ring, staged suffix, clock timeline and epoch fence shared
// between the real Linux PipeWire worker and offline contract tests.
struct Playout {
    clock: Timeline,
    history: History,
    accepted: u64,
    latest: Submission,
    burst_start: Submission,
    epoch: u64,
    staged: StagedFrame,
    stable_samples: usize,
}

impl Playout {
    fn new(epoch: u64) -> Self {
        Self {
            clock: Timeline::default(),
            history: History::default(),
            accepted: 0,
            latest: Submission::default(),
            burst_start: Submission::default(),
            epoch,
            staged: StagedFrame::new(),
            stable_samples: 0,
        }
    }

    fn sync_epoch(&mut self, signal: &super::Signal) {
        let current = signal.playback_epoch.load(std::sync::atomic::Ordering::Acquire);
        self.clock.sync_pcm_epoch_at(
            current,
            self.accepted,
            &mut self.epoch,
            &mut self.staged,
            &mut self.stable_samples,
            &mut self.history,
        );
    }

    fn observe_clock(
        &mut self,
        reading: Option<(Clock, PcmTime, PcmTime)>,
        source: &PresentedQueue,
    ) {
        if let Some((c, before, after)) = reading {
            // After a cut the counter can include a buffer with no usable
            // submission timestamp. The previous good stamp is only a floor
            // for *future submissions*, not a timing witness for this total.
            let latest_ns = if self.accepted > self.clock.cut_floor { self.latest.ns } else { 0 };
            match self.clock.sample_submitted(c, self.accepted, latest_ns, self.burst_start, before, after) {
                Ok(Some(p)) => {
                    self.clock.observe_frontier(
                        p,
                        self.accepted,
                        &mut self.staged,
                        &mut self.stable_samples,
                        &mut self.history,
                        source,
                    );
                }
                Ok(None) => {}
                Err(()) => self.clock.lose_clock(
                    self.accepted,
                    &mut self.staged,
                    &mut self.stable_samples,
                    &mut self.history,
                    source,
                ),
            }
        } else {
            self.clock.lose_clock(
                self.accepted,
                &mut self.staged,
                &mut self.stable_samples,
                &mut self.history,
                source,
            );
        }
    }

    fn prepare_submit(
        &mut self,
        signal: &super::Signal,
        source: &PresentedQueue,
        before_queue: PcmTime,
        chunk: &mut StagedChunk,
        pcm: &mut [i16],
    ) {
        if signal.playback_epoch.load(std::sync::atomic::Ordering::Acquire) != self.epoch {
            // 1.0.5 cannot return a dequeued buffer. Submit only fresh
            // zeroes, retire its reference history; never replay the old
            // frame suffix. The accepted position still includes silence.
            pcm.fill(0);
            self.staged.reset();
            *chunk = StagedChunk::silent();
            self.stable_samples = 0;
            self.history.clear();
            self.clock.reset();
            self.clock.mark_drained(self.accepted);
        } else {
            chunk.reject_stale(before_queue, &mut self.staged, source, pcm);
            if chunk.cut_stale {
                // Do not assemble a watchdog pulse or AEC overlap from
                // accepted samples on both sides of the discarded gap.
                self.stable_samples = 0;
                self.history.discard_ticket(source);
                self.clock.reset();
                self.clock.mark_drained(self.accepted);
            }
        }
    }

    fn complete_submit(
        &mut self,
        signal: &super::Signal,
        source: &PresentedQueue,
        chunk: &StagedChunk,
        pcm: &[i16],
        frames: usize,
        ns: u64,
        finished: PcmTime,
    ) -> Result<bool, &'static str> {
        // A queued buffer cannot be recalled. Do not let a late
        // queue return become fresh readiness or an AEC receipt.
        signal.fail_overdue_pcm(super::Direction::Output, finished);
        if signal.stopping() {
            return Ok(false);
        }
        let Some(end) = self.accepted.checked_add(frames as u64) else {
            return Err("native playback position overflow");
        };
        // Even when the single admitted queue call succeeds,
        // a late return is not proof of fresh playback. Do not
        // carry its tail or renew a mix receipt after a stall.
        let timely_mix = !chunk.mix_expired(finished);
        let bad_clock = ns == 0 || ns <= self.latest.ns;
        let current_epoch = signal.live()
            && signal.playback_epoch.load(std::sync::atomic::Ordering::Acquire) == self.epoch;
        let starts_history = chunk.ticket.is_some_and(|ticket| {
            !self.history.ticket.is_some_and(|old| old.same_scope(ticket))
        });
        if !timely_mix || bad_clock {
            if let Some(ticket) = chunk.ticket { source.discard_ticket(ticket); }
            // Bytes accepted by the driver cannot be recalled. Don't carry
            // the *unsubmitted* suffix, overlap or partial-period credit over
            // an unorderable return, even when the stream and PCM epoch live on.
            Timeline::cut_buffered(&mut self.staged, &mut self.stable_samples, &mut self.history, source);
            self.clock.reset();
            self.clock.mark_drained(end);
        } else if chunk.media_ok && chunk.contiguous && chunk.ticket.is_some() && current_epoch {
            self.history.append(self.accepted, chunk.ticket, pcm);
        } else if !current_epoch {
            // A policy/channel cut raced the admitted queue call. Drop any
            // remaining old-channel suffix immediately and fence pre-cut
            // samples so they cannot later trigger a new-epoch drain cut.
            self.staged.reset();
            self.history.clear();
            self.clock.reset();
            self.clock.mark_drained(end);
        } else {
            self.history.discard_ticket(source);
            if !chunk.media_ok {
                self.clock.mark_drained(end);
            }
        }
        if !bad_clock {
            self.latest = Submission { first: self.accepted, ns };
            // Replace the bound only once all preceding frames could have
            // played by this submission. Overlapping submissions share the
            // older, stricter bound. Never charge a new epoch/reference for
            // a prior scope's abandoned, possibly dropped buffers.
            let bound = self.burst_start;
            if self.accepted <= self.clock.cut_floor || starts_history
                || u128::from(ns - bound.ns) * u128::from(RATE)
                    >= u128::from(self.accepted - bound.first) * u128::from(NS)
            {
                self.burst_start = self.latest;
            }
        }
        self.accepted = end;
        signal.io_pulse.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if timely_mix && !bad_clock && chunk.media_ok && current_epoch {
            note_completed_mix(signal, &mut self.stable_samples, frames, finished);
        } else {
            self.stable_samples = 0;
        }
        Ok(true)
    }
}

#[cfg(all(target_os = "linux", aurora_pipewire_native))]
mod sdk {
    use super::super::{
        ActiveLink, DUMP_LIMIT, DeviceRoute, Direction, Endpoint, Graph, OutputRetirement,
        PROBE_PERIOD, Pull, STALL, START_PROBE, Signal, Stream, TICK, observe_link,
        output_cancelled, snapshot, snapshot_until,
    };
    use super::*;
    use crate::engine::PresentedReference;
    use std::ffi::c_void;
    use std::ptr::NonNull;
    use std::sync::{
        Arc, Once,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    };
    use std::thread::{self, JoinHandle};
    use std::time::Instant;

    // Only our tiny C ABI, compiled against actual official headers; no
    // Rust reconstruction of opaque pw_stream/pw_time/spa layouts.
    unsafe extern "C" {
        fn aurora_pw_init();
        fn aurora_pw_open(serial: u64, target_node: u32) -> *mut c_void;
        fn aurora_pw_close(s: *mut c_void);
        fn aurora_pw_iterate(s: *mut c_void, timeout_ms: i32) -> i32;
        fn aurora_pw_identity(s: *mut c_void, cookie: *mut u32, node: *mut u32) -> i32;
        fn aurora_pw_clock(s: *mut c_void, out: *mut Clock) -> i32;
        fn aurora_pw_begin(s: *mut c_void, frames: *mut u32) -> i32;
        fn aurora_pw_abort(s: *mut c_void);
        fn aurora_pw_submit(
            s: *mut c_void,
            samples: *const i16,
            frames: u32,
            accepted_ns: *mut u64,
        ) -> i32;
    }
    struct Handle(NonNull<c_void>);
    impl Handle {
        fn open(serial: u64, target_node: u64) -> Option<Self> {
            static INIT: Once = Once::new();
            INIT.call_once(|| unsafe { aurora_pw_init() });
            NonNull::new(unsafe { aurora_pw_open(serial, u32::try_from(target_node).ok()?) })
                .map(Self)
        }
        fn iterate(&mut self) -> bool {
            unsafe { aurora_pw_iterate(self.0.as_ptr(), 20) == 0 }
        }
        fn identity(&mut self) -> Result<Option<(u64, u64)>, ()> {
            let (mut cookie, mut node) = (0, 0);
            match unsafe { aurora_pw_identity(self.0.as_ptr(), &mut cookie, &mut node) } {
                1 => Ok(Some((u64::from(cookie), u64::from(node)))),
                0 => Ok(None),
                _ => Err(()),
            }
        }
        fn clock(&mut self) -> Option<(Clock, PcmTime, PcmTime)> {
            let mut c = Clock::default();
            let before = PcmTime::now();
            let ok = unsafe { aurora_pw_clock(self.0.as_ptr(), &mut c) } == 1;
            let after = PcmTime::now();
            ok.then_some((c, before, after))
        }
        fn begin(&mut self) -> Result<Option<usize>, ()> {
            let mut frames = 0;
            match unsafe { aurora_pw_begin(self.0.as_ptr(), &mut frames) } {
                1 if frames > 0 && frames as usize <= MAX_QUANTUM => Ok(Some(frames as usize)),
                0 => Ok(None),
                _ => Err(()),
            }
        }
        fn abort(&mut self) {
            unsafe { aurora_pw_abort(self.0.as_ptr()) }
        }
        fn submit(&mut self, pcm: &[i16]) -> Result<u64, ()> {
            if pcm.is_empty() || pcm.len() > MAX_QUANTUM * 2 || pcm.len() % 2 != 0 {
                return Err(());
            }
            let mut ns = 0;
            if unsafe {
                aurora_pw_submit(
                    self.0.as_ptr(),
                    pcm.as_ptr(),
                    (pcm.len() / 2) as u32,
                    &mut ns,
                )
            } == 1
            {
                Ok(ns)
            } else {
                Err(())
            }
        }
    }
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { aurora_pw_close(self.0.as_ptr()) }
        }
    }
    // Handle never leaves its owning worker. No unsafe impl Send/Sync.
    struct State {
        signal: Arc<Signal>,
        source: Arc<PresentedQueue>,
        node: AtomicU64,
        cookie: AtomicU64,
    }
    impl State {
        fn retire(&self) {
            self.signal.retire();
            self.source.retire_source();
        }
        fn fail(&self, error: &str) {
            // Close media admission before touching presentation scratch; a
            // fault cannot start a fresh Pull while its source is retiring.
            self.signal.fail(error.to_owned());
            self.source.retire_source();
        }
        fn proof(
            &self,
            graph: &Graph,
            chosen: &Endpoint,
            route: &DeviceRoute,
            follows_default: bool,
        ) -> Result<Option<(u64, u64)>, String> {
            graph.check_route(chosen, route, follows_default)?;
            let node = self.node.load(Ordering::Acquire);
            if node == 0 {
                return Ok(None);
            }
            if self.cookie.load(Ordering::Acquire) != route.instance {
                return Err("PipeWire native output core changed".into());
            }
            let found = graph.stream_linked_at(chosen, std::process::id(), Some(node))?;
            if let Some((node, _)) = found
                && !self
                    .signal
                    .check_wiring(graph, Direction::Output, node, chosen.node)?
            {
                return Ok(None);
            }
            Ok(found)
        }
    }

    fn pump(mut pull: Pull, state: Arc<State>, target: DeviceRoute, target_node: u64) {
        let Some(mut h) = Handle::open(target.serial, target_node) else {
            state.fail("native PipeWire playback open failed");
            return;
        };
        let mut playout = Playout::new(state.signal.playback_epoch.load(Ordering::Acquire));
        let mut pcm = [0i16; MAX_QUANTUM * 2];
        let mut identity = None;
        while !state.signal.stopping() {
            if !h.iterate() {
                state.fail("native PipeWire playback loop stopped");
                break;
            }
            match h.identity() {
                Ok(Some((cookie, node)))
                    if cookie == target.instance
                        && identity.is_none_or(|old| old == (cookie, node)) =>
                {
                    identity = Some((cookie, node));
                    state.cookie.store(cookie, Ordering::Release);
                    state.node.store(node, Ordering::Release);
                }
                Ok(None) if identity.is_none() => continue,
                _ => {
                    state.fail("native PipeWire playback identity lost");
                    break;
                }
            }
            // Policy cut leaves already admitted driver PCM alone but cancels
            // every old scope/ticket and all not-yet-submitted frame suffixes.
            playout.sync_epoch(&state.signal);
            state.signal.fail_overdue_pcm(Direction::Output, PcmTime::now());
            if state.signal.stopping() { break; }
            if state.signal.live() {
                playout.observe_clock(h.clock(), &state.source);
            }
            let n = match h.begin() {
                Ok(Some(n)) => n,
                Ok(None) => continue,
                Err(()) => {
                    state.fail("native output buffer invalid");
                    break;
                }
            };
            let verified = state.signal.live();
            let epoch = playout.epoch;
            let mut chunk = playout.staged.fill(
                &mut pull, &state.signal, &state.source, epoch, verified, &mut pcm[..n * 2],
            );
            // Atomic per-stream admission is held across C queue; discard the
            // pending buffer if the policy changed while filling.
            let Some(_permit) = state.signal.admit_media() else {
                h.abort();
                break;
            };
            let before_queue = PcmTime::now();
            state.signal.fail_overdue_pcm(Direction::Output, before_queue);
            if state.signal.stopping() || (verified && !state.signal.live()) {
                h.abort();
                break;
            }
            playout.prepare_submit(
                &state.signal, &state.source, before_queue, &mut chunk, &mut pcm[..n * 2],
            );
            match h.submit(&pcm[..n * 2]) {
                Ok(ns) => {
                    match playout.complete_submit(
                        &state.signal, &state.source, &chunk, &pcm[..n * 2], n, ns, PcmTime::now(),
                    ) {
                        Ok(true) => {}
                        Ok(false) => break,
                        Err(reason) => {
                            state.fail(reason);
                            break;
                        }
                    }
                }
                Err(()) => {
                    state.fail("native PipeWire buffer submission failed");
                    break;
                }
            }
        }
        state.retire();
    }

    fn supervise(
        chosen: Endpoint,
        route: DeviceRoute,
        follows_default: bool,
        pull: Pull,
        state: Arc<State>,
        ready: mpsc::SyncSender<Result<ActiveLink, String>>,
    ) {
        if state.signal.stopping() {
            let _ = ready.send(Err("native PipeWire output opening cancelled".into()));
            return;
        }
        let io_state = state.clone();
        let actual = route.clone();
        let target_node = chosen.node;
        let Ok(io) = thread::Builder::new()
            .name("voice-native-pw-io".into())
            .spawn(move || pump(pull, io_state, actual, target_node))
        else {
            let _ = ready.send(Err("cannot start native output worker".into()));
            return;
        };
        // Register exactly this worker before any verified callback can run;
        // the shared drop helper then avoids a callback -> supervisor -> I/O
        // join cycle, just as the ordinary pw-cat backend does.
        state.signal.register_io_thread(io.thread().id());
        let mut ready = Some(ready);
        let start = Instant::now();
        let mut next_probe = start;
        let mut link = None;
        let mut last_pulse = 0;
        let mut last_io = 0;
        let mut last_io_at = start;
        let stopped = || {
            state
                .signal
                .fail_overdue_pcm(Direction::Output, PcmTime::now());
            state.signal.stopping()
        };
        while !stopped() && !io.is_finished() {
            if ready.is_some() && start.elapsed() >= STALL + DUMP_LIMIT {
                state.fail("native playback startup timed out");
                break;
            }
            if Instant::now() >= next_probe {
                let probe = snapshot_until(&stopped)
                    .and_then(|g| state.proof(&g, &chosen, &route, follows_default));
                if stopped() {
                    break;
                }
                match observe_link(Direction::Output, link, probe) {
                    Ok(Some(identity)) => {
                        if state.signal.stopping() {
                            break;
                        }
                        if io.is_finished() {
                            state.fail("native playback worker stopped");
                            break;
                        }
                        link = Some(identity);
                        last_pulse = state.signal.pulse.load(Ordering::Relaxed);
                        let proof_at = PcmTime::now();
                        last_io_at = proof_at.monotonic;
                        state.signal.arm_pcm_watch(proof_at);
                        if !state.signal.verify() {
                            break;
                        }
                    }
                    Ok(None) => {}
                    Err(_) if state.signal.stopping() => break,
                    Err(error) => {
                        state.fail(&error);
                        break;
                    }
                }
                next_probe = Instant::now()
                    + if state.signal.live() {
                        PROBE_PERIOD
                    } else {
                        START_PROBE
                    };
            }
            let io_pulse = state.signal.io_pulse.load(Ordering::Relaxed);
            if io_pulse != last_io {
                last_io = io_pulse;
                last_io_at = Instant::now();
            }
            let pulse = state.signal.pulse.load(Ordering::Relaxed);
            if pulse != last_pulse {
                last_pulse = pulse;
                if state.signal.live()
                    && let Some(stream) = link
                    && let Some(tx) = ready.take()
                {
                    let _ = tx.send(Ok(ActiveLink {
                        pid: std::process::id(),
                        stream,
                    }));
                }
            }
            if last_io_at.elapsed() >= STALL {
                state.fail("native playback stopped transferring buffers");
                break;
            }
            thread::park_timeout(TICK);
        }
        if !state.signal.stopping() {
            state.fail("native playback worker stopped");
        }
        state.retire();
        if let Some(tx) = ready.take() {
            let reason = state
                .signal
                .failure()
                .unwrap_or_else(|| "native PipeWire output not verified".into());
            let _ = tx.send(Err(reason));
        }
        let _ = io.join(); // owner teardown; the C loop has a bounded poll
    }

    struct Running {
        route: DeviceRoute,
        chosen: Endpoint,
        follows_default: bool,
        link: Option<ActiveLink>,
        state: Arc<State>,
        worker: Option<JoinHandle<()>>,
    }
    impl Stream for Running {
        fn route(&self) -> Option<DeviceRoute> {
            self.state.signal.live().then(|| self.route.clone())
        }
        fn failure(&self) -> Option<String> {
            self.state
                .signal
                .fail_overdue_pcm(Direction::Output, PcmTime::now());
            self.state.signal.failure()
        }
        fn confirm_output_route(&self, cancelled: &AtomicBool) -> Result<DeviceRoute, String> {
            output_cancelled(cancelled)?;
            if let Some(error) = self.failure() {
                return Err(error);
            }
            let route = self
                .route()
                .ok_or_else(|| "native playback retired before activation".to_owned())?;
            let link = self.link.ok_or("native playback link unconfirmed")?;
            let graph = snapshot_until(|| {
                self.state.signal.stopping() || cancelled.load(Ordering::Acquire)
            });
            output_cancelled(cancelled)?;
            let graph = graph?;
            if let Some(error) = self.failure() {
                return Err(error);
            }
            match self
                .state
                .proof(&graph, &self.chosen, &self.route, self.follows_default)
            {
                Ok(Some(found)) if found == link.stream => {}
                Ok(_) => {
                    let reason = "native playback route changed before activation";
                    self.state.fail(reason);
                    return Err(reason.into());
                }
                Err(reason) => {
                    self.state.fail(&reason);
                    return Err(reason);
                }
            }
            output_cancelled(cancelled)?;
            if let Some(error) = self.failure() {
                return Err(error);
            }
            self.route()
                .ok_or_else(|| "native playback retired before activation".to_owned())?;
            Ok(route)
        }
        fn retire_output(&self) {
            self.state.retire();
            if let Some(worker) = &self.worker {
                worker.thread().unpark();
            }
        }
        fn output_retirement(&self) -> Option<OutputRetirement> {
            let retire = self.state.clone();
            let live = self.state.clone();
            let pcm = self.state.clone();
            let worker = self.worker.as_ref().map(|w| w.thread().clone());
            Some(OutputRetirement::with_clocked_frame_control(
                move || {
                    retire.retire();
                    if let Some(t) = &worker {
                        t.unpark();
                    }
                },
                move || live.signal.live(),
                move || pcm.signal.discard_playback_pcm(),
                self.state.source.clone(),
            ))
        }
    }
    impl Drop for Running {
        fn drop(&mut self) {
            self.retire_output();
            if let Some(worker) = self.worker.take() {
                self.state.signal.join_supervisor(worker);
            }
        }
    }
    pub(super) fn open(
        device: Option<&str>,
        expected: Option<&DeviceRoute>,
        pull: Pull,
        cancelled: &AtomicBool,
    ) -> Result<Box<dyn Stream>, String> {
        output_cancelled(cancelled)?;
        let graph = snapshot(cancelled)?;
        let chosen = graph.pick(Direction::Output, device)?.clone();
        let route = graph.route(&chosen)?;
        // An exhausted-budget hotplug witness cannot open a different
        // default/node between observation and the candidate's graph read.
        if expected.is_some_and(|expected|expected!=&route){
            return Err("observed PipeWire output changed before reopen".into());
        }
        output_cancelled(cancelled)?;
        let follows_default = device.is_none();
        let state = Arc::new(State {
            signal: Arc::new(Signal::default()),
            source: Arc::new(PresentedQueue::new()),
            node: AtomicU64::new(0),
            cookie: AtomicU64::new(0),
        });
        let (tx, rx) = mpsc::sync_channel(1);
        let shared = state.clone();
        let endpoint = chosen.clone();
        let actual = route.clone();
        let worker = thread::Builder::new()
            .name("voice-native-pw-supervisor".into())
            .spawn(move || supervise(endpoint, actual, follows_default, pull, shared, tx))
            .map_err(|e| e.to_string())?;
        let mut running = Running {
            route,
            chosen,
            follows_default,
            link: None,
            state,
            worker: Some(worker),
        };
        let deadline = Instant::now() + STALL + DUMP_LIMIT + TICK;
        loop {
            output_cancelled(cancelled)?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("native PipeWire output setup timed out".into());
            }
            match rx.recv_timeout(TICK.min(remaining)) {
                Ok(Ok(link)) => {
                    output_cancelled(cancelled)?;
                    if let Some(error) = running.failure() {
                        return Err(error);
                    }
                    if running.route().is_none() {
                        return Err("native PipeWire output lost its route during setup".into());
                    }
                    running.link = Some(link);
                    return Ok(Box::new(running));
                }
                Ok(Err(reason)) => return Err(reason),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("native output stopped during setup".into());
                }
            }
        }
    }
}

#[cfg(all(target_os = "linux", aurora_pipewire_native))]
pub(super) fn open(
    device: Option<&str>,
    expected: Option<&super::DeviceRoute>,
    pull: super::Pull,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Result<Box<dyn super::Stream>, String> {
    sdk::open(device, expected, pull, cancelled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        engine::{InputCaptureContext, PresentedReference, PresentedScope},
        ptt::{PadCall, PadTarget},
    };
    fn scope(revision: u64) -> PresentedScope {
        PresentedScope {
            capture: InputCaptureContext {
                call: PadCall {
                    owner: 1,
                    epoch: 2,
                    generation: 3,
                    target: PadTarget::Friend(4),
                },
                setup: 5,
                settings_revision: 6,
                capture_revision: 7,
            },
            permission: 8,
            key_epoch: 9,
            input_device: (10, 11),
            output_device: (12, 11),
            output_generation: 13,
            receive_revision: revision,
            tap_generation: 15,
            selection: 16,
        }
    }
    fn at(base: PcmTime, ms: u64) -> PcmTime {
        let delta = Duration::from_millis(ms);
        PcmTime {
            monotonic: base.monotonic + delta,
            wall: base.wall + delta,
        }
    }
    fn report(ms: u64) -> Clock {
        let ns = 1_000_000_000 + ms * 1_000_000;
        Clock {
            observed_ns: ns,
            report_ns: ns as i64,
            ticks: 48_000 + ms * 24,
            delay: 240,
            queued: 960,
            buffered: 480,
            rate_num: 1,
            rate_denom: 24_000,
        }
    }

    #[test]
    fn w52_native_staged_suffix_never_consumes_a_new_epoch_or_retired_callback() {
        use super::super::{Pull, Signal};
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        let signal = Arc::new(Signal::default());
        assert!(signal.verify());
        let q = PresentedQueue::new();
        assert!(q.attach_once());
        assert!(q.arm_scope(scope(14)));
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let mut pull: Pull = Box::new(move |out| {
            let value = [0.25, -0.25, 0.125, -0.125][count.fetch_add(1, Ordering::Relaxed)];
            out.fill(value);
        });
        let mut staged = StagedFrame::new();
        let mut pcm = [0; FRAME * 2];
        let first = staged.fill(&mut pull, &signal, &q, 0, true, &mut pcm[..FRAME]);
        assert!(first.media_ok);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(pcm[..FRAME].iter().all(|&v| v == 8192));
        signal.discard_playback_pcm();
        assert!(q.arm_scope(scope(15)));
        let old = staged.fill(&mut pull, &signal, &q, 0, true, &mut pcm);
        assert!(!old.media_ok && old.ticket.is_none());
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(pcm.iter().all(|&v| v == 0));
        let next = staged.fill(&mut pull, &signal, &q, 1, true, &mut pcm);
        assert!(next.media_ok && next.contiguous);
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert!(pcm.iter().all(|&v| v == -8192));
        assert!(!first.ticket.unwrap().same_scope(next.ticket.unwrap()));
        // Direct new-epoch fill must discard a still-staged old suffix even
        // without a prior old-epoch fill. Distinct samples detect leakage.
        assert!(staged.fill(&mut pull, &signal, &q, 1, true, &mut pcm[..FRAME]).media_ok);
        assert!(pcm[..FRAME].iter().all(|&v| v == 4096));
        signal.discard_playback_pcm();
        assert!(q.arm_scope(scope(16)));
        let direct = staged.fill(&mut pull, &signal, &q, 2, true, &mut pcm);
        assert!(direct.media_ok);
        assert_eq!(calls.load(Ordering::Relaxed), 4);
        assert!(pcm.iter().all(|&v| v == -4096));
        signal.retire();
        let retired = staged.fill(&mut pull, &signal, &q, 2, true, &mut pcm);
        assert!(!retired.media_ok);
        assert_eq!(calls.load(Ordering::Relaxed), 4);
        assert!(pcm.iter().all(|&v| v == 0));

        let replacement = Signal::default();
        assert!(replacement.verify());
        let fresh_source = PresentedQueue::new();
        assert!(fresh_source.attach_once());
        assert!(fresh_source.arm_scope(scope(17)));
        let mut fresh = StagedFrame::new();
        let mut fresh_pull: Pull = Box::new(|out| out.fill(0.75));
        let accepted = fresh.fill(&mut fresh_pull, &replacement, &fresh_source, 0, true, &mut pcm);
        assert!(accepted.media_ok && accepted.contiguous);
        assert!(pcm.iter().all(|&v| v == 24576));
        assert!(signal.admit_playback_callback(2).is_none());
        assert!(replacement.playback_current(0));
    }

    #[test]
    fn w52_native_cut_inside_second_pull_zeros_entire_unsubmitted_chunk() {
        use super::super::{Pull, Signal};
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        let signal = Arc::new(Signal::default());
        assert!(signal.verify());
        let q = PresentedQueue::new();
        assert!(q.attach_once());
        assert!(q.arm_scope(scope(14)));
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let cut = signal.clone();
        let mut pull: Pull = Box::new(move |out| {
            out.fill(0.5);
            if count.fetch_add(1, Ordering::Relaxed) == 1 {
                cut.discard_playback_pcm();
            }
        });
        let mut staged = StagedFrame::new();
        let mut pcm = [0; FRAME * 2];
        assert!(staged.fill(&mut pull, &signal, &q, 0, true, &mut pcm[..FRAME]).media_ok);
        // Includes the remaining half of old frame and the next Pull. The
        // latter retires its epoch before queue; neither half may escape.
        let invalid = staged.fill(&mut pull, &signal, &q, 0, true, &mut pcm);
        assert!(!invalid.media_ok && invalid.ticket.is_none());
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert!(pcm.iter().all(|&v| v == 0));
        assert!(staged.fill(&mut pull, &signal, &q, 1, true, &mut pcm).media_ok);
        assert_eq!(calls.load(Ordering::Relaxed), 3);
        assert!(pcm.iter().all(|&v| v == 16384));
    }

    #[test]
    fn w52_duplex_variable_quantum_crosses_codec_frames_without_drops_or_extra_pulls() {
        use super::super::{Pull, Signal};
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        let signal = Signal::default();
        assert!(signal.verify());
        let q = PresentedQueue::new();
        assert!(q.attach_once() && q.arm_scope(scope(14)));
        let called = Arc::new(AtomicUsize::new(0));
        let count = called.clone();
        let mut pull: Pull = Box::new(move |out| {
            assert_eq!(out.len(), FRAME);
            let start = count.fetch_add(1, Ordering::Relaxed) * FRAME;
            for (i, v) in out.iter_mut().enumerate() { *v = (start + i + 1) as f32 / 32768.0; }
        });
        let mut staged = StagedFrame::new();
        let mut pcm = [0i16; MAX_QUANTUM * 2];
        let mut total = 0;
        let mut history = History::default();
        for n in [1, 127, 480, 960, 1024, 2048, 4096, 73] {
            pcm.fill(-9);
            let admitted = staged.fill(&mut pull, &signal, &q, 0, true, &mut pcm[..n * 2]);
            assert!(admitted.media_ok && admitted.contiguous && admitted.ticket.is_some());
            for (i, stereo) in pcm[..n * 2].chunks_exact(2).enumerate() {
                assert_eq!(stereo, &[(total + i + 1) as i16; 2]);
            }
            assert!(pcm[n * 2..].iter().all(|&v| v == -9));
            history.append(total as u64, admitted.ticket, &pcm[..n * 2]);
            total += n;
            assert_eq!(history.end, total as u64);
            assert_eq!(history.start, 0);
            assert_eq!(called.load(Ordering::Relaxed), total.div_ceil(FRAME));
        }
        for n in [0, 3, MAX_QUANTUM * 2 + 2] {
            let mut invalid = vec![-1; n];
            assert!(!staged.fill(&mut pull, &signal, &q, 0, true, &mut invalid).media_ok);
            assert!(invalid.iter().all(|&v| v == 0));
        }
        assert_eq!(called.load(Ordering::Relaxed), total.div_ceil(FRAME));
    }

    #[test]
    fn w52_duplex_proven_empty_retires_suffix_and_echo_once_without_retiring_the_route() {
        use super::super::{Pull, Signal};
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        let signal = Signal::default();
        assert!(signal.verify());
        let q = PresentedQueue::new();
        assert!(q.attach_once() && q.arm_scope(scope(14)));
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let mut pull: Pull = Box::new(move |out| {
            let values = [0.25f32, -0.5];
            out.fill(values[count.fetch_add(1, Ordering::Relaxed)]);
        });
        let mut staged = StagedFrame::new();
        let mut pcm = [0i16; 256 * 2];
        let part = staged.fill(&mut pull, &signal, &q, 0, true, &mut pcm);
        let t = part.ticket.unwrap();
        let mut history = History::default();
        history.append(0, Some(t), &pcm);
        let mut stable = 256;
        let base = PcmTime::now();
        let mut clock = Timeline::default();
        let observe = |ms, clock: &mut Timeline, staged: &mut StagedFrame,
                           history: &mut History, stable: &mut usize| {
            let mut c = report(ms);
            c.delay=0; c.queued=0; c.buffered=0;
            let stamp=at(base,ms);
            if let Some(p) = clock.sample(c, 256, 999_000_000, stamp, stamp).unwrap() {
                clock.observe_frontier(p, 256, staged, stable, history, &q);
            }
        };
        for ms in [0,20,20] {
            observe(ms,&mut clock,&mut staged,&mut history,&mut stable);
            assert_eq!(staged.cursor,256);
            assert!(q.begin_window().unwrap().same_scope(t));
        }
        observe(40,&mut clock,&mut staged,&mut history,&mut stable);
        assert_eq!((staged.cursor, stable, history.end), (FRAME, 0, 0));
        assert!(q.begin_window().is_none());
        // Refill under existing authorization. Further dry reports for this
        // position must not revoke the newly armed scope again.
        assert!(q.arm_scope(scope(14)));
        let fresh=q.begin_window().unwrap();
        assert!(!fresh.same_scope(t));
        observe(60,&mut clock,&mut staged,&mut history,&mut stable);
        assert!(q.begin_window().unwrap().same_scope(fresh));
        assert!(signal.playback_current(0));
        assert!(staged.fill(&mut pull,&signal,&q,0,true,&mut pcm).media_ok);
        assert!(pcm.iter().all(|&v| v == -16384));
        assert_eq!(calls.load(Ordering::Relaxed),2);
        signal.retire();
        assert!(!staged.fill(&mut pull,&signal,&q,0,true,&mut pcm).media_ok);
        assert!(pcm.iter().all(|&v| v == 0));
    }

    #[test]
    fn w52_duplex_older_than_continuity_limit_cannot_pull_again_or_renew_readiness() {
        use super::super::{Pull, Signal};
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        for suspend in [false, true] {
            for during_fill in [false, true] {
                let signal = Signal::default();
                let base = PcmTime::now();
                signal.arm_pcm_watch(base);
                assert!(signal.verify());
                let mut late = at(base, 250);
                if suspend { late.monotonic = base.monotonic; }
                let q = PresentedQueue::new();
                let mut staged = StagedFrame::new();
                let calls = Arc::new(AtomicUsize::new(0));
                let count = calls.clone();
                let mut pull: Pull = Box::new(move |out| {
                    count.fetch_add(1, Ordering::Relaxed); out.fill(0.5);
                });
                let mut pcm = [1; MAX_QUANTUM * 2];
                assert!(staged.fill_checked(&mut pull,&signal,&q,0,true,&mut pcm[..128],
                    ||base).media_ok);
                let mut checks=0;
                let refused = staged.fill_checked(&mut pull,&signal,&q,0,true,&mut pcm, || {
                    checks+=1;
                    if during_fill && checks<=2 {base} else {late}
                });
                assert!(!refused.media_ok && refused.ticket.is_none());
                assert!(pcm.iter().all(|&v| v == 0));
                assert!(signal.stopping() && !signal.playback_current(0));
                assert_eq!(calls.load(Ordering::Relaxed),if during_fill {2} else {1});
                assert!(signal.pcm_overdue(late)); // no late return rearmed the watch
            }
        }
    }

    #[test]
    fn w52_m24z_native_aged_suffix_recovers_same_route_without_clock_or_catchup() {
        use super::super::{Pull, Signal};
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        for wall_only in [false, true] {
            let base = PcmTime::now();
            let signal = Signal::default();
            signal.arm_pcm_watch(base);
            assert!(signal.verify());
            let q = PresentedQueue::new();
            assert!(q.attach_once() && q.arm_scope(scope(14)));
            let calls = Arc::new(AtomicUsize::new(0));
            let count = calls.clone();
            let mut pull: Pull = Box::new(move |out| {
                assert_eq!(out.len(), FRAME);
                out.fill([0.25, -0.5][count.fetch_add(1, Ordering::Relaxed)]);
            });
            let mut staged = StagedFrame::new();
            let mut pcm = [0i16; 256 * 2];
            let first = staged.fill_checked(&mut pull, &signal, &q, 0, true, &mut pcm, || base);
            let old = first.ticket.unwrap();
            // A legitimate large graph quantum can leave a live suffix at 86 ms.
            let later = |ms| {
                let mut at = at(base, ms);
                if wall_only { at.monotonic = base.monotonic; }
                at
            };
            let ordinary = staged.fill_checked(
                &mut pull, &signal, &q, 0, true, &mut pcm, || later(86),
            );
            assert!(ordinary.media_ok && !ordinary.cut_stale);
            assert!(pcm.iter().all(|&v| v == 8192));
            assert_eq!(calls.load(Ordering::Relaxed), 1);
            // At the local age limit (well before the whole-stream watchdog),
            // discard the remainder, not the authorization or fresh Pull.
            let recovered = staged.fill_checked(
                &mut pull, &signal, &q, 0, true, &mut pcm, || later(120),
            );
            assert!(recovered.media_ok && recovered.cut_stale && recovered.ticket.is_none());
            assert_eq!(calls.load(Ordering::Relaxed), 2);
            assert!(pcm.iter().all(|&v| v == -16384));
            assert!(signal.playback_current(0) && !signal.pcm_overdue(later(120)));
            assert!(q.arm_scope(scope(14)));
            assert!(!q.begin_window().unwrap().same_scope(old));
            let next = staged.fill_checked(
                &mut pull, &signal, &q, 0, true, &mut pcm, || later(140),
            );
            assert!(next.media_ok && !next.cut_stale);
            assert_eq!(calls.load(Ordering::Relaxed), 2);
            assert!(pcm.iter().all(|&v| v == -16384));
        }
    }

    #[test]
    fn w52_m24z_native_stall_during_fill_or_before_queue_never_submits_aged_mix() {
        use super::super::{Pull, Signal};
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        for during_fill in [false, true] {
            let base = PcmTime::now();
            let late = at(base, 120);
            let signal = Signal::default();
            signal.arm_pcm_watch(base);
            assert!(signal.verify());
            let q = PresentedQueue::new();
            assert!(q.attach_once() && q.arm_scope(scope(14)));
            let calls = Arc::new(AtomicUsize::new(0));
            let count = calls.clone();
            let mut pull: Pull = Box::new(move |out| {
                let call = count.fetch_add(1, Ordering::Relaxed);
                out.fill(if call == 0 { 0.5 } else { -0.25 });
            });
            let mut staged = StagedFrame::new();
            let mut pcm = [0i16; FRAME * 2];
            let mut checks = 0;
            let mut chunk = staged.fill_checked(
                &mut pull, &signal, &q, 0, true, &mut pcm[..FRAME], || {
                    checks += 1;
                    if during_fill && checks > 2 { late } else { base }
                },
            );
            if !during_fill {
                assert!(chunk.media_ok && !chunk.mix_expired(at(base, 119)));
                assert!(chunk.mix_expired(late));
                chunk.reject_stale(late, &mut staged, &q, &mut pcm[..FRAME]);
            }
            assert!(!chunk.media_ok && chunk.cut_stale && chunk.ticket.is_none());
            assert!(pcm[..FRAME].iter().all(|&v| v == 0));
            assert_eq!(calls.load(Ordering::Relaxed), 1);
            assert_eq!(staged.cursor, FRAME);
            assert!(signal.playback_current(0));
            assert_eq!(signal.pulse.load(Ordering::Relaxed), 0);
            assert!(staged.fill_checked(
                &mut pull, &signal, &q, 0, true, &mut pcm, || at(base, 140),
            ).media_ok);
            assert_eq!(calls.load(Ordering::Relaxed), 2);
            assert!(pcm.iter().all(|&v| v == -8192));
        }
    }

    #[test]
    fn w52_m25g_expired_prefix_does_not_dequeue_the_next_fresh_mix() {
        use super::super::{Pull, Signal};
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        for left in [1, 17, FRAME - 1] {
            let signal = Signal::default();
            assert!(signal.verify());
            let q = PresentedQueue::new();
            assert!(q.attach_once() && q.arm_scope(scope(14)));
            let called = Arc::new(AtomicUsize::new(0));
            let calls = called.clone();
            let mut pull: Pull = Box::new(move |out| {
                let n = calls.fetch_add(1, Ordering::Relaxed);
                out.fill([0.25, -0.5][n]);
            });
            let base = PcmTime::now();
            let mut staged = StagedFrame::new();
            let mut pcm = [0i16; FRAME * 2];
            assert!(staged.fill_checked(&mut pull, &signal, &q, 0, true,
                &mut pcm[..(FRAME - left) * 2], || base).media_ok);
            let mut read = 0;
            let gap = staged.fill_checked(&mut pull, &signal, &q, 0, true,
                &mut pcm[..(left + 1) * 2], || {
                    read += 1;
                    at(base, if read == 1 { 119 } else { 120 })
                });
            assert!(gap.cut_stale && !gap.media_ok && gap.ticket.is_none());
            assert!(pcm[..(left + 1) * 2].iter().all(|&x| x == 0));
            assert_eq!(called.load(Ordering::Relaxed), 1);
            assert!(signal.playback_current(0) && q.begin_window().is_none());
            assert!(q.arm_scope(scope(14)));
            let next = staged.fill_checked(&mut pull, &signal, &q, 0, true, &mut pcm,
                || at(base, 121));
            assert!(next.media_ok && next.contiguous && next.ticket.is_some());
            assert_eq!(called.load(Ordering::Relaxed), 2);
            assert!(pcm.iter().all(|&x| x == -16384));
        }
    }

    #[test]
    fn w52_duplex_short_queue_trickle_cannot_renew_an_unfinished_mix_period() {
        use super::super::{Direction, Signal};
        use std::sync::atomic::Ordering;
        let base = PcmTime::now();
        let old = Signal::default();
        assert!(old.verify());
        old.arm_pcm_watch(base);
        let mut partial = 0;
        for ms in [60, 120, 180, 249] {
            note_completed_mix(&old, &mut partial, 1, at(base, ms));
        }
        assert_eq!((partial, old.pulse.load(Ordering::Relaxed)), (4, 0));
        old.fail_overdue_pcm(Direction::Output, at(base, 250));
        assert!(!old.live());
        let fresh = Signal::default();
        assert!(fresh.verify());
        fresh.arm_pcm_watch(base);
        let mut partial = 0;
        for (ms, n) in [(10, 479), (20, 480), (21, 1), (55, 4096)] {
            note_completed_mix(&fresh, &mut partial, n, at(base, ms));
        }
        assert_eq!((partial, fresh.pulse.load(Ordering::Relaxed)), (256, 5));
        assert!(!fresh.pcm_overdue(at(base, 304)));
        assert!(fresh.pcm_overdue(at(base, 305)));
    }

    #[test]
    fn w52_native_played_frontier_needs_later_clock_and_distinct_graph_units() {
        let base = PcmTime::now();
        let mut timeline = Timeline::default();
        assert!(
            timeline
                .sample(report(0), 4000, 999_000_000, base, base)
                .unwrap()
                .is_none()
        );
        // A same-time acceptance does not prove any played data.
        assert!(
            timeline
                .sample(report(20), 4000, 1_020_000_000, at(base, 20), at(base, 20))
                .unwrap()
                .is_none()
        );
        let p = timeline
            .sample(report(40), 4960, 1_039_000_000, at(base, 40), at(base, 40))
            .unwrap()
            .unwrap();
        // 960 queued + 480 buffered in 48k domain; 240 graph ticks
        // at 24k are 480 application frames, not 240.
        assert_eq!(p.frontier, 3040);
        let mut next = report(60);
        next.observed_ns += 1_000_000;
        let p = timeline
            .sample(next, 5920, 1_059_000_000, at(base, 61), at(base, 61))
            .unwrap()
            .unwrap();
        assert_eq!(p.frontier, 4048); // 24 elapsed graph ticks => 48 app frames
    }

    #[test]
    fn w52_native_clock_rejects_stale_jump_rate_delay_and_ambiguous_local_clock() {
        let base = PcmTime::now();
        for kind in 0..7 {
            let mut timeline = Timeline::default();
            assert!(
                timeline
                    .sample(report(0), 4000, 999_000_000, base, base)
                    .unwrap()
                    .is_none()
            );
            let mut next = report(20);
            let mut time = at(base, 20);
            match kind {
                0 => next.report_ns -= 100_000_000,
                1 => next.ticks += 10_000,
                2 => next.rate_denom = 48_000,
                3 => next.delay = -1,
                4 => time.wall += Duration::from_secs(1),
                5 => {
                    next.observed_ns += 100_000_000;
                    next.report_ns += 100_000_000;
                }
                6 => next.queued = u64::MAX,
                _ => unreachable!(),
            }
            assert!(
                timeline
                    .sample(next, 4960, 1_019_000_000, time, time)
                    .is_err(),
                "kind {kind}"
            );
        }
    }

    #[test]
    fn w52_m26o_short_clock_gap_drops_old_suffix_once_preserving_mixer_level() {
        use super::super::{Pull, Signal};
        for invalid_report in [false, true] {
            for level in [0.0f32, 0.25] {
                let signal = Signal::default();
                assert!(signal.verify());
                let q = PresentedQueue::new();
                assert!(q.attach_once() && q.arm_scope(scope(14)));
                let mut staged = StagedFrame::new();
                let mut history = History::default();
                let mut stable = 0;
                let mut pcm = [0i16; 256 * 2];
                let base = PcmTime::now();
                let mut old: Pull = Box::new(|out| out.fill(0.75));
                let part = staged.fill_checked(&mut old, &signal, &q, 0, true, &mut pcm, || base);
                assert!(part.media_ok && pcm.iter().all(|&v| v == 24576));
                history.append(0, part.ticket, &pcm);
                note_completed_mix(&signal, &mut stable, 256, base);
                let mut clock = Timeline::default();
                for ms in [0, 20] {
                    let mut c = report(ms);
                    c.queued = 0; c.buffered = 0; c.delay = 0;
                    let t = at(base, ms);
                    if let Some(p) = clock.sample(c, 256, 999_000_000, t, t).unwrap() {
                        clock.observe_frontier(p, 256, &mut staged, &mut stable, &mut history, &q);
                    }
                }
                assert!(clock.presented.is_some());
                assert_eq!((staged.cursor, stable, history.end), (256, 256, 256));
                assert!(q.arm_scope(scope(15))); // capture may rearm before a late gap notification
                let fresh = q.begin_window().unwrap();
                if invalid_report {
                    let mut bad = report(21);
                    bad.rate_num = 0;
                    let t = at(base, 21);
                    assert!(clock.sample(bad, 256, 999_000_000, t, t).is_err());
                } // otherwise the native handle has no clock report at all
                clock.lose_clock(256, &mut staged, &mut stable, &mut history, &q);
                assert_eq!((staged.cursor, stable, history.end), (FRAME, 0, 0));
                assert!(q.begin_window().unwrap().same_scope(fresh));
                let mut restored: Pull = Box::new(move |out| out.fill(level));
                let t = at(base, 23);
                let first = staged.fill_checked(&mut restored, &signal, &q, 0, true, &mut pcm, || t);
                assert!(first.media_ok && first.ticket.unwrap().same_scope(fresh));
                assert!(pcm.iter().all(|&v| v == (level * 32768.0) as i16));
                note_completed_mix(&signal, &mut stable, 256, t);
                // Continued clock unavailability must not repeatedly drop
                // the new mixer suffix or prevent non-clocked playback.
                clock.lose_clock(256, &mut staged, &mut stable, &mut history, &q);
                assert_eq!((staged.cursor, stable), (256, 256));
                let mut no_pull: Pull = Box::new(|_| panic!("unexpected second pull"));
                assert!(staged.fill_checked(&mut no_pull, &signal, &q, 0, true, &mut pcm, || t).media_ok);
                assert!(pcm.iter().all(|&v| v == (level * 32768.0) as i16));
            }
        }
    }

    #[test]
    fn w52_m26o_clock_loss_without_still_empty_frontier_keeps_valid_pcm() {
        use super::super::{Pull, Signal};
        // Last report either had pending samples or was followed by another
        // accepted submission. A transient clock query cannot invent a gap.
        for (pending, accepted_now) in [(128u64, 256u64), (0, 384)] {
            let signal = Signal::default();
            assert!(signal.verify());
            let q = PresentedQueue::new();
            assert!(q.attach_once() && q.arm_scope(scope(14)));
            let mut staged = StagedFrame::new();
            let mut history = History::default();
            let mut stable = 256;
            let mut clock = Timeline::default();
            let mut pcm = [0i16; 512];
            let base = PcmTime::now();
            let mut quiet: Pull = Box::new(|out| out.fill(0.25));
            let mix = staged.fill_checked(&mut quiet, &signal, &q, 0, true, &mut pcm, || base);
            history.append(0, mix.ticket, &pcm);
            for ms in [0, 20] {
                let mut c = report(ms);
                c.queued = pending; c.buffered = 0; c.delay = 0;
                let t = at(base, ms);
                if let Some(p) = clock.sample(c, 256, 999_000_000, t, t).unwrap() {
                    clock.observe_frontier(p, 256, &mut staged, &mut stable, &mut history, &q);
                }
            }
            assert!(clock.presented.is_some());
            clock.lose_clock(accepted_now, &mut staged, &mut stable, &mut history, &q);
            assert_eq!((staged.cursor, stable, history.end), (256, 256, 0));
            let mut no_pull: Pull = Box::new(|_| panic!("buffered samples lost"));
            assert!(staged.fill_checked(&mut no_pull, &signal, &q, 0, true, &mut pcm,
                                        || at(base, 21)).media_ok);
            assert!(pcm.iter().all(|&v| v == 8192));
        }
    }

    #[test]
    fn w52_m26o_late_worker_epoch_cleanup_cannot_cut_the_recovery_scope() {
        use super::super::{OutputRetirement, Pull, Signal};
        use std::sync::{Arc, atomic::Ordering};
        let signal = Arc::new(Signal::default());
        assert!(signal.verify());
        let q = Arc::new(PresentedQueue::new());
        let cut = signal.clone();
        let control = OutputRetirement::with_clocked_frame_control(
            || {}, || true, move || cut.discard_playback_pcm(), q.clone(),
        );
        assert!(q.arm_scope(scope(14)));
        let mut staged = StagedFrame::new();
        let mut clock = Timeline::default();
        let mut history = History::default();
        let mut pcm = [0i16; 512];
        let mut old: Pull = Box::new(|out| out.fill(0.75));
        let part = staged.fill(&mut old, &signal, &q, 0, true, &mut pcm);
        let stale = part.ticket.unwrap();
        history.append(0, part.ticket, &pcm);
        let (mut epoch, mut stable) = (0, 256);

        control.discard_pcm(); // actual synchronous source cut then PCM epoch advance
        assert!(q.begin_window().is_none() && q.arm_scope(scope(15)));
        let fresh = q.begin_window().unwrap();
        assert!(!stale.same_scope(fresh));
        clock.sync_pcm_epoch(signal.playback_epoch.load(Ordering::Acquire), &mut epoch,
            &mut staged, &mut stable, &mut history);
        assert_eq!((epoch, stable, staged.cursor, history.end), (1, 0, FRAME, 0));
        assert!(q.begin_window().unwrap().same_scope(fresh));
        let mut muted: Pull = Box::new(|_| {});
        let next = staged.fill(&mut muted, &signal, &q, epoch, true, &mut pcm);
        assert!(next.media_ok && next.ticket.unwrap().same_scope(fresh));
        assert!(pcm.iter().all(|&v| v == 0));
        // A late callback from the old epoch cannot pull or replay old PCM.
        let mut late: Pull = Box::new(|_| panic!("retired callback admitted"));
        assert!(!staged.fill(&mut late, &signal, &q, 0, true, &mut pcm).media_ok);
        assert!(pcm.iter().all(|&v| v == 0) && q.begin_window().unwrap().same_scope(fresh));
    }

    #[test]
    fn w52_m26a_late_frontier_preserves_first_muted_recovery_window() {
        use super::super::{Pull, Signal};
        let signal = Signal::default();
        assert!(signal.verify());
        let q = PresentedQueue::new();
        let old = scope(14);
        let new = scope(15);
        assert!(q.attach_once() && q.arm_scope(old));
        let mut staged = StagedFrame::new();
        let mut history = History::default();
        let mut clock = Timeline::default();
        let mut stable = 0;
        let n = 2 * FRAME + 13; // an already pulled suffix still belongs to the old mix
        let mut pcm = vec![0; 2 * n];
        let mut audible: Pull = Box::new(|out| out.fill(0.5));
        let mix_time = PcmTime::now();
        let part = staged.fill_checked(&mut audible, &signal, &q, 0, true, &mut pcm, || mix_time);
        assert!(part.media_ok && part.contiguous);
        history.append(0, part.ticket, &pcm);
        let stale = part.ticket.unwrap();
        assert_eq!(staged.cursor, 13);

        // Receive/capture policy was cut. This simulated callback may already
        // have a graph report for the last accepted block; no new sink I/O.
        signal.discard_playback_pcm();
        q.discard();
        assert!(q.arm_scope(new));
        let fresh = q.begin_window().unwrap();
        let base = PcmTime::now();
        let frontier = Progress { frontier: n as u64, at: at(base, 60) };
        clock.observe_frontier(frontier, n as u64 + 1, &mut staged, &mut stable, &mut history, &q);
        assert!(q.begin_window().unwrap().same_scope(fresh));
        assert!(history.ticket.is_none());
        assert!(!fresh.same_scope(stale));

        // Two advancing observations now prove the old submission drained.
        // Its still-staged ticket also predates the new scope.
        for ms in [65, 75] {
            let p = Progress { frontier: n as u64, at: at(base, ms) };
            clock.observe_frontier(p, n as u64, &mut staged, &mut stable, &mut history, &q);
        }
        assert_eq!(staged.cursor, FRAME);
        assert!(q.begin_window().unwrap().same_scope(fresh));

        // A muted mixer intentionally writes nothing. The first post-cut
        // quantum must be zeros, not any of the retired 0.5 suffix.
        let mut muted: Pull = Box::new(|_| {});
        let recovery_time = PcmTime::now();
        let part = staged.fill_checked(&mut muted, &signal, &q, 1, true, &mut pcm, || recovery_time);
        assert!(part.media_ok && part.contiguous && pcm.iter().all(|&s| s == 0));
        history.append(n as u64, part.ticket, &pcm);
        let finish = Progress { frontier: (2 * n) as u64, at: at(PcmTime::now(), 70) };
        assert!(history.publish(finish, &q).unwrap());
        let mut out = [f32::NAN; PLAYED_WINDOW];
        assert!(q.try_copy(old, finish.at, &mut out).is_none());
        assert!(q.try_copy(new, finish.at, &mut out).is_some());
        assert_eq!(out, [0.0; PLAYED_WINDOW]);
        signal.retire();
        q.retire_source();
        assert!(!staged.fill(&mut audible, &signal, &q, 1, true, &mut pcm).media_ok);
        assert!(pcm.iter().all(|&s| s == 0) && q.begin_window().is_none());
    }

    #[test]
    fn w52_native_history_never_relabels_old_scope_or_unaccepted_frame() {
        let q = PresentedQueue::new();
        assert!(q.attach_once());
        let old = scope(14);
        assert!(q.arm_scope(old));
        let ticket = q.begin_window().unwrap();
        let base = PcmTime::now();
        let mut h = History::default();
        let stereo = [8192i16; FRAME * 2];
        h.append(0, Some(ticket), &stereo);
        assert!(
            !h.publish(
                Progress {
                    frontier: FRAME as u64,
                    at: at(base, 25)
                },
                &q
            )
            .unwrap()
        );
        h.append(FRAME as u64, Some(ticket), &stereo);
        assert!(
            !h.publish(
                Progress {
                    frontier: FRAME as u64,
                    at: at(base, 30)
                },
                &q
            )
            .unwrap()
        );
        assert!(
            h.publish(
                Progress {
                    frontier: 2 * FRAME as u64,
                    at: at(base, 70)
                },
                &q
            )
            .unwrap()
        );
        let mut out = [f32::NAN; PLAYED_WINDOW];
        let receipt = q.try_copy(old, at(base, 70), &mut out).unwrap();
        assert_eq!(out, [0.25; PLAYED_WINDOW]);
        assert!(q.receipt_current(old, receipt.sequence));
        q.discard();
        assert!(!q.receipt_current(old, receipt.sequence));
        let new = scope(17);
        assert!(q.arm_scope(new));
        let fresh = q.begin_window().unwrap();
        assert!(!ticket.same_scope(fresh));
        h.append(2 * FRAME as u64, Some(fresh), &stereo);
        assert!(
            !h.publish(
                Progress {
                    frontier: 3 * FRAME as u64,
                    at: at(base, 90)
                },
                &q
            )
            .unwrap()
        );
        let mut bad = stereo;
        bad[1] = 0;
        h.append(3 * FRAME as u64, Some(fresh), &bad);
        assert!(
            !h.publish(
                Progress {
                    frontier: 4 * FRAME as u64,
                    at: at(base, 110)
                },
                &q
            )
            .unwrap()
        );
        q.retire_source();
        assert!(q.begin_window().is_none());
    }

    #[test]
    fn w52_m28c_bt_builtin_switch_reconnect_and_delayed_callback_isolate_old_ring_and_delay() {
        use super::super::{OutputRetirement, Pull, Signal};
        use std::sync::{Arc, atomic::Ordering};

        // 1. Old Bluetooth output stream with high latency, partial suffix and history ring.
        let bt_signal = Arc::new(Signal::default());
        let bt_source = Arc::new(PresentedQueue::new());
        let bt_cut = bt_signal.clone();
        let bt_retire = bt_signal.clone();
        let bt_live = bt_signal.clone();
        let bt_handle = OutputRetirement::with_clocked_frame_control(
            move || bt_retire.retire(),
            move || bt_live.live(),
            move || bt_cut.discard_playback_pcm(),
            bt_source.clone(),
        );
        let base = PcmTime::now();
        let mut bt = Playout::new(0);
        let mut pcm = [0i16; FRAME * 2];

        // Unverified pre-proof startup silence never calls Pull and cannot
        // later trigger a false drain-cut on the first armed scope.
        let mut denied: Pull = Box::new(|_| panic!("unverified stream pulled mixer"));
        let pre = bt.staged.fill_checked(&mut denied, &bt_signal, &bt_source, bt.epoch, false, &mut pcm, || base);
        assert!(!pre.media_ok && pcm.iter().all(|&v| v == 0));
        assert!(bt.complete_submit(&bt_signal, &bt_source, &pre, &pcm, FRAME, 1_000_000_000, base).unwrap());
        assert_eq!((bt.accepted, bt_signal.pulse.load(Ordering::Relaxed)), (FRAME as u64, 0));

        bt_signal.arm_pcm_watch(base);
        assert!(bt_signal.verify());
        assert!(bt_source.arm_scope(scope(14)));
        let first_scope = bt_source.begin_window().unwrap();
        for ms in [20, 40, 60] {
            let mut c = report(ms);
            c.queued = 0; c.buffered = 0; c.delay = 0;
            let t = at(base, ms);
            bt.observe_clock(Some((c, t, t)), &bt_source);
        }
        assert!(bt_source.begin_window().unwrap().same_scope(first_scope));

        // Active BT playback with partial 256-frame quantum leaves 704-sample suffix.
        let mut bt_pull: Pull = Box::new(|out| out.fill(0.5));
        let mut small = [0i16; 256 * 2];
        let part = bt.staged.fill_checked(&mut bt_pull, &bt_signal, &bt_source, bt.epoch, true, &mut small, || at(base, 65));
        assert!(part.media_ok && part.contiguous && small.iter().all(|&v| v == 16384));
        assert!(bt.complete_submit(&bt_signal, &bt_source, &part, &small, 256, 1_065_000_000, at(base, 65)).unwrap());
        assert_eq!((bt.staged.cursor, bt.history.end), (256, FRAME as u64 + 256));

        // 2. Mid-stream call reconnect: discard_pcm advances epoch and capture
        // immediately rearms a new scope. Pre-cut samples draining or losing
        // clock must NEVER clobber the rearmed scope.
        bt_handle.discard_pcm();
        assert!(bt_source.arm_scope(scope(15)));
        let reconnected = bt_source.begin_window().unwrap();
        bt.sync_epoch(&bt_signal);
        assert_eq!((bt.epoch, bt.staged.cursor, bt.history.end, bt.stable_samples), (1, FRAME, 0, 0));
        for ms in [80, 100, 120] {
            let mut c = report(ms);
            c.queued = 0; c.buffered = 0; c.delay = 0;
            let t = at(base, ms);
            bt.observe_clock(Some((c, t, t)), &bt_source);
        }
        bt.observe_clock(None, &bt_source);
        assert!(bt_source.begin_window().unwrap().same_scope(reconnected));

        // Active mute after reconnect must emit zeroes, never the old 0.5 suffix.
        let mut muted: Pull = Box::new(|_| {});
        let silent = bt.staged.fill_checked(&mut muted, &bt_signal, &bt_source, bt.epoch, true, &mut small, || at(base, 125));
        assert!(silent.media_ok && silent.ticket.unwrap().same_scope(reconnected));
        assert!(small.iter().all(|&v| v == 0));

        // 3. BT sink is destroyed with error and high delay; switch to fresh built-in stream.
        bt_signal.fail("bluetooth sink removed".into());
        bt_source.retire_source();
        assert!(!bt_handle.is_live() && bt_signal.failure().is_some());

        let builtin_signal = Arc::new(Signal::default());
        let builtin_source = Arc::new(PresentedQueue::new());
        assert!(builtin_source.attach_once());
        builtin_signal.arm_pcm_watch(at(base, 130));
        assert!(builtin_signal.verify());
        assert!(builtin_source.arm_scope(scope(16)));
        let fresh_ticket = builtin_source.begin_window().unwrap();
        let mut builtin = Playout::new(builtin_signal.playback_epoch.load(Ordering::Acquire));

        // Delayed retirement/discard/callback on the destroyed BT stream cannot
        // fault, mute, or leak PCM into the fresh built-in stream.
        bt_handle.discard_pcm();
        bt_handle.retire();
        assert!(!bt.staged.fill_checked(&mut bt_pull, &bt_signal, &bt_source, bt.epoch, true, &mut small, || at(base, 135)).media_ok);
        assert!(small.iter().all(|&v| v == 0));
        assert!(builtin_signal.live() && builtin_signal.failure().is_none());
        assert_eq!(builtin_signal.playback_epoch.load(Ordering::Acquire), 0);

        // Fresh built-in stream plays unmuted audio with its own lower latency (delay = 96).
        let mut fresh_pull: Pull = Box::new(|out| out.fill(-0.25));
        for step in 0..3u64 {
            let t = at(base, 140 + step * 20);
            let mut chunk = builtin.staged.fill_checked(
                &mut fresh_pull, &builtin_signal, &builtin_source, builtin.epoch, true, &mut pcm, || t,
            );
            assert!(chunk.media_ok && chunk.contiguous && pcm.iter().all(|&v| v == -8192));
            builtin.prepare_submit(&builtin_signal, &builtin_source, t, &mut chunk, &mut pcm);
            assert!(builtin.complete_submit(
                &builtin_signal, &builtin_source, &chunk, &pcm, FRAME, 1_140_000_000 + step * 20_000_000, t,
            ).unwrap());
        }
        assert_eq!(builtin_signal.pulse.load(Ordering::Relaxed), 3);
        // Low-latency built-in clock publishes cleanly without inheriting BT's delay.
        for (ms, queued) in [(200u64, 480u64), (220, 0)] {
            let mut c = report(ms);
            c.delay = 96; c.queued = queued; c.buffered = 0;
            let t = at(base, ms);
            builtin.observe_clock(Some((c, t, t)), &builtin_source);
        }
        assert!(builtin_source.begin_window().unwrap().same_scope(fresh_ticket));
        let mut out = [f32::NAN; PLAYED_WINDOW];
        assert!(builtin_source.try_copy(scope(16), at(base, 220), &mut out).is_some());
        assert_eq!(out, [-0.25; PLAYED_WINDOW]);
    }

    #[test]
    fn w52_m28c_late_submit_and_clock_rollback_preserve_rearmed_scope_and_discard_stale_ring() {
        use super::super::{Pull, Signal};
        use std::sync::atomic::Ordering;

        let base = PcmTime::now();
        let signal = Signal::default();
        signal.arm_pcm_watch(base);
        assert!(signal.verify());
        let q = PresentedQueue::new();
        assert!(q.attach_once() && q.arm_scope(scope(14)));
        let mut playout = Playout::new(0);
        let mut pull: Pull = Box::new(|out| out.fill(0.25));
        let mut small = [0i16; 256 * 2];

        // Seed history + staged suffix on old scope(14).
        let first = playout.staged.fill_checked(&mut pull, &signal, &q, 0, true, &mut small, || base);
        let old_ticket = first.ticket.unwrap();
        assert!(playout.complete_submit(&signal, &q, &first, &small, 256, 1_000_000_000, base).unwrap());
        assert_eq!(playout.history.end, 256);

        // Capture rearms scope(15) before the staged suffix ages out at 120 ms.
        assert!(q.arm_scope(scope(15)));
        let fresh = q.begin_window().unwrap();
        assert!(!fresh.same_scope(old_ticket));

        // Aged suffix cut at fill entry + prepare_submit must drop old history
        // without clobbering the newly rearmed scope(15).
        let mut recovered = playout.staged.fill_checked(&mut pull, &signal, &q, 0, true, &mut small, || at(base, 120));
        assert!(recovered.cut_stale && recovered.media_ok && recovered.ticket.unwrap().same_scope(fresh));
        playout.prepare_submit(&signal, &q, at(base, 120), &mut recovered, &mut small);
        assert_eq!((playout.history.end, playout.stable_samples), (0, 0));
        assert!(q.begin_window().unwrap().same_scope(fresh));

        // Backwards PipeWire submission timestamp must not move last_ns backward
        // and must preserve the newly armed scope(16).
        assert!(q.arm_scope(scope(16)));
        let scope16 = q.begin_window().unwrap();
        assert!(playout.complete_submit(&signal, &q, &recovered, &small, 256, 900_000_000, at(base, 121)).unwrap());
        assert_eq!(playout.latest.ns, 1_000_000_000);
        assert_eq!(playout.history.end, 0);
        assert!(q.begin_window().unwrap().same_scope(scope16));

        // Slow submit return (!timely_mix) clears staged suffix & watchdog credit
        // without invalidating scope(17).
        let mut slow_pull: Pull = Box::new(|out| out.fill(0.5));
        let slow = playout.staged.fill_checked(&mut slow_pull, &signal, &q, 0, true, &mut small, || at(base, 122));
        assert!(q.arm_scope(scope(17)));
        let scope17 = q.begin_window().unwrap();
        assert!(playout.complete_submit(&signal, &q, &slow, &small, 256, 1_245_000_000, at(base, 245)).unwrap());
        assert_eq!((playout.staged.cursor, playout.stable_samples, playout.history.end), (FRAME, 0, 0));
        assert_eq!(signal.pulse.load(Ordering::Relaxed), 0);
        assert!(q.begin_window().unwrap().same_scope(scope17));

        // Duplicate report_ns with inconsistent ticks must be rejected.
        let mut tl = Timeline::default();
        let r0 = report(0);
        assert!(tl.sample(r0, 960, 999_000_000, base, base).unwrap().is_none());
        let mut bad = r0;
        bad.ticks += 1;
        assert!(tl.sample(bad, 960, 999_000_000, base, base).is_err());
    }

    #[test]
    fn w53_m29d_frame_drop_stall_and_stale_age_never_advance_played_timestamp() {
        use super::super::{Pull, Signal};
        let base = PcmTime::now();
        let make_clock = |report_ms: u64, observed_ms: u64, ticks: u64, delay: i64, queued: u64| {
            Clock {
                observed_ns: 1_000_000_000 + observed_ms * 1_000_000,
                report_ns: (1_000_000_000 + report_ms * 1_000_000) as i64,
                ticks,
                delay,
                queued,
                buffered: 0,
                rate_num: 1,
                rate_denom: 48_000,
            }
        };

        // 1. Stale report age > hardware delay must anchor at report_ns + delay,
        // never erroneously pushing the played timestamp forward to observed_ns.
        let mut tl = Timeline::default();
        let c1 = make_clock(20, 20, 960, 96, 960);
        assert!(tl.sample(c1, 4_800, 1_019_000_000, at(base, 20), at(base, 20)).unwrap().is_none());
        let c2 = make_clock(40, 55, 1_920, 96, 480); // age=15ms > delay=2ms
        let p2 = tl.sample(c2, 4_800, 1_019_000_000, at(base, 55), at(base, 55)).unwrap().unwrap();
        assert_eq!(p2.frontier, 4_320);
        assert_eq!(elapsed(p2.at, base), Some(Duration::from_millis(42)));

        // Follow-up fresh report stays coherent with the anchored 42ms frontier.
        let c3 = make_clock(60, 60, 2_880, 96, 480);
        let p3 = tl.sample(c3, 5_760, 1_059_000_000, at(base, 60), at(base, 60)).unwrap().unwrap();
        assert_eq!(p3.frontier, 5_184);
        assert_eq!(elapsed(p3.at, base), Some(Duration::from_millis(60)));

        // 2. PipeWire stall / dropped render cycle while queued > 0 must be
        // rejected instead of advancing the old frontier's timestamp.
        let stalled = make_clock(80, 80, 3_840, 96, 480);
        assert!(tl.sample(stalled, 5_760, 1_059_000_000, at(base, 80), at(base, 80)).is_err());

        // Forward frame drop (1920 frames = 40ms in 20ms) is also rejected.
        let mut drop_tl = Timeline::default();
        assert!(drop_tl.sample(make_clock(20, 20, 960, 96, 1_920), 4_800, 1_019_000_000, at(base, 20), at(base, 20)).unwrap().is_none());
        assert!(drop_tl.sample(make_clock(40, 40, 1_920, 96, 1_920), 4_800, 1_019_000_000, at(base, 40), at(base, 40)).unwrap().is_some());
        assert!(drop_tl.sample(make_clock(60, 60, 2_880, 96, 0), 4_800, 1_019_000_000, at(base, 60), at(base, 60)).is_err());

        // 3. Real sink with nonzero delay (240 ticks @ 24kHz = 480 app frames)
        // draining (queued == 0 && buffered == 0) must neither publish an
        // unproven timestamp nor keep an old staged suffix alive across dry ticks.
        let signal = Signal::default();
        signal.arm_pcm_watch(base);
        assert!(signal.verify());
        let q = PresentedQueue::new();
        assert!(q.attach_once() && q.arm_scope(scope(14)));
        let mut playout = Playout::new(0);
        let mut pull: Pull = Box::new(|out| out.fill(0.25));
        let mut full = [0i16; FRAME * 2];
        let mut small = [0i16; 256 * 2];
        for step in 0..3u64 {
            let t = at(base, 20 + step * 20);
            let mut chunk = playout.staged.fill_checked(&mut pull, &signal, &q, 0, true, &mut full, || t);
            playout.prepare_submit(&signal, &q, t, &mut chunk, &mut full);
            assert!(playout.complete_submit(&signal, &q, &chunk, &full, FRAME, 1_020_000_000 + step * 20_000_000, t).unwrap());
        }
        let t_part = at(base, 80);
        let mut part = playout.staged.fill_checked(&mut pull, &signal, &q, 0, true, &mut small, || t_part);
        playout.prepare_submit(&signal, &q, t_part, &mut part, &mut small);
        assert!(playout.complete_submit(&signal, &q, &part, &small, 256, 1_080_000_000, t_part).unwrap());
        assert_eq!((playout.accepted, playout.staged.cursor, playout.history.end), (3_136, 256, 3_136));

        let mut out = [f32::NAN; PLAYED_WINDOW];
        for ms in [100u64, 120] {
            let mut c = report(ms);
            c.queued = 0; c.buffered = 0; // delay stays 240 (480 app frames)
            let t = at(base, ms);
            playout.observe_clock(Some((c, t, t)), &q);
        }
        // First dry validated report must not publish an unproven timestamp.
        assert!(q.try_copy(scope(14), at(base, 120), &mut out).is_none());
        assert_eq!(playout.staged.cursor, 256);

        // Second advancing empty report at the same accepted position cuts once
        // even though hardware delay > 0 keeps frontier < accepted.
        let mut dry2 = report(140);
        dry2.queued = 0; dry2.buffered = 0;
        playout.observe_clock(Some((dry2, at(base, 140), at(base, 140))), &q);
        assert_eq!((playout.staged.cursor, playout.stable_samples, playout.history.end), (FRAME, 0, 0));
        assert!(q.begin_window().is_none());

        // Rearming survives subsequent dry reports at the already-cut position.
        assert!(q.arm_scope(scope(14)));
        let fresh = q.begin_window().unwrap();
        let mut dry3 = report(160);
        dry3.queued = 0; dry3.buffered = 0;
        playout.observe_clock(Some((dry3, at(base, 160), at(base, 160))), &q);
        assert!(q.begin_window().unwrap().same_scope(fresh));
    }

    #[test]
    fn w53_m29d_pause_disconnect_reconnect_never_replays_prior_channel_tail_or_clobbers_new_scope() {
        use super::super::{OutputRetirement, Pull, Signal};
        use std::sync::Arc;

        let base = PcmTime::now();
        let signal = Arc::new(Signal::default());
        let source = Arc::new(PresentedQueue::new());
        let cut_sig = signal.clone();
        let retire_sig = signal.clone();
        let live_sig = signal.clone();
        let control = OutputRetirement::with_clocked_frame_control(
            move || retire_sig.retire(),
            move || live_sig.live(),
            move || cut_sig.discard_playback_pcm(),
            source.clone(),
        );
        signal.arm_pcm_watch(base);
        assert!(signal.verify());
        assert!(source.arm_scope(scope(14)));

        let mut playout = Playout::new(0);
        let mut ch1_pull: Pull = Box::new(|out| out.fill(0.5));
        let mut full = [0i16; FRAME * 2];
        let mut small = [0i16; 256 * 2];
        for step in 0..2u64 {
            let t = at(base, step * 20);
            let mut chunk = playout.staged.fill_checked(&mut ch1_pull, &signal, &source, 0, true, &mut full, || t);
            playout.prepare_submit(&signal, &source, t, &mut chunk, &mut full);
            assert!(playout.complete_submit(&signal, &source, &chunk, &full, FRAME, 1_000_000_000 + step * 20_000_000, t).unwrap());
        }
        // Channel 1 queues a 256-sample prefix, leaving a 704-sample trailing suffix.
        let t_cut = at(base, 40);
        let mut part = playout.staged.fill_checked(&mut ch1_pull, &signal, &source, 0, true, &mut small, || t_cut);
        playout.prepare_submit(&signal, &source, t_cut, &mut part, &mut small);
        assert!(small.iter().all(|&v| v == 16_384)); // actual nonzero Channel 1 prefix
        assert_eq!(playout.staged.cursor, 256);
        // Channel switch / disconnect races right before complete_submit, and
        // capture immediately rearms Channel 2's scope.
        control.discard_pcm();
        assert!(source.arm_scope(scope(15)));
        let ch2 = source.begin_window().unwrap();
        assert!(playout.complete_submit(&signal, &source, &part, &small, 256, 1_040_000_000, t_cut).unwrap());
        assert_eq!((playout.accepted, playout.staged.cursor, playout.history.end, playout.stable_samples), (2_176, FRAME, 0, 0));
        assert!(source.begin_window().unwrap().same_scope(ch2));
        playout.sync_epoch(&signal);
        assert_eq!(playout.epoch, 1);

        // Pre-cut driver buffers draining (queued 480 -> 0 -> 0) and even a
        // clock loss before Channel 2 submits must never clobber Channel 2's
        // rearmed scope or publish Channel 1's retired PCM.
        for (ms, queued) in [(60u64, 480u64), (80, 480), (100, 0), (120, 0)] {
            let mut c = report(ms);
            c.queued = queued; c.buffered = 0;
            playout.observe_clock(Some((c, at(base, ms), at(base, ms))), &source);
        }
        playout.observe_clock(None, &source);
        for ms in [140u64, 160, 180] {
            let mut c = report(ms);
            c.queued = 0; c.buffered = 0;
            playout.observe_clock(Some((c, at(base, ms), at(base, ms))), &source);
        }
        assert!(source.begin_window().unwrap().same_scope(ch2));
        let mut out = [f32::NAN; PLAYED_WINDOW];
        assert!(source.try_copy(scope(14), at(base, 180), &mut out).is_none());
        assert!(source.try_copy(scope(15), at(base, 180), &mut out).is_none());

        // Channel 2 starts muted -> emits pure zeroes (no 0.5 tail from Channel 1).
        let mut muted: Pull = Box::new(|_| {});
        let t_mute = at(base, 185);
        let mut silent = playout.staged.fill_checked(&mut muted, &signal, &source, playout.epoch, true, &mut small, || t_mute);
        assert!(silent.media_ok && silent.ticket.unwrap().same_scope(ch2));
        assert!(small.iter().all(|&v| v == 0));
        playout.prepare_submit(&signal, &source, t_mute, &mut silent, &mut small);
        assert!(playout.complete_submit(&signal, &source, &silent, &small, 256, 1_185_000_000, t_mute).unwrap());

        // Channel 2 unmutes (-0.25) and publishes clean post-reconnect windows
        // at real 20 ms clock cadence (observe_clock -> fill -> submit).
        let mut ch2_pull: Pull = Box::new(|out| out.fill(-0.25));
        for step in 0..3u64 {
            let ms = 200 + step * 20;
            let t = at(base, ms);
            let mut c = report(ms);
            c.queued = 256; c.buffered = 0;
            playout.observe_clock(Some((c, t, t)), &source);
            let mut chunk = playout.staged.fill_checked(&mut ch2_pull, &signal, &source, playout.epoch, true, &mut full, || t);
            assert!(chunk.media_ok && chunk.contiguous);
            playout.prepare_submit(&signal, &source, t, &mut chunk, &mut full);
            assert!(playout.complete_submit(&signal, &source, &chunk, &full, FRAME, 1_001_000_000 + ms * 1_000_000, t).unwrap());
            if step < 2 {
                assert!(source.try_copy(scope(15), t, &mut out).is_none());
            }
        }
        // At 240 ms the first proven window starts at the reconnect boundary:
        // one full muted mixer frame (256 submitted + 704 staged), then new voice.
        // Read it now: the single-slot reference holds only the latest window.
        let first_at = at(base, 240);
        assert!(source.try_copy(scope(14), first_at, &mut out).is_none());
        let first = source.try_copy(scope(15), first_at, &mut out).unwrap();
        assert_eq!(first.origin, scope(15));
        assert!(out[..FRAME].iter().all(|&v| v == 0.0));
        assert!(out[FRAME..].iter().all(|&v| v == -0.25));

        let mut c_pub = report(260);
        c_pub.queued = 256; c_pub.buffered = 0;
        playout.observe_clock(Some((c_pub, at(base, 260), at(base, 260))), &source);
        assert!(source.try_copy(scope(14), at(base, 260), &mut out).is_none());
        let receipt = source.try_copy(scope(15), at(base, 260), &mut out).unwrap();
        assert_eq!(receipt.origin, scope(15));
        assert_eq!(receipt.sequence, first.sequence + 1);
        assert_eq!(elapsed(receipt.window_ended, first.window_ended), Some(Duration::from_millis(20)));
        assert!(out.iter().all(|&v| v == -0.25));
        assert!(source.try_copy(scope(15), at(base, 260), &mut out).is_none());

        // Full circuit-break seals the old stream permanently without leaking into
        // an unverified replacement stream.
        signal.fail("PipeWire stream paused".into());
        source.retire_source();
        assert!(!control.is_live());
        assert!(!playout.staged.fill_checked(&mut ch2_pull, &signal, &source, playout.epoch, true, &mut small, || at(base, 285)).media_ok);
        assert!(small.iter().all(|&v| v == 0));

        let replacement_signal = Signal::default();
        let replacement_source = PresentedQueue::new();
        assert!(replacement_source.attach_once());
        let mut replacement = Playout::new(0);
        let mut denied: Pull = Box::new(|_| panic!("unverified replacement pulled mixer"));
        let pre = replacement.staged.fill_checked(&mut denied, &replacement_signal, &replacement_source, 0, false, &mut full, || at(base, 290));
        assert!(!pre.media_ok && full.iter().all(|&v| v == 0));
    }

    #[test]
    fn w53_m29d_real_sample_rate_change_rebuilds_timeline_and_stabilizes_output_delay() {
        use super::super::{Pull, Signal};

        let base = PcmTime::now();
        let at_ns = |delta_ns: u64| {
            let d = Duration::from_nanos(delta_ns);
            PcmTime { monotonic: base.monotonic + d, wall: base.wall + d }
        };
        let clock_ns = |delta_ns: u64, rate_denom: u32, ticks: u64, delay: i64, queued: u64| {
            let ns = 1_000_000_000 + delta_ns;
            Clock {
                observed_ns: ns,
                report_ns: ns as i64,
                ticks,
                delay,
                queued,
                buffered: 0,
                rate_num: 1,
                rate_denom,
            }
        };

        let signal = Signal::default();
        signal.arm_pcm_watch(base);
        assert!(signal.verify());
        let q = PresentedQueue::new();
        assert!(q.attach_once() && q.arm_scope(scope(14)));
        let mut playout = Playout::new(0);
        let mut out = [f32::NAN; PLAYED_WINDOW];

        let submit_frames = |playout: &mut Playout, level: f32, times_ms: &[u64]| {
            let mut full = [0i16; FRAME * 2];
            let mut pull: Pull = Box::new(move |buf| buf.fill(level));
            for &ms in times_ms {
                let t = at(base, ms);
                let mut chunk = playout.staged.fill_checked(&mut pull, &signal, &q, 0, true, &mut full, || t);
                assert!(chunk.media_ok && chunk.contiguous);
                playout.prepare_submit(&signal, &q, t, &mut chunk, &mut full);
                assert!(playout.complete_submit(&signal, &q, &chunk, &full, FRAME, 1_000_000_000 + ms * 1_000_000, t).unwrap());
            }
        };

        // 1. Steady 48 kHz (delay = 240 ticks = 5ms = 240 app frames).
        submit_frames(&mut playout, 0.25, &[100, 120, 140]);
        for (ms, ticks, queued) in [(160u64, 48_000u64, 960u64), (180, 48_960, 0)] {
            let t = at(base, ms);
            playout.observe_clock(Some((clock_ns(ms * 1_000_000, 48_000, ticks, 240, queued), t, t)), &q);
        }
        assert!(q.try_copy(scope(14), at(base, 180), &mut out).is_some());
        assert_eq!(out, [0.25; PLAYED_WINDOW]);

        // 2. Real graph switch to 44.1 kHz with settling delay (1024 -> 640 -> 441).
        submit_frames(&mut playout, -0.5, &[185]);
        let t_jump = at(base, 200);
        playout.observe_clock(Some((clock_ns(200_000_000, 44_100, 10_000, 1_024, 480), t_jump, t_jump)), &q);
        assert_eq!(playout.history.end, 0);
        assert!(q.begin_window().is_none());

        assert!(q.arm_scope(scope(14)));
        submit_frames(&mut playout, -0.5, &[205, 225, 245]);
        let ns_a = 250_000_000u64;
        let ns_b = ns_a + 23_219_955; // 1024 ticks @ 44.1 kHz
        playout.observe_clock(Some((clock_ns(ns_a, 44_100, 11_024, 640, 960), at_ns(ns_a), at_ns(ns_a))), &q);
        playout.observe_clock(Some((clock_ns(ns_b, 44_100, 12_048, 441, 480), at_ns(ns_b), at_ns(ns_b))), &q);
        assert!(q.try_copy(scope(14), at_ns(ns_b), &mut out).is_none());
        assert_eq!(playout.history.end, 0);

        // Once 44.1 kHz delay stabilizes at 441 ticks (10ms -> 480 app frames),
        // playout locks cleanly and publishes exact 48 kHz-mapped windows.
        assert!(q.arm_scope(scope(14)));
        submit_frames(&mut playout, 0.125, &[280, 300, 320]);
        let ns_1 = 330_000_000u64;
        let ns_2 = ns_1 + 23_219_955;
        playout.observe_clock(Some((clock_ns(ns_1, 44_100, 13_072, 441, 1_115), at_ns(ns_1), at_ns(ns_1))), &q);
        playout.observe_clock(Some((clock_ns(ns_2, 44_100, 14_096, 441, 0), at_ns(ns_2), at_ns(ns_2))), &q);
        assert_eq!(playout.clock.presented.unwrap().frontier, 9_120);
        assert!(q.try_copy(scope(14), at_ns(ns_2), &mut out).is_some());
        assert_eq!(out, [0.125; PLAYED_WINDOW]);

        // 3. Switch again to 96 kHz (delay = 480 ticks = 5ms -> 240 app frames).
        let ns_3 = ns_2 + 20_000_000;
        playout.observe_clock(Some((clock_ns(ns_3, 96_000, 100_000, 480, 480), at_ns(ns_3), at_ns(ns_3))), &q);
        assert_eq!(playout.history.end, 0);
        assert!(q.arm_scope(scope(14)));
        submit_frames(&mut playout, -0.125, &[380, 400, 420]);
        for (ms, ticks, queued) in [(430u64, 101_920u64, 960u64), (450, 103_840, 0)] {
            let t = at(base, ms);
            playout.observe_clock(Some((clock_ns(ms * 1_000_000, 96_000, ticks, 480, queued), t, t)), &q);
        }
        assert_eq!(playout.clock.presented.unwrap().frontier, 12_240);
        assert!(q.try_copy(scope(14), at(base, 450), &mut out).is_some());
        assert_eq!(out, [-0.125; PLAYED_WINDOW]);
    }

    fn replay_bad_submit_stamp(bad_ns: u64) {
        use super::super::{Pull, Signal};
        use std::sync::atomic::Ordering;
        const FIRST_NS: u64 = 1_000_000_000;
        let base = PcmTime::now();
        let signal = Signal::default();
        signal.arm_pcm_watch(base);
        assert!(signal.verify());
        let q = PresentedQueue::new();
        let old = scope(14);
        assert!(q.attach_once() && q.arm_scope(old));
        let mut player = Playout::new(0);
        let mut loud: Pull = Box::new(|out| out.fill(0.5));
        let mut prefix = [0i16; 704 * 2];
        let mut a = player.staged.fill_checked(&mut loud, &signal, &q, 0, true, &mut prefix, || base);
        player.prepare_submit(&signal, &q, base, &mut a, &mut prefix);
        assert!(player.complete_submit(&signal, &q, &a, &prefix, 704, FIRST_NS, base).unwrap());
        assert_eq!(player.stable_samples, 704);
        let mut second = [0i16; 512 * 2];
        let t = at(base, 15);
        let mut b = player.staged.fill_checked(&mut loud, &signal, &q, 0, true, &mut second, || t);
        player.prepare_submit(&signal, &q, t, &mut b, &mut second);
        assert!(second.iter().all(|&v| v == 16_384));
        // Capture can rearm the same verified output while this queue call is in flight.
        let next = scope(15);
        assert!(q.arm_scope(next));
        let fresh = q.begin_window().unwrap();
        assert!(player.complete_submit(&signal, &q, &b, &second, 512, bad_ns, at(base, 16)).unwrap());
        assert_eq!(player.accepted, 1_216); // the driver accepted bytes; it gave no fresh time proof
        assert!(q.begin_window().unwrap().same_scope(fresh));
        let mut muted: Pull = Box::new(|_| {});
        let mut partial = [1i16; 128 * 2];
        let t = at(base, 20);
        let mut recovery = player.staged.fill_checked(&mut muted, &signal, &q, 0, true, &mut partial, || t);
        assert!(partial.iter().all(|&s| s == 0), "bad submission stamp replayed pre-gap audio into muted recovery");
        assert!(recovery.ticket.unwrap().same_scope(fresh));
        assert!(player.history.ticket.is_none() && player.history.samples.iter().all(|&s| s == 0));
        assert_eq!((player.latest.ns, player.stable_samples, signal.pulse.load(Ordering::Relaxed)), (FIRST_NS, 0, 0));
        // Later graph reports cannot time the already accepted, unclocked count.
        // Until a newer submission supplies its own stamp there is no frontier.
        for ms in [17_u64, 18] {
            let when = at(base, ms);
            let mut clock = report(ms);
            clock.queued = 128;
            clock.buffered = 0;
            clock.delay = 0;
            player.observe_clock(Some((clock, when, when)), &q);
        }
        assert!(player.clock.presented.is_none());
        player.prepare_submit(&signal, &q, t, &mut recovery, &mut partial);
        assert!(player.complete_submit(&signal, &q, &recovery, &partial, 128, FIRST_NS + 20_000_000, t).unwrap());
        assert_eq!((player.history.start, player.history.end, player.stable_samples), (1_216, 1_344, 128));
    }

    #[test]
    fn m42v_zero_submit_stamp_cannot_replay_tail_or_reset_time_floor() {
        replay_bad_submit_stamp(0);
    }

    #[test]
    fn m42v_repeated_submit_stamp_cannot_bridge_pulse_or_replay_tail() {
        replay_bad_submit_stamp(1_000_000_000);
    }

    #[test]
    fn m42v_backward_submit_stamp_cannot_bridge_pulse_or_replay_tail() {
        replay_bad_submit_stamp(999_000_000);
    }

    #[test]
    fn m43t_short_preproof_silence_does_not_count_across_quantum_change() {
        use super::super::{Pull, Signal};
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

        let base = PcmTime::now();
        let signal = Signal::default();
        let q = PresentedQueue::new();
        assert!(q.attach_once() && q.arm_scope(scope(14)));
        let mut playout = Playout::new(0);
        let pulls = Arc::new(AtomicUsize::new(0));
        let calls = pulls.clone();
        let mut pull: Pull = Box::new(move |out| {
            let frame = calls.fetch_add(1, Ordering::Relaxed);
            assert_eq!(out.len(), FRAME);
            for (i, value) in out.iter_mut().enumerate() {
                // Exact digital zero from a valid mixed period is not the
                // forced silence submitted before route proof.
                *value = if frame == 0 { 0.0 } else { (frame * FRAME + i + 1) as f32 / 32768.0 };
            }
        });
        let mut pcm = [i16::MIN; 1024 * 2];

        // The driver accepts this short startup quantum, but there is no
        // admitted mixer output and it must not contribute to readiness.
        let startup = FRAME - 60;
        let proof = &mut pcm[..startup * 2];
        let mut chunk = playout.staged.fill_checked(&mut pull, &signal, &q, 0, false, proof, || base);
        playout.prepare_submit(&signal, &q, base, &mut chunk, proof);
        assert!(!chunk.media_ok);
        assert!(proof.iter().all(|&s| s == 0));
        assert!(playout.complete_submit(&signal, &q, &chunk, proof, startup, NS, base).unwrap());
        assert!(pcm[startup * 2..].iter().all(|&s| s == i16::MIN));
        assert_eq!(pulls.load(Ordering::Relaxed), 0);
        assert_eq!(playout.accepted, startup as u64);
        assert_eq!(playout.stable_samples, 0);
        assert_eq!(signal.io_pulse.load(Ordering::Relaxed), 1);
        assert_eq!(signal.pulse.load(Ordering::Relaxed), 0);
        assert!(playout.history.ticket.is_none());

        signal.arm_pcm_watch(at(base, 1));
        assert!(signal.verify());
        let mut mixed = 0;
        for (index, n) in [127, 1024, 64, 705].into_iter().enumerate() {
            let ms = 2 + index as u64 * 10;
            let now = at(base, ms);
            pcm.fill(i16::MIN);
            let buf = &mut pcm[..n * 2];
            let mut chunk = playout.staged.fill_checked(&mut pull, &signal, &q, 0, true, buf, || now);
            playout.prepare_submit(&signal, &q, now, &mut chunk, buf);
            assert!(chunk.media_ok && chunk.contiguous && chunk.ticket.is_some());
            for (i, stereo) in buf.chunks_exact(2).enumerate() {
                let pos = mixed + i;
                let expected = if pos < FRAME { 0 } else { (pos + 1) as i16 };
                assert_eq!(stereo, &[expected; 2], "mixed sample {pos}");
            }
            assert!(playout.complete_submit(&signal, &q, &chunk, buf, n, NS + ms * 1_000_000, now).unwrap());
            assert!(pcm[n * 2..].iter().all(|&s| s == i16::MIN));
            mixed += n;
            assert_eq!(pulls.load(Ordering::Relaxed), mixed.div_ceil(FRAME));
            assert_eq!(playout.accepted, (startup + mixed) as u64);
            assert_eq!(playout.history.start, startup as u64);
            assert_eq!(playout.history.end, playout.accepted);
            assert_eq!(playout.stable_samples, mixed % FRAME);
            assert_eq!(signal.io_pulse.load(Ordering::Relaxed), (index + 2) as u64);
            assert_eq!(signal.pulse.load(Ordering::Relaxed), (mixed / FRAME) as u64);
        }
        assert_eq!(mixed, FRAME * 2);
        // Queue accounting isn't a playback-clock receipt.
        assert!(q.try_copy(scope(14), at(base, 40), &mut [0.0; PLAYED_WINDOW]).is_none());
    }

    #[test]
    fn m42v_same_name_replacement_first_partial_mute_and_late_old_return() {
        use super::super::{OutputRetirement, Pull, Signal};
        use crate::audio::DeviceRoute;
        use std::sync::Arc;
        let old_route = DeviceRoute { id: "synthetic-speaker".into(), instance: 7, serial: 11 };
        let replacement = DeviceRoute { serial: 12, ..old_route.clone() };
        assert_eq!(old_route.id, replacement.id);
        let mut old_scope = scope(14);
        old_scope.output_device = (old_route.serial, old_route.instance);
        let mut new_scope = old_scope;
        new_scope.output_device = (replacement.serial, replacement.instance);
        new_scope.output_generation += 1;
        let os = Arc::new(Signal::default());
        assert!(os.verify());
        let oq = Arc::new(PresentedQueue::new());
        let (retire, live, cut) = (os.clone(), os.clone(), os.clone());
        let handle = OutputRetirement::with_clocked_frame_control(
            move || retire.retire(), move || live.live(), move || cut.discard_playback_pcm(), oq.clone(),
        );
        assert!(oq.arm_scope(old_scope));
        let mut old = Playout::new(0);
        let base = PcmTime::now();
        let mut loud: Pull = Box::new(|out| out.fill(0.5));
        let mut pcm = [0; FRAME * 2];
        let old_chunk = old.staged.fill_checked(&mut loud, &os, &oq, 0, true, &mut pcm, || base);
        let old_ticket = old_chunk.ticket.unwrap();
        assert!(old.complete_submit(&os, &oq, &old_chunk, &pcm, FRAME, 1_000_000_000, base).unwrap());
        let old_late = old.staged.fill_checked(&mut loud, &os, &oq, 0, true, &mut pcm[..256 * 2], || at(base, 21));
        assert!(pcm[..256 * 2].iter().all(|&s| s == 16_384));
        handle.retire();

        let ns = Signal::default();
        assert!(ns.verify());
        let nq = PresentedQueue::new();
        assert!(nq.attach_once() && nq.arm_scope(new_scope));
        let mut new = Playout::new(0);
        let first_ticket = nq.begin_window().unwrap();
        let mut muted: Pull = Box::new(|_| {});
        let mut active: Pull = Box::new(|out| out.fill(-0.25));
        let mut fresh = [1; FRAME * 2];
        for (ms, frames) in [(30, 256), (36, FRAME - 256), (51, FRAME)] {
            let t = at(base, ms);
            let buf = &mut fresh[..2 * frames];
            let pull = if ms == 30 { &mut muted } else { &mut active };
            let mut chunk = new.staged.fill_checked(pull, &ns, &nq, 0, true, buf, || t);
            new.prepare_submit(&ns, &nq, t, &mut chunk, buf);
            assert!(chunk.ticket.unwrap().same_scope(first_ticket));
            assert!(new.complete_submit(&ns, &nq, &chunk, buf, frames, 1_000_000_000 + ms * 1_000_000, t).unwrap());
            if ms == 30 {
                assert!(buf.iter().all(|&s| s == 0));
                assert!(!old.complete_submit(&os, &oq, &old_late, &pcm[..512], 256, 1_021_000_000, at(base, 32)).unwrap());
                oq.discard_ticket(old_ticket);
                assert!(nq.begin_window().unwrap().same_scope(first_ticket));
                assert_eq!(new.history.end, 256);
            }
        }
        let t = at(base, 90);
        assert!(new.history.publish(Progress { frontier: PLAYED_WINDOW as u64, at: t }, &nq).unwrap());
        let mut out = [f32::NAN; PLAYED_WINDOW];
        assert!(nq.try_copy(old_scope, t, &mut out).is_none());
        let receipt = nq.try_copy(new_scope, t, &mut out).unwrap();
        assert_eq!(receipt.origin, new_scope);
        assert!(out[..FRAME].iter().all(|&s| s == 0.0));
        assert!(out[FRAME..].iter().all(|&s| s == -0.25));
        assert!(nq.try_copy(new_scope, t, &mut out).is_none());
    }

    #[test]
    fn m44r_replacement_first_window_requires_physically_possible_playout() {
        use super::super::{OutputRetirement, Pull, Signal};
        use crate::audio::DeviceRoute;
        use std::sync::Arc;

        let endpoint = DeviceRoute { id: "synthetic-output".into(), serial: 41, instance: 7 };
        let replacement = DeviceRoute { serial: 42, ..endpoint.clone() };
        let mut old_scope = scope(14);
        old_scope.output_device = (endpoint.serial, endpoint.instance);
        let mut fresh_scope = old_scope;
        fresh_scope.output_device = (replacement.serial, replacement.instance);
        fresh_scope.output_generation += 1;
        assert_eq!(endpoint.id, replacement.id);

        let base = PcmTime::now();
        let old_signal = Arc::new(Signal::default());
        let old_source = Arc::new(PresentedQueue::new());
        let (retire, live, cut) = (old_signal.clone(), old_signal.clone(), old_signal.clone());
        let handle = OutputRetirement::with_clocked_frame_control(
            move || retire.retire(), move || live.live(), move || cut.discard_playback_pcm(),
            old_source.clone(),
        );
        assert!(old_signal.verify() && old_source.arm_scope(old_scope));
        let mut old = Playout::new(0);
        let mut loud: Pull = Box::new(|out| out.fill(0.5));
        let mut prefix = [0i16; 256 * 2];
        let mut old_chunk = old.staged.fill_checked(
            &mut loud, &old_signal, &old_source, 0, true, &mut prefix, || base,
        );
        old.prepare_submit(&old_signal, &old_source, base, &mut old_chunk, &mut prefix);
        assert!(prefix.iter().all(|&sample| sample == 16_384));
        assert_eq!(old.staged.cursor, 256);
        handle.retire();
        assert!(!old.complete_submit(
            &old_signal, &old_source, &old_chunk, &prefix, 256, NS, at(base, 1),
        ).unwrap());

        let signal = Signal::default();
        let q = PresentedQueue::new();
        signal.arm_pcm_watch(at(base, 5));
        assert!(signal.verify() && q.attach_once() && q.arm_scope(fresh_scope));
        let mut playout = Playout::new(0);
        playout.observe_clock(None, &q);
        let n = PLAYED_WINDOW + 128;
        let graph = |p: &mut Playout, ms| {
            let t = at(base, ms);
            let mut c = report(ms);
            c.queued = 128;
            c.buffered = 0;
            c.delay = 0;
            p.observe_clock(Some((c, t, t)), &q);
        };
        graph(&mut playout, 10); // initial report predates the PCM
        let mut first = true;
        let mut pull: Pull = Box::new(move |out| {
            out.fill(if first { 0.0 } else { -0.25 });
            first = false;
        });
        let mut pcm = [1i16; (PLAYED_WINDOW + 128) * 2];
        let sent = at(base, 29);
        let mut chunk = playout.staged.fill_checked(&mut pull, &signal, &q, 0, true, &mut pcm, || sent);
        playout.prepare_submit(&signal, &q, sent, &mut chunk, &mut pcm);
        assert!(chunk.media_ok && chunk.contiguous);
        assert!(pcm[..FRAME * 2].iter().all(|&sample| sample == 0));
        assert!(pcm[FRAME * 2..].iter().all(|&sample| sample == -8192));
        assert!(playout.complete_submit(&signal, &q, &chunk, &pcm, n, NS + 29_000_000, sent).unwrap());

        graph(&mut playout, 30); // only 1 ms since submit, not enough for PLAYED_WINDOW
        let mut out = [f32::NAN; PLAYED_WINDOW];
        assert!(q.try_copy(fresh_scope, at(base, 30), &mut out).is_none(),
            "first graph frontier backdated a replacement window before its submission");
        assert!(playout.clock.presented.is_none());
        assert!(q.begin_window().unwrap().same_scope(chunk.ticket.unwrap()));

        // Contradictory timing doesn't replay/drop the live PCM or require a
        // replacement ticket. Two new reports can prove the same first window.
        graph(&mut playout, 41);
        assert!(q.try_copy(fresh_scope, at(base, 41), &mut out).is_none());
        graph(&mut playout, 53);
        assert!(q.try_copy(old_scope, at(base, 53), &mut out).is_none());
        let receipt = q.try_copy(fresh_scope, at(base, 53), &mut out).unwrap();
        assert_eq!(receipt.origin, fresh_scope);
        assert_eq!(elapsed(receipt.window_ended, base), Some(Duration::from_millis(53)));
        assert!(out[..FRAME].iter().all(|&sample| sample == 0.0));
        assert!(out[FRAME..].iter().all(|&sample| sample == -0.25));
        assert!(q.try_copy(fresh_scope, at(base, 53), &mut out).is_none());
    }

    #[test]
    fn m46d_late_quantum_cannot_claim_new_frames_from_an_earlier_graph_interval() {
        use super::super::{Pull, Signal};

        let base = PcmTime::now();
        let signal = Signal::default();
        let q = PresentedQueue::new();
        let s = scope(14);
        signal.arm_pcm_watch(base);
        assert!(signal.verify() && q.attach_once() && q.arm_scope(s));
        let mut player = Playout::new(0);
        let mut out = [f32::NAN; PLAYED_WINDOW];
        let submit = |p: &mut Playout, ms: u64, n: usize, level: f32| {
            let when = at(base, ms);
            let mut pcm = vec![0i16; 2 * n];
            let mut pull: Pull = Box::new(move |o| o.fill(level));
            let mut chunk = p.staged.fill_checked(&mut pull, &signal, &q, 0, true, &mut pcm, || when);
            p.prepare_submit(&signal, &q, when, &mut chunk, &mut pcm);
            assert!(chunk.media_ok && chunk.contiguous);
            assert!(p.complete_submit(&signal, &q, &chunk, &pcm, n, NS + ms * 1_000_000, when).unwrap());
        };
        let graph = |p: &mut Playout, ms, queued| {
            let when = at(base, ms);
            let mut c = report(ms);
            c.queued = queued;
            c.buffered = 0;
            c.delay = 0;
            p.observe_clock(Some((c, when, when)), &q);
        };

        // First, establish and consume a real window on this live stream.
        submit(&mut player, 0, 1_344, 0.25);
        let first_queue = 1_344 - PLAYED_WINDOW as u64;
        graph(&mut player, 16, first_queue);
        graph(&mut player, 24, first_queue);
        let first = q.try_copy(s, at(base, 24), &mut out).unwrap();
        assert_eq!(out, [0.25; PLAYED_WINDOW]);

        // The graph advanced 20 ms (exactly one codec frame), but most of
        // that interval occurred BEFORE the next quantum was submitted.
        submit(&mut player, 43, 1_536, -0.5);
        let second_queue = 2_880 - (PLAYED_WINDOW + FRAME) as u64;
        graph(&mut player, 44, second_queue);
        assert_eq!(player.accepted, 2_880);
        assert!(q.try_copy(s, at(base, 44), &mut out).is_none(),
            "a late quantum yielded a presentation receipt for frames it could not have played");
        assert!(!q.receipt_current(s, first.sequence));

        // A fresh scope and coherent pair recover without opening a stream.
        // The repeated graph callback cannot reissue the same presentation.
        assert!(q.arm_scope(s));
        submit(&mut player, 48, 2 * FRAME, 0.0);
        let pending = (2 * FRAME - PLAYED_WINDOW) as u64;
        graph(&mut player, 52, pending);
        assert!(q.try_copy(s, at(base, 52), &mut out).is_none());
        graph(&mut player, 76, pending);
        let fresh = q.try_copy(s, at(base, 76), &mut out).unwrap();
        assert!(fresh.sequence > first.sequence);
        assert_eq!(out, [0.0; PLAYED_WINDOW]);
        graph(&mut player, 76, pending);
        assert!(q.try_copy(s, at(base, 76), &mut out).is_none());

        // Do not require old buffered frames to fit in the new quantum's
        // lifetime: only the final 95 samples came from this late submit.
        submit(&mut player, 94, 288, -0.25);
        graph(&mut player, 96, 193);
        let next = q.try_copy(s, at(base, 96), &mut out).unwrap();
        assert_eq!(next.sequence, fresh.sequence + 1);
        assert!(out[..FRAME].iter().all(|&v| v == 0.0));
        assert!(out[FRAME..].iter().all(|&v| v == -0.25));
    }

    #[test]
    fn m48p_clock_gap_after_stale_scope_publish_cuts_old_pcm_but_keeps_recovery() {
        use super::super::{Pull, Signal};

        let signal = Signal::default();
        let source = PresentedQueue::new();
        let old = scope(14);
        let resumed = scope(15);
        assert!(signal.verify() && source.attach_once() && source.arm_scope(old));
        let mut player = Playout::new(0);
        let base = PcmTime::now();
        signal.arm_pcm_watch(base);
        let submit = |p: &mut Playout, ms, pcm: &mut [i16], pull: &mut Pull| {
            let t = at(base, ms);
            p.sync_epoch(&signal);
            let mut chunk = p.staged.fill_checked(pull, &signal, &source, p.epoch, true, pcm, || t);
            p.prepare_submit(&signal, &source, t, &mut chunk, pcm);
            assert!(chunk.media_ok && chunk.contiguous);
            assert!(p.complete_submit(&signal, &source, &chunk, pcm, pcm.len() / 2,
                NS + ms * 1_000_000, t).unwrap());
        };
        let graph = |p: &mut Playout, ms, queued| {
            let t = at(base, ms);
            let mut c = report(ms);
            c.delay = 0;
            c.buffered = 0;
            c.queued = queued;
            p.observe_clock(Some((c, t, t)), &source);
        };

        let mut loud: Pull = Box::new(|o| o.fill(0.5));
        let n = FRAME + 256;
        let mut old_pcm = [0i16; (FRAME + 256) * 2];
        submit(&mut player, 0, &mut old_pcm, &mut loud);
        assert_eq!(player.staged.cursor, 256);
        assert_eq!(player.stable_samples, 256);
        graph(&mut player, 10, 960);
        graph(&mut player, 20, 480);
        assert_eq!(player.clock.presented.unwrap().frontier, (n - 480) as u64);

        // The validated end and a rejected reference are independent:
        // capture can rearm just before the actual device queue reaches zero.
        assert!(source.arm_scope(resumed));
        let fresh = source.begin_window().unwrap();
        graph(&mut player, 30, 0);
        assert!(player.history.ticket.is_none());
        let mut out = [f32::NAN; PLAYED_WINDOW];
        assert!(source.try_copy(resumed, at(base, 30), &mut out).is_none());
        player.observe_clock(None, &source); // no new buffer accepted, still the same end
        assert_eq!(player.staged.cursor, FRAME, "clock loss replayed a pre-gap suffix");
        assert_eq!(player.stable_samples, 0);
        assert!(source.begin_window().unwrap().same_scope(fresh));

        // Recovery uses new muted PCM, not the old stream's overlap/partial credit.
        let mut silent: Pull = Box::new(|_| {});
        let count = PLAYED_WINDOW + 128;
        let mut pcm = [1i16; (PLAYED_WINDOW + 128) * 2];
        submit(&mut player, 35, &mut pcm, &mut silent);
        assert!(pcm.iter().all(|&v| v == 0));
        assert_eq!(player.history.start, n as u64);
        assert_eq!(player.accepted, (n + count) as u64);
        graph(&mut player, 45, 128);
        assert!(source.try_copy(resumed, at(base, 45), &mut out).is_none());
        graph(&mut player, 58, 128);
        assert!(source.try_copy(old, at(base, 58), &mut out).is_none());
        let receipt = source.try_copy(resumed, at(base, 58), &mut out).unwrap();
        assert_eq!(out, [0.0; PLAYED_WINDOW]);
        assert!(source.receipt_current(resumed, receipt.sequence));
        assert!(source.try_copy(resumed, at(base, 58), &mut out).is_none());
    }

    fn post_cut_burst(rebuild: bool) {
        use super::super::{Pull, Signal};
        let base = PcmTime::now();
        let old = scope(14);
        let mut fresh = scope(15);
        let mut signal = Signal::default();
        let mut q = PresentedQueue::new();
        assert!(signal.verify() && q.attach_once() && q.arm_scope(old));
        let mut p = Playout::new(0);
        let submit = |p: &mut Playout, sig: &Signal, src: &PresentedQueue,
                      pull: &mut Pull, pcm: &mut [i16], mixed, completed| {
            let t = at(base, mixed);
            let mut chunk = p.staged.fill_checked(pull, sig, src, p.epoch, true, pcm, || t);
            p.prepare_submit(sig, src, t, &mut chunk, pcm);
            assert!(chunk.media_ok && chunk.contiguous);
            assert!(p.complete_submit(sig, src, &chunk, pcm, pcm.len() / 2,
                NS + completed * 1_000_000, at(base, completed)).unwrap());
        };
        let mut old_mix: Pull = Box::new(|out| out.fill(0.75));
        let mut tail = [0; 256 * 2];
        submit(&mut p, &signal, &q, &mut old_mix, &mut tail, 0, 1);
        assert!(tail.iter().all(|&v| v == 24576));
        assert_eq!(p.staged.cursor, 256);
        if rebuild {
            signal.retire();
            q.retire_source();
            signal = Signal::default();
            q = PresentedQueue::new();
            assert!(signal.verify() && q.attach_once());
            fresh.output_generation += 1;
            p = Playout::new(0);
        } else {
            q.discard();
            signal.discard_playback_pcm();
            p.sync_epoch(&signal);
        }
        assert!(q.arm_scope(fresh));
        let start = p.accepted;
        let graph = |p: &mut Playout, ms, pending| {
            let t = at(base, ms);
            let mut c = report(ms);
            c.delay = 0;
            c.buffered = 0;
            c.queued = pending;
            p.observe_clock(Some((c, t, t)), &q);
        };
        let mut pull: Pull = Box::new(|out| out.fill(-0.25));
        let mut pcm = [0; (PLAYED_WINDOW + 128) * 2];
        submit(&mut p, &signal, &q, &mut pull, &mut pcm, 2, 29);
        assert!(pcm.iter().all(|&v| v == -8192)); // no old tail
        graph(&mut p, 29, (PLAYED_WINDOW + 128) as u64);
        // Two more short returns must not erase the slow batch's admission time.
        for ms in [30, 31] {
            submit(&mut p, &signal, &q, &mut pull, &mut tail[..16 * 2], ms, ms);
        }
        assert_eq!(p.accepted, start + (PLAYED_WINDOW + 160) as u64);
        let mut out = [f32::NAN; PLAYED_WINDOW];
        graph(&mut p, 32, 160);
        assert!(q.try_copy(fresh, at(base, 32), &mut out).is_none(),
            "a 48 kHz recovery window was reported only 3 ms after its first submission");
        assert!(q.try_copy(old, at(base, 32), &mut out).is_none());

        // Two plausible graph reports prove exactly the same accepted media.
        graph(&mut p, 42, 160);
        graph(&mut p, 54, 160);
        let receipt = q.try_copy(fresh, at(base, 54), &mut out).unwrap();
        assert_eq!(receipt.origin, fresh);
        assert_eq!(out, [-0.25; PLAYED_WINDOW]);
        assert!(q.try_copy(fresh, at(base, 54), &mut out).is_none());
    }

    #[test]
    fn m57c_pcm_clear_cannot_backdate_burst_before_first_recovery_submit() {
        post_cut_burst(false);
    }

    #[test]
    fn m57c_rebuilt_stream_cannot_backdate_burst_before_first_recovery_submit() {
        post_cut_burst(true);
    }

}
