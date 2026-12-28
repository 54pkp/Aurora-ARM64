//! Ticketed, native Wayland present pacing. Neither the overlay FPS counter nor
//! the independent fragment shading rate can establish a pacing receipt.
use crate::vk_abi::{VK_SUBOPTIMAL_KHR, VK_SUCCESS};
use std::collections::{HashMap, VecDeque};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const ACTIVE_WINDOW: Duration = Duration::from_millis(1500);
const CONNECTION_POLL: Duration = Duration::from_millis(2);
const MAX_EVIDENCE: usize = 64;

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
        if self.matching_lease(permit) {
            return Armed; // Keep the same lease's clock and receipt sequence.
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

    fn finish(&mut self, call: PresentCall, after: Instant, result: i32, per_chain: Option<i32>) {
        if self.connection != call.connection {
            return;
        }
        let Some(source) = self.sources.get_mut(&call.source) else {
            return;
        };
        if source.ambiguous_calls != 0 {
            return;
        }
        let accepted = matches!(result, VK_SUCCESS | VK_SUBOPTIMAL_KHR)
            && per_chain.is_none_or(|r| matches!(r, VK_SUCCESS | VK_SUBOPTIMAL_KHR));
        if accepted {
            source.accepted = Some((call.connection, after));
            self.sequence = self.sequence.saturating_add(1);
        } else {
            source.accepted = None;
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
            self.evidence.clear();
            return;
        }
        let previous = lease.last_call.replace(call.before);
        let Some(interval) = previous.and_then(|t| call.before.checked_duration_since(t)) else {
            return;
        };
        if wait.waited.is_zero()
            || !wait.deadline.is_some_and(|d| call.before >= d)
            || !period(wait.permit.target_fps).is_some_and(|p| interval >= p)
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

fn period(fps: u32) -> Option<Duration> {
    (24..=120)
        .contains(&fps)
        .then(|| Duration::from_nanos(1_000_000_000u64.div_ceil(fps as u64)))
}

fn deadline(last_call: Option<Instant>, now: Instant, period: Duration) -> Option<Instant> {
    // Late frames proceed once immediately, then anchor to the actual driver
    // call. No debt or catch-up bursts after a stall.
    last_call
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
    ) -> Option<Waited> {
        let mut state = self.lock();
        state.sync_connection(generation());
        if !live() {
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
        let now = Instant::now();
        let due = deadline(lease.last_call, now, period(permit.target_fps)?);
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
                let at = Instant::now();
                let Some(remaining) = due.checked_duration_since(at).filter(|d| !d.is_zero())
                else {
                    break;
                };
                let (observed, _) = self
                    .changed
                    .wait_timeout(state, remaining.min(CONNECTION_POLL))
                    .unwrap_or_else(|e| e.into_inner());
                state = observed;
                waited = waited.saturating_add(at.elapsed());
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
    let admission = state.install(permit, Instant::now());
    PACER.changed.notify_all();
    admission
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
    let now = Instant::now();
    let mut capabilities: Vec<_> = state
        .sources
        .keys()
        .map(|&chain_generation| FramePacingCapability {
            chain_generation,
            supported: state.active_source(chain_generation, now),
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
    state.sources.retain(|_, source| !predicate(source));
    if state
        .lease
        .as_ref()
        .is_some_and(|l| !state.sources.contains_key(&l.permit.chain_generation))
    {
        state.cancel();
    }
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
    PACER.wait(source, connection, live)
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
    if current == 0
        || !state
            .sources
            .get(&source)
            .is_some_and(|s| s.ambiguous_calls == 0)
        || !live()
    {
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
    let wait = wait.filter(|w| {
        w.permit.chain_generation == source
            && state
                .lease
                .as_ref()
                .is_some_and(|l| l.busy && l.permit == w.permit)
    });
    drop(state);
    Some(PresentCall {
        source,
        connection: current,
        wait,
        before: Instant::now(),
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
    if live() {
        state.finish(call, after, result, per_chain);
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
        // A synthetic future previous call gives the test a long wait without
        // assuming that the test scheduler runs within a real 24-Hz frame.
        let now = Instant::now();
        let mut s = native_state(now);
        let permit = ticket(1, 24);
        assert_eq!(s.install(permit, now), FramePacingAdmission::Armed);
        s.lease.as_mut().unwrap().last_call = Some(now + Duration::from_secs(30));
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
}
