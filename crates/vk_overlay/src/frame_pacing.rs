//! Ticketed, native Wayland present pacing. Neither the overlay FPS counter nor
//! the independent fragment shading rate can establish a pacing receipt.
use crate::vk_abi::{VK_SUBOPTIMAL_KHR, VK_SUCCESS};
use std::collections::{HashMap, VecDeque};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

pub(super) const ACTIVE_WINDOW: Duration = Duration::from_millis(1500);
const CONNECTION_POLL: Duration = Duration::from_millis(2);
const MAX_EVIDENCE: usize = 64;
// Linux Instant may stop during system suspend. Only the monotonic clock
// schedules a frame; the second clock is a conservative continuity check.
// A wall-clock correction can invalidate evidence, never advance a deadline.
const CLOCK_SKEW: Duration = Duration::from_millis(50);

#[derive(Clone, Copy)]
pub(super) struct ClockSample {
    pub(super) mono: Instant,
    wall: SystemTime,
}

impl ClockSample {
    pub(super) fn now() -> Self {
        Self { mono: Instant::now(), wall: SystemTime::now() }
    }

    pub(super) fn continuous_age(self, prior: Self) -> Option<Duration> {
        let mono = self.mono.checked_duration_since(prior.mono)?;
        let wall = self.wall.duration_since(prior.wall).ok()?;
        (mono.abs_diff(wall) <= CLOCK_SKEW).then_some(mono)
    }

