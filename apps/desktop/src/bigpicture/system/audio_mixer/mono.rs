//! Session-owned playback accessibility routing. An inactive controller never
//! starts a process, reads audio state or changes the user's audio settings.
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[cfg(any(target_os = "linux", test))]
mod route;

#[cfg(any(target_os = "linux", test))]
const NODE_PREFIX: &str = "aurora.accessibility.mono.";

/// Publication exclusion only, never an ownership or write receipt. The
/// creator uses this exact PID-generation group and its .out child. A game
/// or player with the same displayed name, role or process binary is not it.
#[cfg(any(target_os = "linux", test))]
pub(super) fn auxiliary_outlet(name: Option<&str>, group: Option<&str>) -> bool {
    let Some(group) = group else { return false };
    if name.and_then(|s| s.strip_suffix(".out")) != Some(group) { return false; }
    canonical_mono_group(group)
}

#[cfg(any(target_os = "linux", test))]
fn canonical_mono_group(group: &str) -> bool {
    let Some((pid, generation)) = group.strip_prefix(NODE_PREFIX)
        .and_then(|suffix| suffix.split_once('-')) else { return false };
    let decimal = |s: &str| !s.is_empty() && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit());
    decimal(pid) && decimal(generation) && pid.parse::<u32>().is_ok() && generation.parse::<u64>().is_ok()
}

