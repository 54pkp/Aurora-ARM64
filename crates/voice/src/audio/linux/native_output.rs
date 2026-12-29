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
const LIMIT: usize = 9_600; // strictly transient, at most 200ms, no persistence
const NS: u64 = 1_000_000_000;
const MAX_CLOCK_AGE: Duration = Duration::from_millis(60);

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
#[derive(Default)]
struct Timeline {
    prior: Option<(Clock, PcmTime)>,
    presented: Option<Progress>,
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
    /// Only a *later* STREAMING report, after the last accepted submission,
    /// can establish a playback frontier. queued/buffered are app frames;
    /// delay and elapsed are graph ticks. No chosen frame is called played
    /// from its successful submission or from an unsupported timebase.
    fn sample(
        &mut self,
        c: Clock,
        accepted: u64,
        last_accept_ns: u64,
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
        if let Some((old, old_at)) = self.prior {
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
        } else {
            self.prior = Some((c, before));
            return Ok(None);
        }
        self.prior = Some((c, before));
        // No accepted media newer than the time report; otherwise the
        // sample total and the graph snapshot are not a common observation.
        if last_accept_ns == 0 || report <= last_accept_ns {
            return Ok(None);
        }
        let graph_elapsed = (u128::from(age) * u128::from(c.rate_denom))
            / (u128::from(c.rate_num) * u128::from(NS));
        let remaining =
            u128::from(u64::try_from(c.delay).map_err(|_| ())?).saturating_sub(graph_elapsed);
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
        // The exact stream clock sample was taken between before/after.
        // The measured sub-ms bracket bounds our local monotonic/wall map.
        let half = span / 2;
        let at = PcmTime {
            monotonic: before.monotonic + half,
            wall: before.wall + half,
        };
        if let Some(prior) = self.presented {
            let advanced = frontier.checked_sub(prior.frontier).ok_or(())?;
            let dt = elapsed(at, prior.at).ok_or(())?;
            // A jump larger than clock elapsed (with measured bracket/quantum
            // tolerance) means dropped/reset frames, not observed playback.
            if dt > MAX_CLOCK_AGE
                || ns_for_frames(advanced).ok_or(())? > dt.as_nanos() as u64 + 2_000_000
            {
                return Err(());
            }
        }
        let p = Progress { frontier, at };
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
    fn append(&mut self, first: u64, ticket: Option<WindowTicket>, stereo: &[i16]) {
        let Some(ticket) = ticket else {
            self.clear();
            return;
        };
        if stereo.len() % 2 != 0 || stereo.len() / 2 > FRAME {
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
                1 if frames > 0 && frames as usize <= FRAME => Ok(Some(frames as usize)),
                0 => Ok(None),
                _ => Err(()),
            }
        }
        fn abort(&mut self) {
            unsafe { aurora_pw_abort(self.0.as_ptr()) }
        }
        fn submit(&mut self, pcm: &[i16]) -> Result<u64, ()> {
            if pcm.is_empty() || pcm.len() > FRAME * 2 || pcm.len() % 2 != 0 {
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
            self.source.retire_source();
            self.signal.fail(error.to_owned());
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
        let mut clock = Timeline::default();
        let mut history = History::default();
        let mut accepted = 0u64;
        let mut last_ns = 0u64;
        let mut epoch = state.signal.playback_epoch.load(Ordering::Acquire);
        let mut frame = [0f32; FRAME];
        let mut cursor = FRAME;
        let mut frame_ticket = None;
        let mut frame_admitted = false;
        let mut stable_samples = 0usize;
        let mut pcm = [0i16; FRAME * 2];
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
            let current_epoch = state.signal.playback_epoch.load(Ordering::Acquire);
            if current_epoch != epoch {
                epoch = current_epoch;
                cursor = FRAME;
                frame_ticket = None;
                frame_admitted = false;
                history.clear();
                clock = Timeline::default();
                stable_samples = 0;
                state.source.discard();
            }
            if state.signal.live() {
                if let Some((c, before, after)) = h.clock() {
                    match clock.sample(c, accepted, last_ns, before, after) {
                        Ok(Some(p)) => {
                            if history.publish(p, &state.source).is_err() {
                                history.clear();
                                state.source.discard();
                                clock = Timeline::default();
                            }
                        }
                        Ok(None) => {}
                        Err(()) => {
                            history.clear();
                            state.source.discard();
                            clock = Timeline::default();
                        }
                    }
                } else {
                    history.clear();
                    state.source.discard();
                    clock = Timeline::default();
                }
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
            let mut ticket: Option<WindowTicket> = None;
            let mut contiguous = true;
            let mut media_ok = verified;
            pcm[..n * 2].fill(0);
            if verified {
                for i in 0..n {
                    if cursor == FRAME {
                        frame.fill(0.0);
                        frame_ticket = state.source.begin_window(); // before Pull, not after
                        frame_admitted = false;
                        if let Some(_permit) = state.signal.admit_callback() {
                            pull(&mut frame);
                            frame_admitted = true;
                        } else {
                            contiguous = false;
                            frame_ticket = None;
                            media_ok = false;
                        }
                        cursor = 0;
                    }
                    media_ok &= frame_admitted;
                    if i == 0 {
                        ticket = frame_ticket;
                    } else if !ticket
                        .zip(frame_ticket)
                        .is_some_and(|(a, b)| a.same_scope(b))
                    {
                        contiguous = false;
                    }
                    let x = frame[cursor];
                    cursor += 1;
                    let x = if x.is_finite() {
                        (x * 32768.0).round() as i16
                    } else {
                        0
                    };
                    pcm[i * 2] = x;
                    pcm[i * 2 + 1] = x;
                }
            } else {
                cursor = FRAME;
                frame_ticket = None;
                frame_admitted = false;
                contiguous = false;
            }
            // Atomic per-stream admission is held across C queue; discard the
            // pending buffer if the policy changed while filling.
            let Some(_permit) = state.signal.admit_media() else {
                h.abort();
                break;
            };
            if state.signal.stopping() || (verified && !state.signal.live()) {
                h.abort();
                break;
            }
            if state.signal.playback_epoch.load(Ordering::Acquire) != epoch {
                // 1.0.5 cannot return a dequeued buffer. Submit only fresh
                // zeroes, retire its reference history; never replay the old
                // frame suffix. The accepted position still includes silence.
                pcm[..n * 2].fill(0);
                cursor = FRAME;
                frame_ticket = None;
                frame_admitted = false;
                media_ok = false;
                contiguous = false;
                history.clear();
            }
            match h.submit(&pcm[..n * 2]) {
                Ok(ns) => {
                    let Some(end) = accepted.checked_add(n as u64) else {
                        state.fail("native playback position overflow");
                        break;
                    };
                    if ns == 0 || (last_ns != 0 && ns <= last_ns) {
                        history.clear();
                        state.source.discard();
                        clock = Timeline::default();
                    } else if media_ok
                        && contiguous
                        && state.signal.live()
                        && state.signal.playback_epoch.load(Ordering::Acquire) == epoch
                    {
                        history.append(accepted, ticket, &pcm[..n * 2]);
                    } else {
                        if history.ticket.is_some() {
                            state.source.discard();
                        }
                        history.clear();
                    }
                    last_ns = ns;
                    accepted = end;
                    state.signal.io_pulse.fetch_add(1, Ordering::Relaxed);
                    if media_ok
                        && state.signal.live()
                        && state.signal.playback_epoch.load(Ordering::Acquire) == epoch
                    {
                        state.signal.note_pcm_transfer(PcmTime::now());
                        stable_samples += n;
                        if stable_samples >= FRAME {
                            stable_samples -= FRAME;
                            state.signal.pulse.fetch_add(1, Ordering::Relaxed);
                        }
                    } else {
                        stable_samples = 0;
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
                        link = Some(identity);
                        last_pulse = state.signal.pulse.load(Ordering::Relaxed);
                        state.signal.arm_pcm_watch(PcmTime::now());
                        if !state.signal.verify() {
                            break;
                        }
                    }
                    Ok(None) => {}
                    Err(_) => {
                        state.fail("native PipeWire graph route lost");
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
            let _ = tx.send(Err("native PipeWire output not verified".into()));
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
            let link = self.link.ok_or("native playback link unconfirmed")?;
            let proof = snapshot_until(|| {
                self.state.signal.stopping() || cancelled.load(Ordering::Acquire)
            })
            .and_then(|g| {
                self.state
                    .proof(&g, &self.chosen, &self.route, self.follows_default)
            });
            if !matches!(proof,Ok(Some(found)) if found==link.stream) {
                self.state
                    .fail("native playback route changed before activation");
                return Err("native playback route unconfirmed".into());
            }
            output_cancelled(cancelled)?;
            self.route()
                .ok_or_else(|| "native playback retired before activation".into())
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
                let _ = worker.join();
            }
        }
    }
    pub(super) fn open(
        device: Option<&str>,
        pull: Pull,
        cancelled: &AtomicBool,
    ) -> Result<Box<dyn Stream>, String> {
        output_cancelled(cancelled)?;
        let graph = snapshot(cancelled)?;
        let chosen = graph.pick(Direction::Output, device)?.clone();
        let route = graph.route(&chosen)?;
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
    pull: super::Pull,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Result<Box<dyn super::Stream>, String> {
    sdk::open(device, pull, cancelled)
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
}