    #[cfg(test)]
    pub(super) fn advanced(self, mono: Duration, wall: Duration) -> Self {
        Self { mono: self.mono + mono, wall: self.wall + wall }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FramePacingPermit {
    pub connection_generation: u64,
    pub launch_generation: u64,
    pub output_generation: u64,
    pub request_id: u64,
    /// This is the live native Wayland present_source, never a raw WSI handle.
    pub chain_generation: u64,
    /// 0 revokes; otherwise 24 through 120.
    pub target_fps: u32,
}

impl FramePacingPermit {
    fn keyed(self) -> bool {
        self.connection_generation != 0
            && self.launch_generation != 0
            && self.output_generation != 0
            && self.request_id != 0
            && self.chain_generation != 0
    }

    fn same_scope(self, other: Self) -> bool {
        self.connection_generation == other.connection_generation
            && self.launch_generation == other.launch_generation
            && self.output_generation == other.output_generation
            && self.chain_generation == other.chain_generation
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FramePacingAdmission {
    /// Control accepted. This is not proof of pacing (Off leaves no lease).
    Armed,
    StaleOrUnknownChain,
    Unsupported,
    Conflict,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FramePacingCapability {
    pub chain_generation: u64,
    pub supported: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FramePacingEvidence {
    pub permit: FramePacingPermit,
    pub present_sequence: u64,
    /// Interval between driver call starts, not GPU or scan-out timing.
    pub interval_ns: u64,
    pub waited_ns: u64,
    pub call_duration_ns: u64,
    pub result: i32,
    pub per_chain_result: Option<i32>,
}

struct Source {
    dev: usize,
    instance: usize,
    accepted: Option<(u64, Instant)>,
    ambiguous_calls: usize,
}

struct Lease {
    permit: FramePacingPermit,
    last_call: Option<Instant>,
    // Rounding only, in units of 1/target_fps nanoseconds. Never credit
    // actual scheduler/driver lateness towards the next frame.
    rounding_credit: u32,
    busy: bool,
}

#[derive(Default)]
struct State {
    sources: HashMap<u64, Source>,
    connection: u64,
    last_request: u64,
    lease: Option<Lease>,
    sequence: u64,
    evidence: VecDeque<FramePacingEvidence>,
    clock: Option<ClockSample>,
    clock_epoch: u64,
}

impl State {
    fn cancel(&mut self) {
        self.lease = None;
        self.evidence.clear();
    }

    fn sync_connection(&mut self, generation: u64) {
        if self.connection != generation {
            self.cancel();
            self.connection = generation;
            self.last_request = 0;
        }
    }

    fn is_recent(&self, source: &Source, now: Instant) -> bool {
        self.connection != 0
            && source.ambiguous_calls == 0
            && source.accepted.is_some_and(|(connection, at)| {
                connection == self.connection
                    && now
                        .checked_duration_since(at)
                        .is_some_and(|age| age < ACTIVE_WINDOW)
            })
    }

    fn active_source(&self, source: u64, now: Instant) -> bool {
        self.sources
            .get(&source)
            .is_some_and(|s| self.is_recent(s, now))
            && self
                .sources
                .iter()
                .all(|(&id, s)| id == source || !self.is_recent(s, now))
    }

    fn expire_lease(&mut self, now: Instant) -> bool {
        if self.lease.as_ref().is_some_and(|lease| {
            !self.sources.get(&lease.permit.chain_generation).is_some_and(|source| self.is_recent(source, now))
        }) {
            self.cancel();
            return true;
        }
        false
    }

    fn observe_clock(&mut self, now: ClockSample) -> bool {
        if self.clock.replace(now).is_some_and(|last| now.continuous_age(last).is_none()) {
            self.clock_epoch = self.clock_epoch.saturating_add(1);
            self.cancel();
            for source in self.sources.values_mut() {
                source.accepted = None;
            }
            return true;
        }
        self.expire_lease(now.mono)
    }

    fn matching_lease(&self, permit: FramePacingPermit) -> bool {
        self.lease.as_ref().is_some_and(|l| l.permit == permit)
    }

    fn install(&mut self, permit: FramePacingPermit, now: Instant) -> FramePacingAdmission {
        use FramePacingAdmission::*;
        if !permit.keyed() || self.connection != permit.connection_generation {
            return StaleOrUnknownChain;
        }
        if permit.target_fps != 0 && period(permit.target_fps).is_none() {
            return Unsupported;
        }
        // A repeated ticket cannot resurrect a cooled-down source.
        self.expire_lease(now);
        if self.matching_lease(permit) {
            return Armed; // Keep the same live lease's clock and receipt sequence.
        }
        if permit.request_id <= self.last_request {
            return StaleOrUnknownChain;
        }
        if permit.target_fps == 0 {
            if self
                .lease
                .as_ref()
                .is_some_and(|lease| !lease.permit.same_scope(permit))
            {
                return StaleOrUnknownChain;
            }
            self.last_request = permit.request_id;
            self.cancel();
            return Armed;
        }
        if self
            .sources
            .values()
            .filter(|s| self.is_recent(s, now))
            .take(2)
            .count()
            > 1
        {
            return Conflict;
        }
        if !self.active_source(permit.chain_generation, now) {
            return StaleOrUnknownChain;
        }
        self.cancel();
        self.last_request = permit.request_id;
        self.lease = Some(Lease {
            permit,
            last_call: None,
            rounding_credit: 0,
            busy: false,
        });
        Armed
    }

    fn rewarm(&mut self, source: u64) {
        if let Some(s) = self.sources.get_mut(&source) {
            s.accepted = None;
        }
        if self
            .lease
            .as_ref()
            .is_some_and(|l| l.permit.chain_generation == source)
        {
            self.cancel();
        }
    }

    fn remove_source(&mut self, source: u64) {
        self.rewarm(source);
        self.sources.remove(&source);
    }

    fn remove_matching(&mut self, predicate: impl Fn(&Source) -> bool) {
        self.sources.retain(|_, source| !predicate(source));
        if self.lease.as_ref().is_some_and(|l| !self.sources.contains_key(&l.permit.chain_generation)) {
            self.cancel();
        }
    }

    /// Match the exact wait at the real driver-call boundary, not the earlier
    /// overlay/queue preparation. A freshly installed same-source permit may
    /// have appeared after that preparation: its first actual call is an
    /// unpaced anchor only. It is too late to sleep under the caller's locks.
    fn associate_wait(&mut self, source: u64, wait: Option<Waited>) -> (Option<Waited>, bool) {
        if let Some(wait) = wait.filter(|w| w.permit.chain_generation == source
            && self.lease.as_ref().is_some_and(|l| l.busy && l.permit == w.permit))
        {
            return (Some(wait), false);
        }
        let Some(lease) = self.lease.as_mut().filter(|l| l.permit.chain_generation == source) else {
            return (None, false);
        };
        if lease.busy || lease.last_call.is_some() {
            // An unmatched call overtook an already reserved/established
            // cadence. Do not borrow its sleep or old anchor, nor let a
            // later completion manufacture evidence across the ambiguity.
            self.rewarm(source);
            return (None, true);
        }
        let permit = lease.permit;
        lease.busy = true;
        // No old wait/deadline is transferable to a replacement ticket.
        // finish() may anchor this first accepted call, never emit Paced.
        (Some(Waited { permit, deadline: None, waited: Duration::ZERO }), false)
    }

    fn finish(&mut self, call: PresentCall, after: Instant, result: i32, per_chain: Option<i32>) {
        if self.connection != call.connection
            || self.clock_epoch != call.clock_epoch
            || self.clock_epoch == u64::MAX
        {
            return;
        }
        let Some(source) = self.sources.get_mut(&call.source) else {
            return;
        };
        if source.ambiguous_calls != 0
            || source.accepted.is_some_and(|(_, at)| at > after)
        {
            return;
        }
        let accepted = after.checked_duration_since(call.before).is_some_and(|age| age < ACTIVE_WINDOW)
            && matches!(result, VK_SUCCESS | VK_SUBOPTIMAL_KHR)
            && per_chain.is_none_or(|r| matches!(r, VK_SUCCESS | VK_SUBOPTIMAL_KHR));
        if accepted {
            source.accepted = Some((call.connection, after));
            self.sequence = self.sequence.saturating_add(1);
        } else {
            source.accepted = None;
        }

        // Another chain may have entered the driver before this permit was
        // installed. Its successful completion is a newly active competing
        // source just as much as its next begin would be: retire the lease
        // now rather than continue pacing or emitting the old proof until
        // the control worker's next poll. A retired chain cannot get here.
        if accepted && self.lease.as_ref().is_some_and(|l|
            l.permit.chain_generation != call.source)
        {
            self.cancel();
            return;
        }

        let Some(wait) = call.wait else { return };
        let Some(lease) = self
            .lease
            .as_mut()
            .filter(|l| l.busy && l.permit == wait.permit)
        else {
            return;
        };
        lease.busy = false;
        if !accepted {
            lease.last_call = None;
            lease.rounding_credit = 0;
            self.evidence.clear();
            return;
        }
        let previous = lease.last_call.replace(call.before);
        let Some(interval) = previous.and_then(|t| call.before.checked_duration_since(t)) else {
            lease.rounding_credit = 0;
            return;
        };
        let Some((step, next_credit)) = frame_step(lease.permit.target_fps, lease.rounding_credit)
        else { return };
        // Advance once at the accepted driver call (never on a heartbeat,
        // spurious wake or control reply). A skipped whole slot starts a
        // fresh sequence at the actual call: there is no time debt.
        lease.rounding_credit = if interval >= step && interval < step * 2 {
            next_credit
        } else {
            0
        };
        if wait.waited.is_zero()
            || !wait.deadline.is_some_and(|d| call.before >= d)
            || interval < step
        {
            return;
        }
        let Some(call_time) = after.checked_duration_since(call.before) else {
            return;
        };
        if self.sequence == u64::MAX {
            // Never repeat the terminal counter value as new evidence.
            self.cancel();
            return;
        }
        if self.evidence.len() == MAX_EVIDENCE {
            let _ = self.evidence.pop_front();
        }
        self.evidence.push_back(FramePacingEvidence {
            permit: wait.permit,
            present_sequence: self.sequence,
            interval_ns: nanos(interval),
            waited_ns: nanos(wait.waited),
            call_duration_ns: nanos(call_time),
            result,
            per_chain_result: per_chain,
        });
    }
}

fn nanos(value: Duration) -> u64 {
    value.as_nanos().min(u64::MAX as u128) as u64
}

// A sequence sums to ceil(N * 1e9 / fps) rather than N * ceil(1e9 / fps).
// Each interval differs by at most a nanosecond. With a fresh lease the
// first interval is still the conservative ceiling; no frame is budgeted
// before its exact cumulative boundary, even for 90/120 Hz.
fn frame_step(fps: u32, credit: u32) -> Option<(Duration, u32)> {
    if !(24..=120).contains(&fps) || credit >= fps {
        return None;
    }
    let units = 1_000_000_000u32 - credit;
    let ns = units.div_ceil(fps);
    Some((Duration::from_nanos(u64::from(ns)), ns * fps - units))
}

fn period(fps: u32) -> Option<Duration> {
    frame_step(fps, 0).map(|(step, _)| step)
}

fn deadline(last_call: Option<Instant>, now: Instant, period: Duration) -> Option<Instant> {
    // Late frames proceed once immediately, then anchor to the actual driver
    // call. No debt or catch-up bursts after a stall.
    last_call
        .filter(|&t| t <= now)
        .and_then(|t| t.checked_add(period))
        .filter(|&at| at > now)
}

#[derive(Clone, Copy)]
pub(super) struct Waited {
    permit: FramePacingPermit,
    deadline: Option<Instant>,
    waited: Duration,
}

pub(super) struct PresentCall {
    source: u64,
    connection: u64,
    clock_epoch: u64,
    wait: Option<Waited>,
    before: Instant,
}

#[derive(Default)]
struct Controller {
    state: Mutex<State>,
    changed: Condvar,
}

impl Controller {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Called before taking any Vulkan queue, device or swapchain state lock.
    /// The condvar releases the *pacer's own* state mutex during each sleep.
    fn wait(
        &self,
        source: u64,
        generation: impl Fn() -> u64,
        live: impl Fn() -> bool,
        clock: impl Fn() -> ClockSample,
    ) -> Option<Waited> {
        let mut state = self.lock();
        state.sync_connection(generation());
        let now = clock();
        if state.observe_clock(now) {
            self.changed.notify_all();
        }
        if !live() {
            state.rewarm(source);
            self.changed.notify_all();
            return None;
        }
        let lease = state
            .lease
            .as_mut()
            .filter(|l| l.permit.chain_generation == source)?;
        if lease.busy {
            // More than one caller for this chain would make the intended
            // cadence and identity of its next accepted call ambiguous.
            state.rewarm(source);
            self.changed.notify_all();
            return None;
        }
        let permit = lease.permit;
        let (step, _) = frame_step(permit.target_fps, lease.rounding_credit)?;
        let due = deadline(lease.last_call, now.mono, step);
        lease.busy = true;
        let mut waited = Duration::ZERO;
        if let Some(due) = due {
            loop {
                if generation() != permit.connection_generation
                    || !live()
                    || !state.matching_lease(permit)
                {
                    if state.matching_lease(permit) {
                        state.cancel();
                        self.changed.notify_all();
                    }
                    return None;
                }
                let observed = clock();
                if state.observe_clock(observed) {
                    self.changed.notify_all();
                    return None;
                }
                let Some(remaining) = due.checked_duration_since(observed.mono).filter(|d| !d.is_zero())
                else {
                    break;
                };
                let before_sleep = observed.mono;
                let (observed, _) = self
                    .changed
                    .wait_timeout(state, remaining.min(CONNECTION_POLL))
                    .unwrap_or_else(|e| e.into_inner());
                state = observed;
                let awake = clock();
                // This clock sample is used for measured waiting. It must
                // also be a continuity witness; otherwise a wall/suspend
                // discontinuity observed here and corrected before the next
                // loop would be silently ignored.
                if state.observe_clock(awake) {
                    self.changed.notify_all();
                    return None;
                }
                waited = waited.saturating_add(awake.mono.saturating_duration_since(before_sleep));
            }
        }
        Some(Waited {
            permit,
            deadline: due,
            waited,
        })
    }
}

static PACER: LazyLock<Controller> = LazyLock::new(Controller::default);

fn connection() -> u64 {
    crate::net::shared().connection_generation()
}

pub(crate) fn install_permit(permit: FramePacingPermit) -> FramePacingAdmission {
    let mut state = PACER.lock();
    state.sync_connection(connection());
    let now = ClockSample::now();
    state.observe_clock(now);
    let admission = state.install(permit, now.mono);
    PACER.changed.notify_all();
    admission
}

/// A heartbeat may renew the control-plane deadline, but it may not create
/// a pacing lease or revive one that the local clock/source already retired.
pub(crate) fn heartbeat_current(permit: FramePacingPermit) -> bool {
    let mut state = PACER.lock();
    state.sync_connection(connection());
    if state.observe_clock(ClockSample::now()) {
        PACER.changed.notify_all();
    }
    state.matching_lease(permit)
}

pub(crate) fn revoke_permit(connection_generation: u64) {
    let mut state = PACER.lock();
    state.sync_connection(connection());
    if state.connection == connection_generation {
        state.cancel();
    }
    PACER.changed.notify_all();
}

pub(crate) fn capabilities() -> Vec<FramePacingCapability> {
    let mut state = PACER.lock();
    state.sync_connection(connection());
    let now = ClockSample::now();
    if state.observe_clock(now) {
        PACER.changed.notify_all();
    }
    let mut capabilities: Vec<_> = state
        .sources
        .keys()
        .map(|&chain_generation| FramePacingCapability {
            chain_generation,
            supported: state.active_source(chain_generation, now.mono),
        })
        .collect();
    capabilities.sort_unstable_by_key(|c| c.chain_generation);
    capabilities
}

pub(crate) fn drain_evidence(connection_generation: u64) -> Vec<FramePacingEvidence> {
    let mut state = PACER.lock();
    state.sync_connection(connection());
    if state.connection != connection_generation || connection_generation == 0 {
        return Vec::new();
    }
    if state.observe_clock(ClockSample::now()) {
        PACER.changed.notify_all();
    }
    state.evidence.drain(..).collect()
}

pub(super) fn register(dev: usize, instance: usize, source: u64) {
    if source == 0 {
        return;
    }
    let mut state = PACER.lock();
    state.sources.insert(
        source,
        Source {
            dev,
            instance,
            accepted: None,
            ambiguous_calls: 0,
        },
    );
}

pub(super) fn retire(source: u64) {
    PACER.lock().remove_source(source);
    PACER.changed.notify_all();
}

pub(super) fn device_lost(dev: usize) {
    remove_matching(|source| source.dev == dev);
}

pub(super) fn instance_destroyed(instance: usize) {
    remove_matching(|source| source.instance == instance);
}

fn remove_matching(predicate: impl Fn(&Source) -> bool) {
    let mut state = PACER.lock();
    state.remove_matching(predicate);
    PACER.changed.notify_all();
}

/// Prevent re-admission and ignore singleton observations while a mixed or
/// otherwise unattributable presentation referencing this source is in flight.
pub(super) struct Ambiguous(Vec<u64>);

pub(super) fn ambiguous(sources: impl IntoIterator<Item = u64>) -> Ambiguous {
    let mut state = PACER.lock();
    let mut guarded = Vec::new();
    for id in sources {
        if let Some(source) = state.sources.get_mut(&id) {
            source.ambiguous_calls += 1;
            guarded.push(id);
            state.rewarm(id);
        }
    }
    if !guarded.is_empty() {
        PACER.changed.notify_all();
    }
    Ambiguous(guarded)
}

impl Drop for Ambiguous {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            let mut state = PACER.lock();
            for id in &self.0 {
                if let Some(source) = state.sources.get_mut(id) {
                    source.ambiguous_calls = source.ambiguous_calls.saturating_sub(1);
                }
            }
        }
    }
}

pub(super) fn wait(source: u64, live: impl Fn() -> bool) -> Option<Waited> {
    PACER.wait(source, connection, live, ClockSample::now)
}

/// Revalidate after any intervening overlay/queue work, directly before
/// calling the real downstream function exactly once.
pub(super) fn before_present(
    source: u64,
    wait: Option<Waited>,
    live: impl Fn() -> bool,
) -> Option<PresentCall> {
    let mut state = PACER.lock();
    let current = connection();
    state.sync_connection(current);
    let now = ClockSample::now();
    if state.observe_clock(now) {
        PACER.changed.notify_all();
    }
    if current == 0
        || !state
            .sources
            .get(&source)
            .is_some_and(|s| s.ambiguous_calls == 0)
        || !live()
    {
        state.rewarm(source);
        PACER.changed.notify_all();
        return None;
    }
    // A second native source is now presenting, not merely allocated.
    // Revoke before forwarding it; a later lease needs fresh unique readback.
    if state
        .lease
        .as_ref()
        .is_some_and(|l| l.permit.chain_generation != source)
    {
        state.cancel();
        PACER.changed.notify_all();
    }
    let (wait, retired) = state.associate_wait(source, wait);
    if retired { PACER.changed.notify_all(); }
    Some(PresentCall {
        source,
        connection: current,
        clock_epoch: state.clock_epoch,
        wait,
        before: now.mono,
    })
}

pub(super) fn after_present(
    call: PresentCall,
    after: Instant,
    result: i32,
    per_chain: Option<i32>,
    live: impl Fn() -> bool,
) {
    let mut state = PACER.lock();
    state.sync_connection(connection());
    if state.observe_clock(ClockSample::now()) {
        PACER.changed.notify_all();
    }
    if live() {
        let had_lease = state.lease.is_some();
        state.finish(call, after, result, per_chain);
        if had_lease && state.lease.is_none() { PACER.changed.notify_all(); }
    } else {
        state.rewarm(call.source);
        PACER.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vk_abi::{VK_ERROR_OUT_OF_DATE_KHR, VK_ERROR_SURFACE_LOST_KHR};

    const CONNECTION: u64 = 3;
    const CHAIN: u64 = 47;
    fn ticket(id: u64, target_fps: u32) -> FramePacingPermit {
        FramePacingPermit {
            connection_generation: CONNECTION,
            launch_generation: 11,
            output_generation: 12,
            request_id: id,
            chain_generation: CHAIN,
            target_fps,
        }
    }

    fn native_state(now: Instant) -> State {
        let mut s = State {
            connection: CONNECTION,
            ..Default::default()
        };
        s.sources.insert(
            CHAIN,
            Source {
                dev: 1,
                instance: 2,
                accepted: Some((CONNECTION, now)),
                ambiguous_calls: 0,
            },
        );
        s
    }

    fn call(
        s: &mut State,
        permit: FramePacingPermit,
        before: Instant,
        deadline: Option<Instant>,
        waited: Duration,
        aggregate: i32,
        item: Option<i32>,
    ) {
        if let Some(lease) = s.lease.as_mut().filter(|l| l.permit == permit) {
            lease.busy = true;
        }
        s.finish(
            PresentCall {
                source: permit.chain_generation,
                connection: permit.connection_generation,
                clock_epoch: s.clock_epoch,
                before,
                wait: Some(Waited {
                    permit,
                    deadline,
                    waited,
                }),
            },
            before + Duration::from_micros(50),
            aggregate,
            item,
        );
    }

    #[test]
    fn w19_native_frame_pacing_targets_and_slow_frame_no_debt() {
        let now = Instant::now();
        for fps in [24, 30, 40, 45, 60, 90, 120] {
            let p = period(fps).unwrap();
            assert_eq!(nanos(p), 1_000_000_000_u64.div_ceil(u64::from(fps)));
            assert_eq!(deadline(None, now, p), None);
            assert_eq!(deadline(Some(now), now, p), Some(now + p));
            assert_eq!(deadline(Some(now), now + p, p), None);
            assert_eq!(deadline(Some(now), now + p * 6, p), None);
            let slow = now + p * 6;
            assert_eq!(deadline(Some(slow), slow, p), Some(slow + p));
        }
        for unsupported in [0, 1, 23, 121, u32::MAX] {
            assert_eq!(period(unsupported), None);
        }
    }

    #[test]
    fn m28w_exact_driver_boundaries_do_not_enter_a_fractional_tail_wait() {
        // Exercise the actual wait -> finish boundary using only synthetic
        // instants. Stop a regressed extra timed wait after its first wake.
        let start = ClockSample::now();
        for fps in 24..=120 {
            let cap = ticket(1, fps);
            let mut state = native_state(start.mono);
            assert_eq!(state.install(cap, start.mono), FramePacingAdmission::Armed);
            call(&mut state, cap, start.mono, None, Duration::ZERO, VK_SUCCESS, None);
            let controller = Controller { state: Mutex::new(state), changed: Condvar::new() };
            for tick in 1..=u64::from(fps) * 2 {
                let offset = Duration::from_nanos((tick * 1_000_000_000).div_ceil(u64::from(fps)));
                let at = start.advanced(offset, offset);
                let reads = std::cell::Cell::new(0);
                let wait = controller.wait(CHAIN, || CONNECTION, || true, || {
                    let n = reads.get() + 1;
                    reads.set(n);
                    if n <= 2 { at } else { at.advanced(ACTIVE_WINDOW, ACTIVE_WINDOW) }
                }).unwrap();
                assert!(wait.deadline.is_none() && wait.waited.is_zero(),
                    "spurious boundary sleep at {fps} fps, tick {tick}");
                assert_eq!(reads.get(), 1);
                let mut state = controller.lock();
                let (wait, retired) = state.associate_wait(CHAIN, Some(wait));
                assert!(!retired);
                let epoch = state.clock_epoch;
                state.finish(PresentCall { source: CHAIN, connection: CONNECTION, clock_epoch: epoch,
                    before: at.mono, wait }, at.mono, VK_SUCCESS, None);
                assert!(state.evidence.is_empty()); // no measured wait
            }
        }
    }

    #[test]
    fn m28w_fraction_is_local_to_one_continuous_accepted_cadence() {
        use FramePacingAdmission::Armed;
        let now = Instant::now();
        let mut s = native_state(now);
        for (i, fps) in [90, 120, 59, 24].into_iter().enumerate() {
            let cap = ticket((i as u64) * 2 + 1, fps);
            let start = now + Duration::from_millis(i as u64 * 120);
            assert_eq!(s.install(cap, start), Armed);
            let lease = s.lease.as_ref().unwrap();
            assert_eq!((lease.last_call, lease.rounding_credit), (None, 0));
            call(&mut s, cap, start, None, Duration::ZERO, VK_SUCCESS, None);
            let first = period(fps).unwrap();
            let at = start + first;
            call(&mut s, cap, at, Some(at), first, VK_SUCCESS, None);
            let credit = s.lease.as_ref().unwrap().rounding_credit;
            assert!(credit > 0 && credit < fps);
            assert_eq!(s.install(cap, at + Duration::from_micros(50)), Armed);
            assert_eq!(s.lease.as_ref().unwrap().rounding_credit, credit);
            // A real measured floor-sized interval is eligible for readback
            // only after the previous conservative ceiling provided credit.
            let second = frame_step(fps, credit).unwrap().0;
            let next = at + second;
            call(&mut s, cap, next, Some(next), second, VK_SUCCESS, None);
            assert_eq!(s.evidence.len(), 2);
            assert_eq!(s.evidence.back().unwrap().interval_ns, nanos(second));
            let late = next + first * 3;
            call(&mut s, cap, late, None, Duration::ZERO, VK_SUCCESS, None);
            let lease = s.lease.as_ref().unwrap();
            assert_eq!((lease.last_call, lease.rounding_credit), (Some(late), 0));
            assert_eq!(deadline(lease.last_call, late, frame_step(fps, lease.rounding_credit).unwrap().0),
                Some(late + first));
            assert_eq!(s.install(ticket(cap.request_id + 1, 0), late + Duration::from_micros(50)), Armed);
            assert!(s.lease.is_none() && s.evidence.is_empty());
        }
    }

    #[test]
    fn w19_native_frame_pacing_admission_off_replay_and_auth_scope() {
        use FramePacingAdmission::*;
        let now = Instant::now();
        let mut s = native_state(now);
        let active = ticket(1, 60);
        assert_eq!(s.install(ticket(1, 121), now), Unsupported);
        let mut wrong = active;
        wrong.connection_generation += 1;
        assert_eq!(s.install(wrong, now), StaleOrUnknownChain);
        wrong = active;
        wrong.chain_generation += 1;
        assert_eq!(s.install(wrong, now), StaleOrUnknownChain);
        wrong = active;
        wrong.output_generation = 0;
        assert_eq!(s.install(wrong, now), StaleOrUnknownChain);
        assert_eq!(s.install(active, now), Armed);
        s.lease.as_mut().unwrap().last_call = Some(now);
        assert_eq!(s.install(active, now), Armed);
        assert_eq!(s.lease.as_ref().unwrap().last_call, Some(now));
        assert_eq!(s.install(ticket(1, 0), now), StaleOrUnknownChain);
        let wrong_off = FramePacingPermit {
            launch_generation: 99,
            ..ticket(2, 0)
        };
        assert_eq!(s.install(wrong_off, now), StaleOrUnknownChain);
        assert_eq!(s.install(ticket(2, 0), now), Armed);
        assert!(s.lease.is_none());
        assert_eq!(s.install(active, now), StaleOrUnknownChain);
        assert_eq!(
            s.install(ticket(3, 40), now + ACTIVE_WINDOW),
            StaleOrUnknownChain
        );
    }

    #[test]
    fn w19_native_frame_pacing_receipt_requires_measured_wait_and_exact_accepted_call() {
        let now = Instant::now();
        let mut s = native_state(now);
        let permit = ticket(1, 40);
        let step = period(40).unwrap();
        assert_eq!(s.install(permit, now), FramePacingAdmission::Armed);
        assert!(s.evidence.is_empty()); // Not cap/armed.
        call(&mut s, permit, now, None, Duration::ZERO, VK_SUCCESS, None);
        assert!(s.evidence.is_empty()); // First accepted call is just an anchor.
        let early = now + step / 2;
        call(
            &mut s,
            permit,
            early,
            Some(now + step),
            step / 4,
            VK_SUCCESS,
            Some(VK_SUCCESS),
        );
        assert!(s.evidence.is_empty()); // Merely waiting is not enough.
        let late = early + step * 3;
        call(&mut s, permit, late, None, Duration::ZERO, VK_SUCCESS, None);
        assert!(s.evidence.is_empty()); // Naturally slow.
        let paced = late + step;
        call(
            &mut s,
            permit,
            paced,
            Some(paced),
            step / 2,
            VK_SUBOPTIMAL_KHR,
            Some(VK_SUCCESS),
        );
        let e = s.evidence.pop_front().unwrap();
        assert_eq!(e.permit, permit);
        assert_eq!(e.present_sequence, 4);
        assert_eq!(e.waited_ns, nanos(step / 2));
        assert_eq!(e.interval_ns, nanos(step));
        assert_eq!(e.call_duration_ns, 50_000);
        assert_eq!(
            (e.result, e.per_chain_result),
            (VK_SUBOPTIMAL_KHR, Some(VK_SUCCESS))
        );
        for (aggregate, per_chain) in [
            (VK_ERROR_OUT_OF_DATE_KHR, Some(VK_SUCCESS)),
            (VK_SUCCESS, Some(VK_ERROR_SURFACE_LOST_KHR)),
        ] {
            let at = s.lease.as_ref().unwrap().last_call.unwrap_or(paced) + step;
            call(&mut s, permit, at, Some(at), step, aggregate, per_chain);
            assert!(s.evidence.is_empty());
            assert!(s.lease.as_ref().unwrap().last_call.is_none());
        }
    }

    #[test]
    fn w19_native_frame_pacing_mixed_retire_reconnect_and_takeover_cannot_reuse_evidence() {
        let now = Instant::now();
        let mut s = native_state(now);
        let first = ticket(1, 60);
        let step = period(60).unwrap();
        assert_eq!(s.install(first, now), FramePacingAdmission::Armed);
        call(&mut s, first, now, None, Duration::ZERO, VK_SUCCESS, None);
        s.rewarm(CHAIN); // Mixed / untracked call or controller conflict takeover.
        s.sources.get_mut(&CHAIN).unwrap().ambiguous_calls = 1;
        call(
            &mut s,
            first,
            now + step,
            Some(now + step),
            step,
            VK_SUCCESS,
            None,
        );
        assert!(!s.active_source(CHAIN, now + step));
        assert!(s.evidence.is_empty());
        assert!(s.lease.is_none());
        s.sources.get_mut(&CHAIN).unwrap().ambiguous_calls = 0;
        let next = ticket(2, 90);
        assert_eq!(
            s.install(next, now + step),
            FramePacingAdmission::StaleOrUnknownChain
        );
        let later = now + step * 2;
        call(&mut s, first, later, None, Duration::ZERO, VK_SUCCESS, None);
        s.sources.insert(
            CHAIN + 1,
            Source {
                dev: 1,
                instance: 2,
                accepted: None,
                ambiguous_calls: 0,
            },
        );
        assert!(s.active_source(CHAIN, later + step)); // Dormant allocation is not a second active chain.
        s.sources.get_mut(&(CHAIN + 1)).unwrap().accepted = Some((CONNECTION, later));
        assert_eq!(
            s.install(next, later + step),
            FramePacingAdmission::Conflict
        );
        s.remove_source(CHAIN + 1);
        assert_eq!(s.install(next, later + step), FramePacingAdmission::Armed);
        s.remove_source(CHAIN); // Exact present_source retired at recreate.
        call(
            &mut s,
            next,
            later + step * 2,
            Some(later + step * 2),
            step,
            VK_SUCCESS,
            None,
        );
        assert!(s.evidence.is_empty());
        s.sync_connection(0);
        s.sync_connection(CONNECTION + 2);
        assert_eq!(
            s.install(next, later + step * 3),
            FramePacingAdmission::StaleOrUnknownChain
        );
    }

    #[test]
    fn w19_native_frame_pacing_wait_releases_mutex_and_revocation_interrupts() {
        // The simulated clock holds the caller before its deadline regardless
        // of the test scheduler, without fabricating an invalid future anchor.
        let clock = ClockSample::now();
        let mut s = native_state(clock.mono);
        let permit = ticket(1, 24);
        assert_eq!(s.install(permit, clock.mono), FramePacingAdmission::Armed);
        s.lease.as_mut().unwrap().last_call = Some(clock.mono);
        let controller = Controller {
            state: Mutex::new(s),
            changed: Condvar::new(),
        };
        let interrupted = std::thread::scope(|scope| {
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let c = &controller;
            let waiter = scope.spawn(move || {
                let calls = std::cell::Cell::new(0);
                c.wait(
                    CHAIN,
                    || {
                        let i = calls.get() + 1;
                        calls.set(i);
                        if i == 2 {
                            let _ = entered_tx.send(());
                        }
                        CONNECTION
                    },
                    || true,
                    || clock,
                )
                .is_none()
            });
            let entered = entered_rx.recv_timeout(Duration::from_secs(2)).is_ok();
            controller.lock().cancel();
            controller.changed.notify_all();
            entered && waiter.join().unwrap()
        });
        assert!(interrupted);
    }

    #[test]
    fn w52_pause_expiry_clears_receipts_and_requires_new_ticket() {
        use FramePacingAdmission::*;
        let start = ClockSample::now();
        let mut s = native_state(start.mono);
        assert!(!s.observe_clock(start));
        let old = ticket(1, 60);
        let p = period(60).unwrap();
        assert_eq!(s.install(old, start.mono), Armed);
        call(&mut s, old, start.mono, None, Duration::ZERO, VK_SUCCESS, None);
        call(&mut s, old, start.mono + p, Some(start.mono + p), p, VK_SUCCESS, None);
        assert_eq!(s.evidence.len(), 1);

        let accepted = s.sources[&CHAIN].accepted.unwrap().1;
        let age = accepted.duration_since(start.mono) + ACTIVE_WINDOW;
        let resumed = start.advanced(age, age);
        assert!(s.observe_clock(resumed));
        assert!(s.lease.is_none() && s.evidence.is_empty());
        assert_eq!(s.install(old, resumed.mono), StaleOrUnknownChain);
        let next = ticket(2, 120);
        assert_eq!(s.install(next, resumed.mono), StaleOrUnknownChain);
        // A real present warms the same live source again, but its old ticket
        // never comes back and the new rate starts without the old deadline.
        call(&mut s, old, resumed.mono, None, Duration::ZERO, VK_SUCCESS, None);
        let fresh = resumed.mono + Duration::from_micros(50);
        assert_eq!(s.install(old, fresh), StaleOrUnknownChain);
        assert_eq!(s.install(next, fresh), Armed);
        assert_eq!(s.lease.as_ref().unwrap().last_call, None);
        assert!(s.evidence.is_empty());
    }

    #[test]
    fn w52_suspend_without_monotonic_advance_retires_inflight_and_device_rebuild() {
        use FramePacingAdmission::*;
        let before = ClockSample::now();
        let mut s = native_state(before.mono);
        assert!(!s.observe_clock(before));
        let old = ticket(1, 60);
        assert_eq!(s.install(old, before.mono), Armed);
        let queued = PresentCall { source: CHAIN, connection: CONNECTION, clock_epoch: s.clock_epoch, wait: None, before: before.mono };
        let elapsed = Duration::from_millis(5);
        let after = before.advanced(elapsed, Duration::from_secs(5));
        assert!(s.observe_clock(after));
        s.finish(queued, after.mono, VK_SUCCESS, None);
        assert!(!s.active_source(CHAIN, after.mono));
        assert!(s.lease.is_none() && s.evidence.is_empty());

        // A separately live device becomes the only authorized source. Old
        // device retirement/recreation cannot clear that other device's lease.
        let other = CHAIN + 1;
        s.sources.insert(other, Source {
            dev: 3, instance: 4, accepted: Some((CONNECTION, after.mono)), ambiguous_calls: 0,
        });
        let next = FramePacingPermit { chain_generation: other, output_generation: 13, ..ticket(2, 120) };
        assert_eq!(s.install(next, after.mono), Armed);
        s.remove_matching(|src| src.dev == 1);
        assert!(s.matching_lease(next));
        s.sources.insert(CHAIN + 2, Source { dev: 1, instance: 2, accepted: None, ambiguous_calls: 0 });
        assert!(s.matching_lease(next) && !s.active_source(CHAIN + 2, after.mono));
        s.remove_matching(|src| src.instance == 4);
        assert!(s.lease.is_none() && s.evidence.is_empty());
        assert_eq!(s.install(next, after.mono), StaleOrUnknownChain);
    }

    #[test]
    fn w52_cap_installed_between_wait_and_driver_call_anchors_only_the_new_ticket() {
        use FramePacingAdmission::*;
        let now = Instant::now();
        let mut s = native_state(now);
        let old = ticket(1, 24);
        assert_eq!(s.install(old, now), Armed);
        s.lease.as_mut().unwrap().busy = true;
        let old_wait = Waited { permit: old, deadline: Some(now), waited: period(24).unwrap() };
        let new = FramePacingPermit { output_generation: old.output_generation + 1, ..ticket(2, 120) };
        assert_eq!(s.install(new, now), Armed);
        let (actual, retired) = s.associate_wait(CHAIN, Some(old_wait));
        assert!(!retired);
        let anchor = actual.expect("actual first call of the newly admitted ticket");
        assert_eq!(anchor.permit, new);
        assert!(anchor.waited.is_zero() && anchor.deadline.is_none());
        assert!(s.lease.as_ref().unwrap().busy);
        let step = period(120).unwrap();
        let before = now + Duration::from_millis(2);
        s.finish(PresentCall { source: CHAIN, connection: CONNECTION,
            clock_epoch: s.clock_epoch, wait: Some(anchor), before },
            before + Duration::from_micros(50), VK_SUCCESS, None);
        assert_eq!(s.lease.as_ref().unwrap().last_call, Some(before));
        assert!(s.evidence.is_empty());
        let next_due = deadline(s.lease.as_ref().unwrap().last_call, before + step/2, step);
        assert_eq!(next_due, Some(before + step));
        call(&mut s, new, before + step, next_due, step/2, VK_SUCCESS, None);
        assert_eq!(s.evidence.len(), 1);
        assert_eq!(s.evidence[0].permit, new);
        assert_eq!(s.evidence[0].interval_ns, nanos(step));

        // Explicit Off, including an old outstanding wait, cannot leave a
        // cap anchor on the next real uncapped driver call.
        let off = FramePacingPermit { request_id: 3, target_fps: 0, ..new };
        let later = before + step * 2;
        assert_eq!(s.install(off, later), Armed);
        assert!(s.lease.is_none() && s.evidence.is_empty());
        let (actual, retired) = s.associate_wait(CHAIN, Some(old_wait));
        assert!(actual.is_none() && !retired);
        assert!(s.lease.is_none());
    }

    #[test]
    fn w52_wake_measurement_clock_rejects_discontinuity_before_next_poll() {
        let start = ClockSample::now();
        let mut s = native_state(start.mono);
        let permit = ticket(1, 24);
        assert_eq!(s.install(permit, start.mono), FramePacingAdmission::Armed);
        s.lease.as_mut().unwrap().last_call = Some(start.mono);
        let controller = Controller {state: Mutex::new(s), changed: Condvar::new()};
        let samples = std::cell::Cell::new(0);
        let waited = controller.wait(CHAIN, || CONNECTION, || true, || {
            let n = samples.get() + 1;
            samples.set(n);
            match n {
                1 | 2 => start,
                // The measured sleep endpoint saw a clock discontinuity.
                3 => start.advanced(Duration::from_millis(1), Duration::from_secs(5)),
                // It would look continuous again at the subsequent poll.
                _ => start.advanced(Duration::from_secs(1), Duration::from_secs(1)),
            }
        });
        assert!(waited.is_none());
        assert_eq!(samples.get(), 3);
        let s = controller.lock();
        assert!(s.lease.is_none() && s.evidence.is_empty());
        assert!(!s.active_source(CHAIN, start.mono + Duration::from_millis(1)));
    }

    #[test]
    fn w52_competing_chain_already_in_driver_retires_new_lease_on_completion() {
        use FramePacingAdmission::*;
        let now = Instant::now();
        let mut s = native_state(now);
        let other = CHAIN + 1;
        s.sources.insert(other, Source {dev: 7, instance: 8, accepted: None, ambiguous_calls: 0});
        // B started before A's newly authorized cap; at install B had
        // never completed a real present and was only an allocated source.
        let inflight = PresentCall { source: other, connection: CONNECTION,
            clock_epoch: s.clock_epoch, wait: None, before: now };
        let cap = ticket(1, 60);
        assert_eq!(s.install(cap, now + Duration::from_micros(10)), Armed);
        s.lease.as_mut().unwrap().busy = true;
        let at = now + Duration::from_micros(50);
        s.finish(inflight, at, VK_SUCCESS, None);
        assert!(s.lease.is_none() && s.evidence.is_empty());
        assert!(!s.active_source(CHAIN, at) && !s.active_source(other, at));
        assert_eq!(s.install(ticket(2, 120), at), Conflict);
        s.remove_source(other);
        assert_eq!(s.install(ticket(3, 120), at), Armed);

        // A late completion from a genuinely retired old swapchain is not
        // active competing evidence and cannot hurt the valid successor.
        let late = PresentCall { source: other, connection: CONNECTION,
            clock_epoch: s.clock_epoch, wait: None, before: now };
        s.finish(late, at + Duration::from_micros(10), VK_SUCCESS, None);
        assert!(s.matching_lease(ticket(3, 120)));
    }

    #[test]
    fn w52_unmatched_present_never_reuses_busy_or_established_cadence() {
        use FramePacingAdmission::*;
        let now = Instant::now();
        for busy in [true, false] {
            let mut s = native_state(now);
            let permit = ticket(1, 60);
            assert_eq!(s.install(permit, now), Armed);
            let lease = s.lease.as_mut().unwrap();
            lease.busy = busy;
            if !busy { lease.last_call = Some(now); }
            let (wait, retired) = s.associate_wait(CHAIN, None);
            assert!(retired && wait.is_none());
            assert!(s.lease.is_none() && s.evidence.is_empty());
            assert!(!s.active_source(CHAIN, now));
            assert_eq!(s.install(permit, now), StaleOrUnknownChain);
        }
        // No existing sleep; a fresh actual driver call under a new 24Hz
        // permission may be the first anchor, but never the first receipt.
        let mut s = native_state(now);
        let permit = ticket(1, 24);
        assert_eq!(s.install(permit, now), Armed);
        let (anchor, retired) = s.associate_wait(CHAIN, None);
        assert!(!retired);
        let anchor = anchor.unwrap();
        assert!(anchor.waited.is_zero() && anchor.deadline.is_none());
        s.finish(PresentCall {source: CHAIN, connection: CONNECTION,
            clock_epoch: s.clock_epoch, wait: Some(anchor), before: now},
            now + Duration::from_micros(50), VK_ERROR_OUT_OF_DATE_KHR, None);
        assert!(s.evidence.is_empty());
        assert!(s.lease.as_ref().unwrap().last_call.is_none());
        assert!(!s.active_source(CHAIN, now + Duration::from_micros(50)));
    }

    #[test]
    fn w52_60_to_120_wakes_old_waiter_without_cancelling_successor() {
        use FramePacingAdmission::*;
        let clock = ClockSample::now();
        let first = ticket(1, 60);
        let next = FramePacingPermit { output_generation: first.output_generation + 1, ..ticket(2, 120) };
        let mut s = native_state(clock.mono);
        assert_eq!(s.install(first, clock.mono), Armed);
        s.lease.as_mut().unwrap().last_call = Some(clock.mono);
        let controller = Controller { state: Mutex::new(s), changed: Condvar::new() };
        let interrupted = std::thread::scope(|scope| {
            let (tx, rx) = std::sync::mpsc::channel();
            let c = &controller;
            let waiter = scope.spawn(move || {
                let count = std::cell::Cell::new(0);
                c.wait(CHAIN, || {
                    let n = count.get() + 1;
                    count.set(n);
                    if n == 2 { let _ = tx.send(()); }
                    CONNECTION
                }, || true, || clock).is_none()
            });
            let arrived = rx.recv_timeout(Duration::from_secs(2)).is_ok();
            let result = controller.lock().install(next, clock.mono);
            controller.changed.notify_all();
            let stopped = waiter.join().unwrap();
            arrived && result == Armed && stopped
        });
        assert!(interrupted);
        let guard = controller.lock();
        let lease = guard.lease.as_ref().unwrap();
        assert_eq!(lease.permit, next);
        assert_eq!(lease.last_call, None);
        assert!(!lease.busy && guard.evidence.is_empty());
        assert_eq!(period(next.target_fps), Some(Duration::from_nanos(8_333_334)));
        assert_eq!(deadline(Some(clock.mono + Duration::from_secs(1)), clock.mono, period(60).unwrap()), None);
    }

    #[test]
    fn m47p_live_wait_receipts_follow_only_the_current_virtual_cadence() {
        use FramePacingAdmission::*;
        let start = ClockSample::now();
        let controller = Controller {
            state: Mutex::new(native_state(start.mono)),
            changed: Condvar::new(),
        };
        let forward = |prepare: ClockSample, driver: ClockSample, due, measured| {
            let reads = std::cell::Cell::new(0);
            let wait = controller.wait(CHAIN, || CONNECTION, || true, || {
                let n = reads.get();
                reads.set(n + 1);
                match n {
                    0 | 1 => prepare,
                    2 | 3 => driver,
                    // Bound a broken deadline without any real clock dependency.
                    _ => driver.advanced(ACTIVE_WINDOW, ACTIVE_WINDOW),
                }
            });
            assert_eq!(wait.map(|w| w.deadline), Some(due));
            assert_eq!(wait.map(|w| w.waited), Some(measured));
            assert_eq!(reads.get(), if due.is_some() { 4 } else { 1 });
            let mut state = controller.lock();
            let (wait, retired) = state.associate_wait(CHAIN, wait);
            assert!(wait.is_some() && !retired);
            let epoch = state.clock_epoch;
            let end = driver.mono + Duration::from_nanos(1);
            state.finish(PresentCall { source: CHAIN, connection: CONNECTION,
                clock_epoch: epoch, wait, before: driver.mono }, end, VK_SUCCESS, None);
            assert_eq!(state.lease.as_ref().unwrap().last_call, Some(driver.mono));
        };
        let mono_wall = |ns| start.advanced(Duration::from_nanos(ns), Duration::from_nanos(ns));
        let one_ns = Duration::from_nanos(1);

        // Exercise exact cumulative fractional boundaries with an actual
        // measured wait, not an injected Waited or a preloaded lease anchor.
        let mut last = start;
        for (i, rate) in (24..=120).enumerate() {
            let cap = FramePacingPermit {
                output_generation: 12 + i as u64,
                ..ticket(i as u64 + 1, rate)
            };
            let seq_start = i as u64 * 200_000_000 + 2;
            let anchor = mono_wall(seq_start);
            assert_eq!(controller.lock().install(cap, anchor.mono), Armed);
            assert!(controller.lock().evidence.is_empty());
            forward(anchor, anchor, None, Duration::ZERO);
            assert!(controller.lock().evidence.is_empty());
            let mut prev_ns = 0;
            for tick in 1..=4u64 {
                let offset = (tick * 1_000_000_000).div_ceil(u64::from(rate));
                let due = mono_wall(seq_start + offset);
                forward(mono_wall(seq_start + offset - 1), due, Some(due.mono), one_ns);
                let mut state = controller.lock();
                let evidence = state.evidence.pop_front().expect("measured current cadence");
                assert_eq!(evidence.permit, cap);
                assert_eq!(evidence.interval_ns, offset - prev_ns);
                assert_eq!((evidence.waited_ns, evidence.call_duration_ns), (1, 1));
                assert!(state.evidence.is_empty());
                prev_ns = offset;
            }
            // Driver was late by several complete slots. The next call anchors
            // again at the actual arrival; no previous slot may be caught up.
            if rate == 120 {
                let late = mono_wall(seq_start + prev_ns + 45_000_000);
                forward(late, late, None, Duration::ZERO);
                assert!(controller.lock().evidence.is_empty());
                let actual_due = seq_start + prev_ns + 45_000_000 + 8_333_334;
                last = mono_wall(actual_due);
                forward(mono_wall(actual_due - 1), last, Some(last.mono), one_ns);
                assert_eq!(controller.lock().evidence[0].interval_ns, 8_333_334);
            }
        }

        // Off revokes exactly the current output; an old positive receipt
        // must never survive or become a cap anchor after resumption.
        let current = controller.lock().lease.as_ref().unwrap().permit;
        let off = FramePacingPermit { request_id: current.request_id + 1,
            target_fps: 0, ..current };
        let off_at = last.advanced(one_ns, one_ns);
        assert_eq!(controller.lock().install(off, off_at.mono), Armed);
        assert!(controller.wait(CHAIN, || CONNECTION, || true, || off_at).is_none());
        assert!(controller.lock().evidence.is_empty());

        // Resume with a wall jump while monotonic time advanced by 1 ns.
        // Neither replay nor a brand-new permit is allowed to use an old
        // accepted source; a genuinely new unpaced present warms it again.
        let wake = off_at.advanced(one_ns, Duration::from_secs(9));
        assert!(controller.wait(CHAIN, || CONNECTION, || true, || wake).is_none());
        let restart = FramePacingPermit { request_id: off.request_id + 1,
            output_generation: off.output_generation + 1, target_fps: 24, ..off };
        let mut state = controller.lock();
        assert_eq!(state.install(current, wake.mono), StaleOrUnknownChain);
        assert_eq!(state.install(restart, wake.mono), StaleOrUnknownChain);
        let clock_epoch = state.clock_epoch;
        state.finish(PresentCall { source: CHAIN, connection: CONNECTION, clock_epoch,
            wait: None, before: wake.mono }, wake.mono, VK_SUCCESS, None);
        assert_eq!(state.install(restart, wake.mono), Armed);
        drop(state);
        forward(wake, wake, None, Duration::ZERO);
        assert!(controller.lock().evidence.is_empty());
        let resumed_due = wake.advanced(Duration::from_nanos(41_666_667),
            Duration::from_nanos(41_666_667));
        let just_before = wake.advanced(Duration::from_nanos(41_666_666),
            Duration::from_nanos(41_666_666));
        forward(just_before, resumed_due, Some(resumed_due.mono), one_ns);
        assert_eq!(controller.lock().evidence[0].permit, restart);
    }
}