/// The creator's reserved .in shape is only a negative physical-output
/// classification. It does not prove that this process owns the route.
#[cfg(any(target_os = "linux", test))]
pub(in crate::bigpicture) fn auxiliary_inlet(name: Option<&str>) -> bool {
    name.and_then(|name| name.strip_suffix(".in")).is_some_and(canonical_mono_group)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MonoFailure {
    Activation,
    Readback,
    Cleanup,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MonoSnapshot {
    pub(crate) enabled: bool,
    pub(crate) pending: bool,
    pub(crate) failure: Option<MonoFailure>,
    // Changes on request or loss of continuity, not on routine confirmations
    // of the same exact route. Two equal-looking On states are not the same
    // action receipt if there was an unverified interval between them.
    pub(crate) input_epoch: u64,
}

/// Previous observations may reject an input but never select a new default.
#[derive(Clone, Debug)]
pub(in crate::bigpicture) struct PhysicalOutput {
    pub(in crate::bigpicture) target: super::SettingsAudioTarget,
    pub(in crate::bigpicture) port: Option<String>,
    pub(in crate::bigpicture) epoch: u64,
    pub(in crate::bigpicture) lease: Arc<std::sync::atomic::AtomicBool>,
    pub(in crate::bigpicture) sampled_at: Instant,
}

impl PhysicalOutput {
    pub(in crate::bigpicture) fn same_route(&self, newer: &Self) -> bool {
        self.target == newer.target && self.port == newer.port && self.epoch == newer.epoch
            && Arc::ptr_eq(&self.lease, &newer.lease)
            // A fresh look after an unobserved interval cannot renew a held press.
            && newer.sampled_at.checked_duration_since(self.sampled_at)
                .is_some_and(|gap| gap < Duration::from_secs(6))
    }

    pub(in crate::bigpicture) fn current(&self, now: Instant) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.epoch != crate::bigpicture::system::Controls::settings_output_epoch() {
            return false;
        }
        self.lease.load(std::sync::atomic::Ordering::Acquire)
            && now.checked_duration_since(self.sampled_at).is_some_and(|age| age < Duration::from_secs(6))
            && self.target.kind == super::SettingsAudioKind::Output && self.target.serial != 0
            && self.target.index != u32::MAX && !self.target.name.is_empty()
            && self.target.server.cookie != 0 && self.target.server.socket_inode != 0
    }
}

const RECEIPT_AGE: Duration = Duration::from_millis(1800);

// The independent mono worker changes the playback graph without changing the
// QAM drawer or the master-volume owner. Admit per-app samples only after the
// exact graph transition settles. This fence provides no device authority.
#[derive(Default)]
struct MixerRouteFence {
    cutover: Option<Instant>,
    pending: std::collections::BTreeSet<usize>,
}
impl MixerRouteFence {
    fn begin(&mut self, owner: usize, now: Instant) {
        self.cutover = Some(now);
        self.pending.insert(owner);
    }
    fn settle(&mut self, owner: usize, now: Instant) {
        if self.pending.remove(&owner) {
            self.cutover = Some(now);
        }
    }
    fn stable(&self) -> bool { self.pending.is_empty() }
    fn current(&self, sample: Instant) -> bool {
        self.stable() && self.cutover.is_none_or(|at| sample >= at)
    }

    fn settled_cutover(&self, sample: Instant) -> Option<Instant> {
        self.cutover.filter(|_| self.current(sample))
    }
}

// Native production has one session-owned MonoController. Test State fixtures
// remain independent; the pure fence is tested without starting any worker.
#[cfg(all(target_os = "linux", not(test)))]
static MIXER_ROUTE: Mutex<MixerRouteFence> = Mutex::new(MixerRouteFence { cutover: None, pending: std::collections::BTreeSet::new() });

#[cfg(target_os = "linux")]
fn mixer_route_begin(shared: &Arc<Shared>) {
    #[cfg(not(test))]
    if let Ok(mut route) = MIXER_ROUTE.lock() { route.begin(Arc::as_ptr(shared) as usize, Instant::now()); }
    #[cfg(test)] let _ = shared;
}

#[cfg(target_os = "linux")]
fn mixer_route_settle(shared: &Arc<Shared>) {
    #[cfg(not(test))]
    if let Ok(mut route) = MIXER_ROUTE.lock() { route.settle(Arc::as_ptr(shared) as usize, Instant::now()); }
    #[cfg(test)] let _ = shared;
}

pub(in crate::bigpicture) fn mixer_read_current(sample: Instant) -> bool {
    #[cfg(all(target_os = "linux", not(test)))]
    { MIXER_ROUTE.lock().is_ok_and(|route| route.current(sample)) }
    #[cfg(not(all(target_os = "linux", not(test))))]
    { let _ = sample; true }
}

/// A worker sample can prove a settled transition even when the UI never
/// painted the intermediate gap. This is not an authorization or device ID.
pub(in crate::bigpicture) fn mixer_settled_cutover(sample: Instant) -> Option<Instant> {
    #[cfg(all(target_os = "linux", not(test)))]
    { MIXER_ROUTE.lock().ok()?.settled_cutover(sample) }
    #[cfg(not(all(target_os = "linux", not(test))))]
    { let _ = sample; None }
}

pub(in crate::bigpicture) fn mixer_stable() -> bool {
    #[cfg(all(target_os = "linux", not(test)))]
    { MIXER_ROUTE.lock().is_ok_and(|route| route.stable()) }
    #[cfg(not(all(target_os = "linux", not(test))))]
    { true }
}

#[derive(Debug, Default)]
struct State {
    // Consumed once by the worker of the accepted Off -> On revision.
    requested_output: Option<PhysicalOutput>,
    desired: bool,
    revision: u64,
    closed: bool,
    receipt: Option<(u64, Instant)>,
    pending: bool,
    failure: Option<MonoFailure>,
    input_epoch: u64,
}
impl State {
    fn snapshot(&self, now: Instant) -> MonoSnapshot {
        let enabled = self.receipt.is_some_and(|(owner, at)| {
            // A pending explicit Off may show the still-confirmed On state
            // until its own route is released, but never authorize an action.
            (owner == self.revision || (self.pending && !self.desired))
                && now.checked_duration_since(at).is_some_and(|age| age < RECEIPT_AGE)
        });
        // Until the worker has retired the expired lease, an unchecked switch
        // is not proof that a new enable is admissible.
        let pending = self.pending || (self.receipt.is_some() && !enabled);
        MonoSnapshot {
            enabled,
            pending,
            failure: if pending { None } else { self.failure },
            input_epoch: self.input_epoch,
        }
    }
    fn request(&mut self, value: bool) -> bool {
        if self.closed || (self.desired == value && (self.pending || self.failure.is_none())) {
            return false;
        }
        self.revision = self.revision.wrapping_add(1);
        self.input_epoch = self.input_epoch.wrapping_add(1);
        self.desired = value;
        self.pending = true;
        self.failure = None;
        true
    }

    fn request_if_current(&mut self, observed: MonoSnapshot, value: bool, now: Instant) -> bool {
        !observed.pending && value != observed.enabled && self.snapshot(now) == observed
            && self.request(value)
    }
    fn current(&self, revision: u64) -> bool {
        !self.closed && self.desired && self.revision == revision
    }
    #[cfg(any(target_os = "linux", test))]
    fn suspend_receipt(&mut self, revision: u64) -> bool {
        if !self.current(revision) {
            return false;
        }
        self.retire_receipt(revision);
        self.pending = true;
        true
    }

    #[cfg(any(target_os = "linux", test))]
    fn confirm(&mut self, revision: u64, at: Instant) -> bool {
        if !self.current(revision) {
            return false;
        }
        self.receipt = Some((revision, at));
        self.pending = false;
        self.failure = None;
        true
    }

    fn retire_receipt(&mut self, revision: u64) {
        if self.receipt.is_some_and(|(owner, _)| owner == revision) {
            self.receipt = None;
            self.input_epoch = self.input_epoch.wrapping_add(1);
        }
    }

    fn finish(&mut self, revision: u64, failure: Option<MonoFailure>) {
        self.retire_receipt(revision);
        if self.revision == revision {
            self.desired = false;
            self.pending = false;
            self.failure = failure;
        }
    }

    #[cfg(any(target_os = "linux", test))]
    fn finish_release(&mut self, revision: u64, failure: Option<MonoFailure>) {
        self.finish(revision, failure);
        // The explicit Off may arrive while its old worker still owns the
        // resource. It gets that cleanup outcome, not the retired activation
        // or readback failure. A newer enable gets neither.
        if self.pending && !self.desired && self.revision == revision.wrapping_add(1) {
            self.finish(self.revision, failure.filter(|reason| *reason == MonoFailure::Cleanup));
        }
    }
}

#[derive(Debug, Default)]
struct Shared {
    state: Mutex<State>,
    change: Condvar,
}

/// Only explicit request() starts a worker. A controller is not clonable, and
/// a worker never owns the UI controller; Drop retires its authority.
#[derive(Debug, Default)]
pub(crate) struct MonoController {
    shared: Arc<Shared>,
    #[cfg(target_os = "linux")]
    worker: Option<std::thread::JoinHandle<()>>,
}

impl MonoController {
    pub(crate) fn snapshot(&self) -> MonoSnapshot {
        self.shared.state.lock().map(|s| s.snapshot(Instant::now()))
            .unwrap_or(MonoSnapshot { failure: Some(MonoFailure::Readback), ..Default::default() })
    }

    pub(crate) fn request_if_current(&mut self, observed: MonoSnapshot, enabled: bool,
        output: Option<PhysicalOutput>)
    {
        if enabled && !output.as_ref().is_some_and(|out| out.current(Instant::now())) { return; }
        self.request_inner(enabled, Some(observed), output);
    }

    #[cfg(test)]
    fn request(&mut self, enabled: bool) {
        self.request_inner(enabled, None, None);
    }

    fn request_inner(&mut self, enabled: bool, observed: Option<MonoSnapshot>, output: Option<PhysicalOutput>) {
        let Ok(mut state) = self.shared.state.lock() else { return };
        let accepted = match observed {
            Some(observed) => state.request_if_current(observed, enabled, Instant::now()),
            None => state.request(enabled),
        };
        if !accepted { return; }
        state.requested_output = output;
        #[cfg(target_os = "linux")]
        {
            mixer_route_begin(&self.shared);
            // No thread even for an initial explicit Off. After a failure a
            // completed worker can be replaced only by an explicit request.
            if self.worker.as_ref().is_some_and(|w| w.is_finished()) {
                self.worker.take();
            }
            if self.worker.is_none() {
                if !enabled {
                    let revision = state.revision;
                    state.finish(revision, None);
                    mixer_route_settle(&self.shared);
                    return;
                }
                let shared = self.shared.clone();
                match std::thread::Builder::new().name("aurora-mono-route".into())
                    .spawn(move || worker(shared)) {
                    Ok(handle) => self.worker = Some(handle),
                    Err(_) => { let revision = state.revision; state.finish(revision, Some(MonoFailure::Activation)); mixer_route_settle(&self.shared); }
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let revision = state.revision;
            state.finish(revision, enabled.then_some(MonoFailure::Activation));
        }
        self.shared.change.notify_all();
    }
}

impl Drop for MonoController {
    fn drop(&mut self) {
        if let Ok(mut state) = self.shared.state.lock() {
            #[cfg(target_os = "linux")]
            if state.desired || state.pending || state.receipt.is_some() { mixer_route_begin(&self.shared); }
            state.closed = true;
            state.desired = false;
            state.revision = state.revision.wrapping_add(1);
            self.shared.change.notify_all();
        }
        // Never join / wait for PipeWire on a UI frame. The worker unwinds
        // its own lease; the Linux child also has a parent-death guard.
    }
}

#[cfg(target_os = "linux")]
fn worker(shared: Arc<Shared>) {
    loop {
        let (revision, output) = {
            let mut s = match shared.state.lock() { Ok(s) => s, Err(_) => return };
            while !s.closed && !s.desired {
                if s.pending {
                    let rev = s.revision;
                    s.finish(rev, None);
                    mixer_route_settle(&shared);
                }
                s = match shared.change.wait(s) { Ok(s) => s, Err(_) => return };
            }
            if s.closed { mixer_route_settle(&shared); return; }
            (s.revision, s.requested_output.take())
        };
        let current = || shared.state.lock().is_ok_and(|s| s.current(revision));
        let activation = output.as_ref().ok_or(false).and_then(|target| route::Lease::activate(target, &current));
        let (mut lease, mut failure) = match activation {
            Ok(lease) => (Some(lease), None),
            Err(true) => (None, Some(MonoFailure::Cleanup)),
            Err(false) => (None, current().then_some(MonoFailure::Activation)),
        };
        if let Some(active) = lease.as_mut() {
            use route::Readback;
            // Activation already obtained exact graph/default readback.
            let mut confirmed_at = Instant::now();
            loop {
                let deadline = confirmed_at + RECEIPT_AGE;
                {
                    let Ok(mut s) = shared.state.lock() else { break };
                    if !s.current(revision) { break; }
                    if Instant::now() >= deadline {
                        active.retire_restore();
                        // Fence per-app samples before withdrawing the old
                        // output receipt, not in the later teardown pass.
                        mixer_route_begin(&shared);
                        s.suspend_receipt(revision);
                        failure = Some(MonoFailure::Readback);
                        break;
                    }
                    if !s.confirm(revision, confirmed_at) { break; }
                    mixer_route_settle(&shared);
                    let Ok((s, _)) = shared.change.wait_timeout(s, Duration::from_millis(400)) else { break };
                    if !s.current(revision) { break; }
                }

                let fresh = || current() && Instant::now() < deadline;
                let mut readback = active.readback(&fresh);
                if readback == Readback::Unavailable && fresh() {
                    {
                        let Ok(mut s) = shared.state.lock() else { break };
                        if !s.current(revision) { break; }
                        mixer_route_begin(&shared);
                        if !s.suspend_receipt(revision) { break; }
                    }
                    // A torn/unavailable sample warrants at most one read-only
                    // resample inside the original receipt's lifetime. Never
                    // reactivate, select a target, or reassert the default.
                    readback = active.readback(&fresh);
                }

                let observed_at = Instant::now();
                if readback == Readback::Confirmed && observed_at < deadline {
                    confirmed_at = observed_at;
                    continue;
                }

                // An unavailable or expired route is not an authorization
                // to restore an old system default when the graph comes back.
                if readback == Readback::Unavailable || observed_at >= deadline {
                    active.retire_restore();
                }
                // A coherent external switch/replacement is a cutover
                // now, not just when the cleanup reaches its release probe.
                // The independent per-app mixer may otherwise admit a
                // sample across exactly this withdrawn route receipt.
                mixer_route_begin(&shared);
                failure = current().then_some(MonoFailure::Readback);
                if let Ok(mut s) = shared.state.lock() { s.suspend_receipt(revision); }
                break;
            }
            // Don't continue painting an enabled receipt while its owner's
            // teardown is underway, including an explicit Off generation.
            if let Ok(mut s) = shared.state.lock() { mixer_route_begin(&shared); s.retire_receipt(revision); }
            if !active.release() { failure = Some(MonoFailure::Cleanup); }
        }
        let Ok(mut s) = shared.state.lock() else { return };
        s.finish_release(revision, failure);
        if s.closed || !s.pending { mixer_route_settle(&shared); }
        if s.closed { return; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w53_mono_inlet_namespace_only_blocks_the_created_shape() {
        for name in ["aurora.accessibility.mono.7-1.in", "aurora.accessibility.mono.4294967295-18446744073709551615.in"] {
            assert!(auxiliary_inlet(Some(name)));
        }
        for name in ["Aurora Mono Audio", "alsa_output.headset.mono",
            "aurora.accessibility.mono.7-1.out", "aurora.accessibility.mono.07-1.in",
            "aurora.accessibility.mono.7-18446744073709551616.in", "other.7-1.in"] {
            assert!(!auxiliary_inlet(Some(name)), "{name}");
        }
    }

    #[test]
    fn w53_m33f_auxiliary_inlet_requires_reserved_exact_node_shape() {
        for valid in ["aurora.accessibility.mono.41-3.in", "aurora.accessibility.mono.4294967295-18446744073709551615.in"] {
            assert!(auxiliary_inlet(Some(valid)));
        }
        for invalid in ["Aurora Mono Audio", "alsa_output.handheld.mono",
            "aurora.accessibility.mono.41-3.out", "aurora.accessibility.mono.041-3.in",
            "aurora.accessibility.mono.41-0.in", "aurora.accessibility.mono.41-3.in.fake",
            "aurora.accessibility.mono.4294967296-3.in", "aurora.accessibility.mono.41-18446744073709551616.in"] {
            assert!(!auxiliary_inlet(Some(invalid)), "{invalid}");
        }
        assert!(!auxiliary_inlet(None));
    }

    #[test]
    fn w52_m24f_mono_route_sample_fence_requires_post_settlement_evidence() {
        let start = Instant::now();
        let mut fence = MixerRouteFence::default();
        assert!(fence.current(start));
        let on = start + Duration::from_millis(1);
        fence.begin(1, on);
        assert!(!fence.current(start));
        assert!(!fence.current(on));
        let settled = on + Duration::from_millis(1);
        fence.settle(1, settled);
        assert!(!fence.current(on));
        assert!(fence.current(settled));
        // Routine same-route confirmations must not retire admitted evidence.
        fence.settle(1, settled + Duration::from_millis(1));
        assert!(fence.current(settled));
        // Torn readback/recovery with numerically identical nodes is a new
        // trustworthy sample boundary, never old receipt/gesture recovery.
        let gap = settled + Duration::from_millis(2);
        fence.begin(1, gap);
        fence.begin(2, gap);
        assert!(!fence.current(settled));
        let off = gap + Duration::from_millis(1);
        fence.settle(1, off);
        assert!(!fence.current(off), "old cleanup cannot settle newer owner");
        fence.settle(2, off);
        assert!(!fence.current(gap));
        assert!(fence.current(off));
    }

    #[test]
    fn w53_m28y_cutover_stamp_requires_a_settled_sample() {
        let old = Instant::now();
        let start = old + Duration::from_millis(1);
        let settled = start + Duration::from_millis(1);
        let recovered = settled + Duration::from_millis(1);
        let mut fence = MixerRouteFence::default();
        assert_eq!(fence.settled_cutover(old), None);
        fence.begin(1, start);
        fence.begin(2, start);
        fence.settle(1, settled);
        assert_eq!(fence.settled_cutover(settled), None);
        fence.settle(2, recovered);
        assert_eq!(fence.settled_cutover(settled), None);
        assert_eq!(fence.settled_cutover(recovered), Some(recovered));
        fence.settle(1, recovered + Duration::from_secs(1));
        assert_eq!(fence.settled_cutover(recovered), Some(recovered));
    }

    #[test]
    fn w50_mono_controller_is_off_by_default_and_generation_scoped() {
        fn traits<T: Default + std::fmt::Debug + Send + Sync>() {}
        traits::<MonoController>();
        let c = MonoController::default();
        assert_eq!(c.snapshot(), MonoSnapshot::default());
        let mut s = State::default();
        let t = Instant::now();
        assert!(!s.request(false));
        assert!(s.request(true));
        let first = s.revision;
        assert!(!s.request(true));
        assert!(s.snapshot(t).pending && !s.snapshot(t).enabled);
        assert!(s.confirm(first, t));
        assert!(s.snapshot(t).enabled);
        assert!(!s.snapshot(t + RECEIPT_AGE + Duration::from_millis(1)).enabled);
        assert!(s.request(false));
        assert!(!s.current(first));
        assert!(s.snapshot(t).pending);
        assert!(s.request(true));
        let fresh = s.revision;
        s.finish(first, Some(MonoFailure::Activation));
        assert!(s.current(fresh) && s.pending && s.failure.is_none());
        s.finish(fresh, Some(MonoFailure::Activation));
        assert!(s.failure.is_some() && !s.desired && !s.snapshot(t).enabled);
        assert!(s.request(true)); // only an explicit retry
    }

    #[test]
    fn w52_m26s_endpoint_return_requires_new_enable_and_post_settlement_gain_witness() {
        let start = Instant::now();
        let mut state = State::default();
        let mut mixer = MixerRouteFence::default();
        assert!(state.request(true));
        let headset = state.revision;
        assert!(state.confirm(headset, start));
        let previous = state.snapshot(start);

        // Headset disconnect revokes the old route and UI receipt.
        let unplugged = start + Duration::from_millis(1);
        mixer.begin(1, unplugged);
        assert!(state.suspend_receipt(headset));
        assert!(!state.snapshot(unplugged).enabled && state.snapshot(unplugged).pending);
        state.finish_release(headset, Some(MonoFailure::Readback));
        let failed = state.snapshot(unplugged);
        assert!(!failed.enabled && !failed.pending && failed.failure == Some(MonoFailure::Readback));
        assert!(!state.confirm(headset, unplugged));
        assert!(!state.request_if_current(previous, false, unplugged));
        let speaker_ready = unplugged + Duration::from_millis(1);
        mixer.settle(1, speaker_ready);
        assert!(!mixer.current(start));

        // Selection can be retried on the speaker, then a separate cutover
        // back to the old headset still cannot resurrect the first request.
        assert!(state.request_if_current(state.snapshot(speaker_ready), true, speaker_ready));
        let speaker = state.revision;
        assert_ne!(speaker, headset);
        assert!(state.confirm(speaker, speaker_ready));
        let speaker_display = state.snapshot(speaker_ready);
        let returning = speaker_ready + Duration::from_millis(1);
        mixer.begin(2, returning);
        state.finish_release(speaker, Some(MonoFailure::Readback));
        let returned = returning + Duration::from_millis(1);
        mixer.settle(2, returned);
        assert!(!mixer.current(speaker_ready));
        assert!(mixer.current(returned));
        assert!(!state.confirm(headset, returned));
        assert!(!state.confirm(speaker, returned));
        assert!(!state.request_if_current(speaker_display, false, returned));
        assert!(state.request_if_current(state.snapshot(returned), true, returned));
        let fresh = state.revision;
        assert!(state.confirm(fresh, returned));
        state.finish_release(speaker, Some(MonoFailure::Cleanup));
        assert!(state.snapshot(returned).enabled);
    }

    #[test]
    fn w52_mono_readback_recovery_is_pending_without_old_receipt_or_new_request() {
        let mut s = State::default();
        let t = Instant::now();
        assert!(s.request(true));
        let original = s.revision;
        assert!(s.confirm(original, t));

        assert!(s.suspend_receipt(original));
        assert_eq!(s.snapshot(t), MonoSnapshot { enabled: false, pending: true, failure: None, input_epoch: 2 });
        assert!(s.current(original));
        assert!(!s.request(true));

        assert!(s.request(false));
        assert!(!s.suspend_receipt(original));
        assert!(!s.current(original));
        assert_eq!(s.snapshot(t), MonoSnapshot { enabled: false, pending: true, failure: None, input_epoch: 3 });
    }

    #[test]
    fn w52_mono_action_proof_retires_on_readback_gap_or_deadline() {
        let mut s = State::default();
        let t = Instant::now();
        assert!(s.request(true));
        let revision = s.revision;
        assert!(s.confirm(revision, t));
        let displayed = s.snapshot(t);
        assert!(displayed.enabled && !displayed.pending);
        assert!(s.confirm(revision, t + Duration::from_millis(300)));
        assert_eq!(s.snapshot(t + Duration::from_millis(300)), displayed);

        let expired_at = t + Duration::from_millis(300) + RECEIPT_AGE;
        let expired = s.snapshot(expired_at);
        assert!(!expired.enabled && expired.pending && expired.failure.is_none());
        assert!(!s.request_if_current(displayed, false, expired_at));
        assert!(!s.request_if_current(expired, true, expired_at));

        assert!(s.suspend_receipt(revision));
        let recovered_at = expired_at + Duration::from_millis(10);
        assert!(s.confirm(revision, recovered_at));
        let recovered = s.snapshot(recovered_at);
        assert!(recovered.enabled);
        assert_ne!(displayed.input_epoch, recovered.input_epoch);
        assert!(!s.request_if_current(displayed, false, recovered_at));
        assert!(s.request_if_current(recovered, false, recovered_at));
    }

    #[test]
    fn w52_mono_old_cleanup_cannot_clear_new_receipt_or_report_old_readback_failure() {
        let t = Instant::now();
        let mut s = State::default();
        assert!(s.request(true));
        let old = s.revision;
        assert!(s.confirm(old, t));

        assert!(s.request(false));
        s.finish_release(old, Some(MonoFailure::Readback));
        assert!(!s.snapshot(t).pending && s.snapshot(t).failure.is_none());

        assert!(s.request(true));
        let next = s.revision;
        assert!(s.confirm(next, t));
        let shown = s.snapshot(t);
        s.finish_release(old, Some(MonoFailure::Cleanup));
        assert_eq!(s.snapshot(t), shown);

        assert!(s.request(false));
        let pending_off = s.snapshot(t);
        s.finish_release(old, Some(MonoFailure::Cleanup));
        assert_eq!(s.snapshot(t), pending_off);
        s.finish_release(next, Some(MonoFailure::Cleanup));
        assert_eq!(s.snapshot(t).failure, Some(MonoFailure::Cleanup));
        assert!(!s.snapshot(t).enabled && !s.snapshot(t).pending);
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn w50_mono_unsupported_host_reports_failure_without_side_effects() {
        let mut c = MonoController::default();
        c.request(true);
        assert_eq!(c.snapshot(), MonoSnapshot {
            enabled: false, pending: false, failure: Some(MonoFailure::Activation), input_epoch: 1,
        });
        c.request(false);
        assert_eq!(c.snapshot(), MonoSnapshot { input_epoch: 2, ..MonoSnapshot::default() });
    }
}
