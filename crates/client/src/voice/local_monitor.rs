//! Process-local self-test admission, independent of VoiceOp, packets,
//! codec or saved preferences. The authenticated voice actor supplies only
//! its current idle inventory/selection; the visible UI supplies a fresh click.

use super::DeviceLists;
use crate::{State, state::Phase as LoginPhase};
use model::voice::{VoiceSessionScope, VoiceSettings};
use std::sync::Mutex;
use ::voice::local_monitor::Monitor;
pub use ::voice::local_monitor::{Phase, Readback};

#[derive(Clone, PartialEq, Eq)]
struct Witness {
    session: VoiceSessionScope,
    inventory: u64,
    input: String,
    output: Option<String>,
}

fn witness(session: VoiceSessionScope, settings: &VoiceSettings, lists: &DeviceLists) -> Option<Witness> {
    let read = &settings.readback;
    if session.account == 0 || session.epoch == 0 || read.session != Some(session)
        || read.input_device.pending.is_some() || read.output_device.pending.is_some() {
        return None;
    }
    let inventory = read.inventory_revision.filter(|n| *n != 0)?;
    // Never follow a default/unverified alias. An explicit selected concrete
    // endpoint with unique identity is required; current actual pipe serial
    // and instance are separately resolved/pinned by the local backend.
    let input = settings.input.clone().filter(|id| !id.is_empty() && id.len() <= 1024
        && super::endpoint_is_listed(&lists.0, &Some(id.clone())))?;
    let output = settings.output.clone().filter(|id| !id.is_empty() && id.len() <= 1024
        && super::endpoint_is_listed(&lists.1, &Some(id.clone())));
    Some(Witness { session, inventory, input, output })
}

/// Does not grant a device; a matching current actor witness and new visible
/// activation are still required. No device preference is changed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AccessView { Friends(Option<u64>), Group(u64) }

#[derive(Clone, PartialEq, Eq)]
pub struct Scope {
    witness: Witness,
    login: u64,
    visit: u64,
    view: AccessView,
    admission: u64,
}

impl Scope {
    pub fn has_output(&self) -> bool { self.witness.output.is_some() }

    /// Redacted, revocation-only UI identity. A returned idle witness must not
    /// reuse the hit ID of a gesture presented before a call or view boundary.
    pub fn presentation_revision(&self) -> u64 { self.admission }
}

/// A cue may expire before its invitation does. Unknown/split state also
/// stays blocked; incoming compatibility data is not a permission to start.
pub(super) fn voice_idle(state: &model::voice::VoiceState, call: Option<model::voice::VoiceCallScope>) -> bool {
    state.call.is_none() && call.is_none() && state.incoming.is_empty() && state.incoming_tickets.is_empty()
}

pub fn visible_scope(state: &State, visit: u64, view: AccessView) -> Option<Scope> {
    if state.phase != LoginPhase::LoggedIn || state.account == "demo"
        || !state.online() || state.steam_id == 0 || state.launch_epoch == 0 || visit == 0
        || !voice_idle(&state.voice, state.voice_call_scope) {
        return None;
    }
    let session = state.voice_session_scope.filter(|s| s.account == state.steam_id)?;
    let witness = witness(session, &state.voice_settings, state.voice_devices.as_ref()?)?;
    let registry = REGISTRY.lock().ok()?;
    if !registry.witness_current(&witness) { return None; }
    Some(Scope { witness, login: state.launch_epoch, visit, view, admission: registry.admission })
}

// Keep the real monitor as the sole production worker. This small boundary
// also lets registry lifecycle regressions supply exact release/readback
// edges without ever opening an audio route.
trait LocalWorker {
    fn stop(&self);
    fn released(&self) -> bool;
    fn readback(&self) -> Readback;
}

impl LocalWorker for Monitor {
    fn stop(&self) { Monitor::stop(self); }
    fn released(&self) -> bool { Monitor::released(self) }
    fn readback(&self) -> Readback { Monitor::readback(self) }
}

struct Active<M> {
    scope: Scope,
    monitor: M,
    signal: SignalWindow,
}

// The backend ages the last real PCM measurement on its own two clocks.
// A measured zero is silence, not loss. After a previously live source stops
// providing timely frames, do not re-light or resume sidetone on that click.
#[derive(Default)]
struct SignalWindow {
    sampled: bool,
    interrupted: bool,
}

fn stopped(released: bool) -> Readback {
    Readback { phase: Phase::Stopped, level: None, monitoring: false, released }
}

impl SignalWindow {
    // The second result requests a one-way stop (never a device open).
    fn project(&mut self, read: Readback) -> (Readback, bool) {
        if self.interrupted { return (stopped(read.released), false); }
        match read.phase {
            Phase::Running if read.level.is_some() && !read.released => {
                self.sampled = true;
                (read, false)
            }
            Phase::Running if self.sampled && !read.released => {
                self.interrupted = true;
                (stopped(false), true)
            }
            Phase::Running if !read.released => (
                Readback { phase: Phase::Starting, level: None, monitoring: false, ..read }, false),
            Phase::Running | Phase::Starting if read.released => (stopped(true), false),
            _ => (Readback { level: None, monitoring: false, ..read }, false),
        }
    }
}

struct Registry<M = Monitor> {
    session: Option<VoiceSessionScope>,
    latest_epoch: u64,
    actor: Option<Witness>,
    active: Option<Active<M>>,
    failed: Option<Scope>,
    last_gesture: Option<u64>,
    admission: u64,
    presented: Option<Scope>,
}

impl<M: LocalWorker> Registry<M> {
    const fn new() -> Self {
        Self { session: None, latest_epoch: 0, actor: None, active: None, failed: None,
            last_gesture: None, admission: 1, presented: None }
    }

    fn retire(&mut self) {
        if let Some(active) = &self.active { active.monitor.stop(); }
        self.failed = None;
    }

    fn invalidate(&mut self) {
        self.retire();
        self.presented = None;
        // Overflow is a permanent fail-closed state, not a reused permission.
        if self.admission != 0 {
            self.admission = self.admission.checked_add(1).unwrap_or(0);
        }
    }

    fn bind(&mut self, session: VoiceSessionScope) {
        if session.epoch > self.latest_epoch && session.account != 0 {
            self.invalidate();
            self.latest_epoch = session.epoch;
            self.session = Some(session);
            self.actor = None;
            self.last_gesture = None;
        }
    }

    fn publish(&mut self, session: VoiceSessionScope, witness: Option<Witness>) {
        if self.session != Some(session) { return; }
        if self.actor != witness {
            self.invalidate();
            self.actor = witness;
        }
    }

    fn disconnect(&mut self, session: VoiceSessionScope) {
        if self.session == Some(session) {
            self.invalidate();
            self.session = None;
            self.actor = None;
            self.last_gesture = None;
        }
    }

    fn retain(&mut self, scope: Option<&Scope>) {
        let Some(scope) = scope else { self.invalidate(); return; };
        // A delayed observer cannot renew or retire another generation.
        if scope.admission != self.admission { return; }
        if self.presented.as_ref().is_some_and(|old| old != scope)
            || self.active.as_ref().is_some_and(|a| a.scope.admission == self.admission
                && (&a.scope != scope || self.actor.as_ref() != Some(&a.scope.witness))) {
            self.invalidate();
            return;
        }
        self.presented = Some(scope.clone());
        if self.failed.as_ref().is_some_and(|failed| failed != scope) {
            self.failed = None;
        }
    }

    fn witness_current(&self, witness: &Witness) -> bool {
        self.admission != 0 && self.session == Some(witness.session)
            && self.actor.as_ref() == Some(witness)
    }

    fn allows(&self, scope: &Scope, playback: bool) -> bool {
        scope.admission == self.admission && self.witness_current(&scope.witness)
            && self.presented.as_ref() == Some(scope)
            && (!playback || scope.has_output())
            && self.release_confirmed()
    }

    fn release_confirmed(&self) -> bool {
        self.active.as_ref().is_none_or(|a| a.monitor.released())
    }

    fn handoff_ready(&mut self, session: VoiceSessionScope) -> bool {
        if self.session != Some(session) { return false; }
        self.publish(session, None);
        self.release_confirmed()
    }

    fn claim(&mut self, scope: &Scope, gesture: u64, playback: bool) -> bool {
        if gesture == 0 || self.last_gesture.is_some_and(|old| gesture <= old)
            || !self.allows(scope, playback) { return false; }
        // A successful claim proves that the old worker has fully released.
        // Its terminal result must not mask failure of this new attempt on
        // the same visit. Never drop a still-retiring worker/release fence.
        self.active = None;
        self.failed = None;
        self.last_gesture = Some(gesture);
        true
    }

    fn start_with(&mut self, scope: &Scope, gesture: u64, playback: bool,
        open: impl FnOnce(String, Option<String>) -> Result<M, ()>) -> bool {
        if !self.claim(scope, gesture, playback) { return false; }
        let input = scope.witness.input.clone();
        let output = if playback { scope.witness.output.clone() } else { None };
        match open(input, output) {
            Ok(monitor) => {
                self.active = Some(Active { scope: scope.clone(), monitor, signal: SignalWindow::default() });
                true
            }
            Err(()) => {
                self.failed = Some(scope.clone());
                false
            }
        }
    }

    fn stop_scope(&mut self, scope: &Scope) {
        if self.active.as_ref().is_some_and(|a| &a.scope == scope) {
            self.retire();
        }
    }
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry::new());

pub(super) fn bind(session: VoiceSessionScope) {
    if let Ok(mut r) = REGISTRY.lock() { r.bind(session); }
}
pub(super) fn disconnect(session: VoiceSessionScope) {
    if let Ok(mut r) = REGISTRY.lock() { r.disconnect(session); }
}
pub(super) fn disconnect_epoch(epoch: u64) {
    if let Ok(mut r) = REGISTRY.lock()
        && let Some(session) = r.session.filter(|s| s.epoch == epoch) {
        r.disconnect(session);
    }
}
pub(super) fn block(session: VoiceSessionScope) {
    if let Ok(mut r) = REGISTRY.lock() { r.publish(session, None); }
}

/// Media-owner handoff: does not grant consent, consume a gesture, perform
/// device I/O, or wait. Only the exact current actor may observe release;
/// an older session's still-retiring monitor remains a process-wide fence.
pub(super) fn handoff_ready(session: VoiceSessionScope) -> bool {
    REGISTRY.lock().is_ok_and(|mut r| r.handoff_ready(session))
}
pub(super) fn publish_actor(session: VoiceSessionScope, settings: &VoiceSettings,
    inventory: Option<&DeviceLists>, idle: bool, query: u64) {
    let observed = idle.then(|| {
        let witness = witness(session, settings, inventory?)?;
        (witness.inventory == query).then_some(witness)
    }).flatten();
    if let Ok(mut r) = REGISTRY.lock() { r.publish(session, observed); }
}

/// Retain exact root view identity without refreshing the backend lease or
/// starting playback. A new gesture is required after any boundary.
pub fn retain_scope(scope: Option<&Scope>) {
    if let Ok(mut r) = REGISTRY.lock() { r.retain(scope); }
}
pub fn revoke_all() {
    if let Ok(mut r) = REGISTRY.lock() { r.invalidate(); }
}

pub fn supported() -> bool { Monitor::supported() }

pub fn can_start(scope: &Scope, playback: bool) -> bool {
    supported() && REGISTRY.lock().is_ok_and(|r| r.allows(scope, playback))
}

pub fn start(scope: &Scope, gesture: u64, playback: bool) -> bool {
    if !supported() { return false; }
    REGISTRY.lock().is_ok_and(|mut r| r.start_with(scope, gesture, playback, Monitor::start))
}

pub fn stop(scope: &Scope) {
    if let Ok(mut r) = REGISTRY.lock() { r.stop_scope(scope); }
}

/// Called only from actual, uncovered voice-page rendering; the root's
/// revoke-only hook handles other pages and no-draw boundaries separately.
pub fn observe(scope: &Scope) -> Option<Readback> {
    let mut r = REGISTRY.lock().ok()?;
    let read = read_locked(&mut r, scope);
    if let Some(active) = r.active.as_ref().filter(|a| &a.scope == scope && !a.signal.interrupted
        && scope.admission == r.admission && r.presented.as_ref() == Some(scope)
        && r.actor.as_ref() == Some(&scope.witness)) {
        // keep_visible can itself discover an expired page lease. Do not
        // return the just-retired measurement on this draw.
        if !active.monitor.keep_visible() { return read_locked(&mut r, scope); }
    }
    read
}

/// Readback alone never renews the narrow access lease.
pub fn readback(scope: &Scope) -> Option<Readback> {
    let mut r = REGISTRY.lock().ok()?;
    read_locked(&mut r, scope)
}

fn read_locked<M: LocalWorker>(r: &mut Registry<M>, scope: &Scope) -> Option<Readback> {
    if scope.admission != r.admission || !r.witness_current(&scope.witness)
        || r.presented.as_ref() != Some(scope) { return None; }
    if let Some(active) = r.active.as_mut().filter(|a| &a.scope == scope) {
        let (read, stop) = active.signal.project(active.monitor.readback());
        if stop { active.monitor.stop(); }
        return Some(read);
    }
    // Only the process-wide release fence can be shown from a retired test;
    // never its old level, source, playback flag or running status.
    if !r.release_confirmed() {
        return Some(stopped(false));
    }
    r.failed.as_ref().filter(|failed| *failed == scope).map(|_| Readback {
        phase: Phase::Unavailable, level: None, monitoring: false, released: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn witness_fixture(session: VoiceSessionScope) -> Witness {
        Witness { session, inventory: 3, input: "synthetic-mic".into(), output: Some("synthetic-out".into()) }
    }
    #[test]
    fn m27a_local_monitor_readout_requires_fresh_samples_for_each_explicit_attempt() {
        let running = |level, monitoring| Readback {
            phase: Phase::Running, level, monitoring, released: false,
        };
        for playback in [false, true] {
            let mut signal = SignalWindow::default();
            let warming = signal.project(running(None, playback));
            assert_eq!((warming.0.phase, warming.0.monitoring, warming.1), (Phase::Starting, false, false));
            assert_eq!(signal.project(running(Some(93), playback)), (running(Some(93), playback), false));
            assert_eq!(signal.project(running(Some(0), playback)), (running(Some(0), playback), false));
            // The backend reports None when its last measured frame reaches
            // its freshness deadline; a measured quiet frame above is not a gap.
            assert_eq!(signal.project(running(None, playback)), (stopped(false), true));
            assert_eq!(signal.project(running(Some(98), playback)), (stopped(false), false));
            assert_eq!(signal.project(stopped(true)), (stopped(true), false));
            // Only a newly allocated, explicitly claimed attempt has this state.
            let mut next = SignalWindow::default();
            assert_eq!(next.project(running(None, playback)).0.level, None);
            assert_eq!(next.project(running(Some(7), playback)), (running(Some(7), playback), false));
        }
    }

    #[test]
    fn m27a_changed_actor_and_channel_cannot_observe_or_claim_an_old_test() {
        let session = VoiceSessionScope { account: 7, epoch: 12 };
        let mut r = Registry::<Monitor>::new();
        let w = witness_fixture(session);
        r.bind(session);
        assert!(!r.witness_current(&w));
        r.publish(session, Some(w.clone()));
        let first = Scope { witness: w.clone(), login: 3, visit: 1,
            view: AccessView::Group(7), admission: r.admission };
        r.retain(Some(&first));
        assert!(r.claim(&first, 1, true));
        let changed = Scope { view: AccessView::Group(8), ..first.clone() };
        r.retain(Some(&changed));
        assert!(read_locked(&mut r, &first).is_none());
        assert!(!r.claim(&changed, 2, false));
        r.publish(session, None); // actual call or endpoint removal
        assert!(!r.witness_current(&w));
        r.publish(session, Some(w));
        let last = Scope { admission: r.admission, ..changed };
        r.retain(Some(&last));
        assert!(read_locked(&mut r, &last).is_none());
        assert!(!r.claim(&first, 2, true));
        assert!(r.claim(&last, 2, false));
    }

    #[test]
    fn w52_local_mic_actor_claim_is_single_gesture_and_exact_inventory() {
        // Exercise actual registry admission without constructing a Monitor
        // or opening even a fake worker; backend tests cover PCM separately.
        let mut r = Registry::<Monitor>::new();
        let session = VoiceSessionScope { account: 7, epoch: 9 };
        let w = witness_fixture(session);
        r.bind(session);
        let before = Scope { witness: w.clone(), login: 2, visit: 1,
            view: AccessView::Friends(None), admission: r.admission };
        assert!(!r.claim(&before, 10, false));
        r.publish(session, Some(w.clone()));
        assert!(!r.claim(&before, 10, false));
        let scope = Scope { admission: r.admission, ..before };
        r.retain(Some(&scope));
        assert!(r.claim(&scope, 10, false));
        assert!(!r.claim(&scope, 10, true));
        let other_view = Scope { view: AccessView::Group(8), ..scope.clone() };
        assert!(scope != other_view, "same numeric visit is not the same route");
        assert!(!r.claim(&other_view, 10, false));
        let mut changed = w.clone();
        changed.input = "other-mic".into();
        r.publish(session, Some(changed.clone()));
        assert!(!r.claim(&scope, 11, false));
        let newer = Scope { witness: changed, admission: r.admission, ..scope.clone() };
        r.retain(Some(&newer));
        assert!(r.claim(&newer, 11, true));
        r.publish(session, None); // actual occupied/inventory retirement
        assert!(!r.claim(&newer, 12, true));
        let next = VoiceSessionScope { account: 7, epoch: 10 };
        r.bind(next);
        r.publish(session, Some(w)); // retired actor cannot authorize
        r.bind(session);
        assert!(!r.claim(&scope, 13, false));
        assert!(r.actor.is_none());
    }

    #[test]
    fn w52_local_mic_handoff_revokes_actor_and_needs_fresh_gesture_after_occupancy() {
        let session=VoiceSessionScope {account:7,epoch:9};
        let mut r = Registry::<Monitor>::new();
        r.bind(session);
        let w=witness_fixture(session);
        r.publish(session,Some(w.clone()));
        let scope=Scope {witness:w.clone(),login:2,visit:1,view:AccessView::Friends(None),admission:r.admission};
        r.retain(Some(&scope));
        assert!(r.claim(&scope,10,true));
        assert!(!r.handoff_ready(VoiceSessionScope {account:7,epoch:8}));
        assert!(r.handoff_ready(session)); // no active worker in this pure registry fixture
        assert!(!r.claim(&scope,11,false));
        r.publish(session,Some(w));
        assert!(!r.claim(&scope,10,true));
        assert!(!r.claim(&scope,11,false), "old rendered scope cannot reuse post-decline witness");
        let refreshed=Scope {admission:r.admission,..scope.clone()};
        assert_ne!(scope.presentation_revision(), refreshed.presentation_revision());
        r.retain(Some(&refreshed));
        assert!(!r.claim(&refreshed,10,true));
        assert!(r.claim(&refreshed,11,false));
        r.retain(None); // cover/view revocation even while idle
        assert!(!r.claim(&refreshed,12,false));
        let returned=Scope {admission:r.admission,view:AccessView::Group(8),..refreshed};
        r.retain(Some(&scope)); // reordered stale UI observation cannot retire the new visit
        r.retain(Some(&returned));
        assert!(r.claim(&returned,12,false));
        assert!(read_locked(&mut r,&scope).is_none());
        let different=Scope {view:AccessView::Friends(Some(9)),..returned.clone()};
        r.retain(Some(&different)); // route retirement even with no worker to stop
        assert!(!r.claim(&returned,13,false));
        assert!(!r.claim(&different,13,false));
        let current=Scope {admission:r.admission,..different};
        r.retain(Some(&current));
        assert!(r.claim(&current,13,false));
        r.publish(session,None);
        assert!(!r.claim(&current,14,false));
    }

    #[test]
    fn w52_local_mic_only_unique_selected_concrete_device_and_current_receipt() {
        use model::voice::AudioDevice;
        let session = VoiceSessionScope { account: 7, epoch: 9 };
        let mut s = VoiceSettings::default();
        s.readback.session = Some(session);
        s.readback.inventory_revision = Some(3);
        let mic = AudioDevice { id: "fixture-mic".into(), name: "same".into() };
        let out = AudioDevice { id: "fixture-out".into(), name: "same".into() };
        let devices = (vec![mic.clone()], vec![out]);
        assert!(witness(session, &s, &devices).is_none());
        s.input = Some(mic.id.clone());
        assert!(witness(session, &s, &devices).unwrap().output.is_none());
        s.output = Some("fixture-out".into());
        assert!(witness(session, &s, &devices).unwrap().output.is_some());
        let duplicate = (vec![mic.clone(), mic], devices.1.clone());
        assert!(witness(session, &s, &duplicate).is_none());
        s.readback.inventory_revision = None;
        assert!(witness(session, &s, &devices).is_none());
    }

    #[derive(Clone)]
    struct FixtureWorker {
        read: std::rc::Rc<std::cell::Cell<Readback>>,
    }

    impl FixtureWorker {
        fn new() -> Self {
            Self { read: std::rc::Rc::new(std::cell::Cell::new(Readback {
                phase: Phase::Starting, level: None, monitoring: false, released: false,
            })) }
        }

        fn sample(&self, level: u8, monitoring: bool) {
            let old = self.read.get();
            if !old.released && matches!(old.phase, Phase::Starting | Phase::Running) {
                self.read.set(Readback { phase: Phase::Running, level: Some(level), monitoring, released: false });
            }
        }

        fn worker_released(&self) {
            let read = self.read.get();
            assert!(matches!(read.phase, Phase::Stopped | Phase::Unavailable));
            self.read.set(Readback { released: true, ..read });
        }
    }

    impl LocalWorker for FixtureWorker {
        fn stop(&self) {
            if matches!(self.read.get().phase, Phase::Starting | Phase::Running) {
                self.read.set(stopped(false));
            }
        }
        fn released(&self) -> bool { self.read.get().released }
        fn readback(&self) -> Readback { self.read.get() }
    }

    fn presented_worker_fixture() -> (Registry<FixtureWorker>, Scope) {
        let mut r = Registry::new();
        let session = VoiceSessionScope { account: 7, epoch: 9 };
        let w = witness_fixture(session);
        r.bind(session);
        r.publish(session, Some(w.clone()));
        let scope = Scope { witness: w, login: 2, visit: 1,
            view: AccessView::Friends(None), admission: r.admission };
        r.retain(Some(&scope));
        (r, scope)
    }

    #[test]
    fn m42i_local_mic_stop_keeps_release_fence_and_reopens_only_on_fresh_gesture() {
        for playback in [false, true] {
            let (mut r, scope) = presented_worker_fixture();
            let old = FixtureWorker::new();
            assert!(r.start_with(&scope, 10, playback, |input, output| {
                assert_eq!(input, "synthetic-mic");
                assert_eq!(output.as_deref(), playback.then_some("synthetic-out"));
                Ok(old.clone())
            }));
            old.sample(0, playback);
            let read = read_locked(&mut r, &scope).unwrap();
            assert_eq!((read.level, read.monitoring), (Some(0), playback));
            let unrelated = Scope { visit: 2, ..scope.clone() };
            r.stop_scope(&unrelated);
            assert_eq!(read_locked(&mut r, &scope), Some(read));
            assert!(!r.start_with(&scope, 10, !playback, |_, _| panic!("gesture replay")));

            r.stop_scope(&scope);
            old.sample(98, playback); // delayed synthetic callback on the stopped worker
            assert_eq!(read_locked(&mut r, &scope), Some(stopped(false)));
            assert!(!r.start_with(&scope, 11, playback, |_, _| panic!("old worker still owns release")));
            old.worker_released();
            assert_eq!(read_locked(&mut r, &scope), Some(stopped(true)));
            assert!(!r.start_with(&scope, 10, playback, |_, _| panic!("old gesture after release")));

            let fresh = FixtureWorker::new();
            assert!(r.start_with(&scope, 11, playback, |_, _| Ok(fresh.clone())));
            assert!(!r.start_with(&scope, 12, !playback, |_, _| panic!("second worker while starting")));
            old.sample(100, playback);
            assert_eq!(read_locked(&mut r, &scope).unwrap().level, None);
            fresh.sample(7, playback);
            let read = read_locked(&mut r, &scope).unwrap();
            assert_eq!((read.level, read.monitoring), (Some(7), playback));
        }
    }

    #[test]
    fn m42i_local_mic_call_or_unplug_fences_replacement_endpoint_until_old_worker_releases() {
        for call in [false, true] {
            let (mut r, old_scope) = presented_worker_fixture();
            let session = old_scope.witness.session;
            let old = FixtureWorker::new();
            assert!(r.start_with(&old_scope, 20, true, |_, _| Ok(old.clone())));
            old.sample(81, true);
            assert!(!r.handoff_ready(VoiceSessionScope { epoch: 8, ..session }));
            assert_eq!(read_locked(&mut r, &old_scope).unwrap().level, Some(81));

            if call {
                assert!(!r.handoff_ready(session));
                assert!(!r.handoff_ready(session)); // repeated call probe must keep waiting
            } else {
                r.publish(session, None); // selected input was unplugged
            }
            old.sample(90, true);
            assert_eq!(read_locked(&mut r, &old_scope), None);
            assert!(!r.start_with(&old_scope, 21, true, |_, _| panic!("retired consent")));

            // After declined call or refreshed inventory, a new selection can
            // be painted before the old release completes. It sees only the fence.
            let mut w = old_scope.witness.clone();
            w.inventory += 1;
            w.input = "replacement-mic".into();
            w.output = None;
            r.publish(session, Some(w.clone()));
            let next = Scope { witness: w, admission: r.admission, ..old_scope.clone() };
            r.retain(Some(&next));
            r.retain(Some(&old_scope)); // a late old observer cannot revoke the fresh selection
            assert_eq!(read_locked(&mut r, &next), Some(stopped(false)));
            assert!(!r.start_with(&next, 21, false, |_, _| panic!("overlapping replacement")));

            old.worker_released();
            assert_eq!(read_locked(&mut r, &next), None);
            assert!(!r.start_with(&next, 20, false, |_, _| panic!("gesture from old endpoint")));
            assert!(!r.start_with(&next, 21, true, |_, _| panic!("no verified output")));
            let fresh = FixtureWorker::new();
            assert!(r.start_with(&next, 21, false, |input, output| {
                assert_eq!(input, "replacement-mic");
                assert!(output.is_none());
                Ok(fresh.clone())
            }));
            r.stop_scope(&old_scope);
            old.sample(99, true);
            assert_eq!(read_locked(&mut r, &next).unwrap().level, None);
            fresh.sample(24, false);
            assert_eq!(read_locked(&mut r, &next).unwrap().level, Some(24));
            assert_eq!(read_locked(&mut r, &old_scope), None);
        }
    }

    #[test]
    fn m42i_local_mic_terminated_worker_does_not_mask_failed_open_or_block_explicit_retry() {
        let (mut r, scope) = presented_worker_fixture();
        let old = FixtureWorker::new();
        assert!(r.start_with(&scope, 30, true, |_, _| Ok(old.clone())));
        old.sample(31, true);
        old.read.set(Readback { phase: Phase::Unavailable, ..stopped(false) });
        let unavailable = Readback { phase: Phase::Unavailable, ..stopped(true) };
        assert_eq!(read_locked(&mut r, &scope), Some(Readback { released: false, ..unavailable }));
        assert!(!r.start_with(&scope, 31, true, |_, _| panic!("error is not release")));
        old.worker_released();
        assert!(!r.start_with(&scope, 31, true, |_, _| Err(())));
        assert!(r.active.is_none(), "released worker cannot mask the new open failure");
        assert_eq!(read_locked(&mut r, &scope), Some(unavailable));
        assert!(!r.start_with(&scope, 31, false, |_, _| panic!("failed gesture is still consumed")));

        let fresh = FixtureWorker::new();
        assert!(r.start_with(&scope, 32, false, |_, _| Ok(fresh.clone())));
        assert!(r.failed.is_none());
        old.sample(91, true);
        assert_eq!(read_locked(&mut r, &scope).unwrap().phase, Phase::Starting);
        fresh.sample(19, false);
        assert_eq!(read_locked(&mut r, &scope).unwrap().level, Some(19));
    }

    #[test]
    fn m46d_local_monitor_failed_output_stays_retired_across_pending_call_and_login() {
        let (mut r, old_scope) = presented_worker_fixture();
        let session = old_scope.witness.session;
        let old = FixtureWorker::new();
        assert!(r.start_with(&old_scope, 41, true, |_, _| Ok(old.clone())));
        old.sample(93, true);
        assert_eq!(read_locked(&mut r, &old_scope).unwrap().level, Some(93));

        // Output error may arrive before the connecting actor polls.
        old.read.set(Readback { phase: Phase::Unavailable, ..stopped(false) });
        let read = read_locked(&mut r, &old_scope).unwrap();
        assert_eq!((read.phase, read.level, read.monitoring, read.released),
            (Phase::Unavailable, None, false, false));
        assert!(!r.handoff_ready(session), "error notification is not worker drain");
        assert!(read_locked(&mut r, &old_scope).is_none());

        // Cancelled connection followed by a new login, on the same endpoints:
        // no witness, gesture, old level or release can be inherited.
        let current = VoiceSessionScope { epoch: session.epoch + 1, ..session };
        r.bind(current);
        r.publish(current, Some(witness_fixture(current)));
        let scope = Scope { witness: witness_fixture(current), login: old_scope.login + 1,
            admission: r.admission, ..old_scope.clone() };
        r.retain(Some(&scope));
        old.sample(99, true);
        assert!(!r.handoff_ready(session), "stale actor must not retire the new scope");
        assert_eq!(read_locked(&mut r, &scope), Some(stopped(false)));
        assert!(!r.start_with(&scope, 1, false, |_, _| panic!("overlapping old worker")));
        assert!(!r.handoff_ready(current), "new media owner also waits for old release");
        assert!(read_locked(&mut r, &scope).is_none());
        old.worker_released();
        assert!(r.handoff_ready(current));
        assert!(!r.start_with(&scope, 1, false, |_, _| panic!("old consent survived")));

        // Cancelled call leaves no implicit audio start. A new presentation
        // and explicit level-only gesture can recover after exact release.
        r.publish(current, Some(witness_fixture(current)));
        let retry = Scope { admission: r.admission, visit: scope.visit + 1, ..scope };
        r.retain(Some(&retry));
        let fresh = FixtureWorker::new();
        assert!(r.start_with(&retry, 2, false, |input, output| {
            assert_eq!(input, "synthetic-mic");
            assert!(output.is_none(), "level-only retry must stay silent");
            Ok(fresh.clone())
        }));
        old.sample(100, true);
        assert_eq!(read_locked(&mut r, &retry).unwrap().level, None);
        fresh.sample(0, false);
        let quiet = read_locked(&mut r, &retry).unwrap();
        assert_eq!((quiet.level, quiet.monitoring), (Some(0), false));
        r.stop_scope(&old_scope);
        assert_eq!(read_locked(&mut r, &retry), Some(quiet));
    }

    #[test]
    fn m51a_failed_sidetone_cannot_resume_on_same_visit_after_decline() {
        use model::voice::{VoiceInviteTicket, VoiceState};

        let (mut r, old_scope) = presented_worker_fixture();
        let session = old_scope.witness.session;
        let old = FixtureWorker::new();
        assert!(r.start_with(&old_scope, 81, true, |_, _| Ok(old.clone())));
        old.sample(93, true);
        assert!(read_locked(&mut r, &old_scope).unwrap().monitoring);
        old.read.set(Readback { phase: Phase::Unavailable, ..stopped(false) });

        // The audible/display cue can already be gone while the exact
        // invitation is still actionable. It is not idle permission.
        let mut voice = VoiceState {
            incoming_tickets: vec![VoiceInviteTicket {
                session, peer: 8, voice_chat: 17, generation: 2,
            }],
            ..VoiceState::default()
        };
        assert!(!voice_idle(&voice, None));
        assert!(!r.handoff_ready(session), "output failure is not worker release");
        assert!(!r.start_with(&old_scope, 82, true, |_, _| panic!("invite reopened capture")));

        // Decline clears the ticket without changing account, login, visit,
        // inventory or endpoint IDs. The still-draining worker is a fence.
        voice.incoming_tickets.clear();
        assert!(voice_idle(&voice, None));
        r.publish(session, Some(old_scope.witness.clone()));
        let scope = Scope { admission: r.admission, ..old_scope.clone() };
        assert_ne!(scope.presentation_revision(), old_scope.presentation_revision());
        r.retain(Some(&scope));
        assert_eq!(read_locked(&mut r, &scope), Some(stopped(false)));
        assert!(!r.start_with(&scope, 82, true, |_, _| panic!("capture overlapped failed sidetone")));

        old.worker_released();
        assert_eq!(read_locked(&mut r, &scope), None, "release does not resume capture");
        assert!(!r.start_with(&scope, 81, true, |_, _| panic!("replayed pre-decline gesture")));
        let fresh = FixtureWorker::new();
        assert!(r.start_with(&scope, 82, true, |input, output| {
            assert_eq!(input, "synthetic-mic");
            assert_eq!(output.as_deref(), Some("synthetic-out"));
            Ok(fresh.clone())
        }));

        // Late UI observation/stop refers to the old presentation, not to a
        // newer worker reusing exactly the same endpoint names and IDs.
        r.retain(Some(&old_scope));
        r.stop_scope(&old_scope);
        old.sample(99, true);
        assert_eq!(read_locked(&mut r, &scope).unwrap().phase, Phase::Starting);
        assert_eq!(read_locked(&mut r, &scope).unwrap().level, None);
        fresh.sample(0, true);
        let observed = read_locked(&mut r, &scope).unwrap();
        assert_eq!((observed.phase, observed.level, observed.monitoring),
            (Phase::Running, Some(0), true));
        assert!(read_locked(&mut r, &old_scope).is_none());
    }

    #[test]
    fn m51a_local_monitor_device_loss_never_follows_default_or_same_caption() {
        use model::voice::AudioDevice;

        let (mut r, old_scope) = presented_worker_fixture();
        let session = old_scope.witness.session;
        let mut settings = VoiceSettings::default();
        settings.readback.session = Some(session);
        settings.readback.inventory_revision = Some(3);
        settings.input = Some(old_scope.witness.input.clone());
        settings.output = old_scope.witness.output.clone();
        let mic = AudioDevice { id: "synthetic-mic".into(), name: "Same caption".into() };
        let output = AudioDevice { id: "synthetic-out".into(), name: "Same caption".into() };
        let replacement = AudioDevice { id: "different-route".into(), name: "Same caption".into() };
        let both = (vec![mic.clone()], vec![output.clone()]);
        assert!(witness(session, &settings, &both).is_some_and(|w| w == old_scope.witness));

        let old = FixtureWorker::new();
        assert!(r.start_with(&old_scope, 110, true, |_, _| Ok(old.clone())));
        old.sample(51, true);
        settings.readback.inventory_revision = Some(4);
        let missing_input = (vec![replacement.clone()], vec![output]);
        let revoked = witness(session, &settings, &missing_input);
        assert!(revoked.is_none(), "same-caption replacement must not authorize a missing mic");
        r.publish(session, revoked);
        assert!(read_locked(&mut r, &old_scope).is_none());
        assert!(!r.start_with(&old_scope, 111, false, |_, _| panic!("unlisted mic opened")));

        // The original mic returns, but not the pinned output; another
        // available device, even with the same name, is not that route.
        settings.readback.inventory_revision = Some(5);
        let missing_output = (vec![mic], vec![replacement]);
        let next = witness(session, &settings, &missing_output).unwrap();
        assert!(next.output.is_none());
        r.publish(session, Some(next.clone()));
        let scope = Scope { witness: next, admission: r.admission, ..old_scope };
        r.retain(Some(&scope));
        assert!(!r.start_with(&scope, 111, false, |_, _| panic!("prior streams are not released")));
        old.worker_released();
        assert!(!r.start_with(&scope, 111, true, |_, _| panic!("unlisted sink opened")));

        let fresh = FixtureWorker::new();
        assert!(r.start_with(&scope, 111, false, |input, output| {
            assert_eq!(input, "synthetic-mic");
            assert!(output.is_none(), "level-only cannot open an output");
            Ok(fresh.clone())
        }));
        fresh.sample(0, false);
        let observed = read_locked(&mut r, &scope).unwrap();
        assert_eq!((observed.level, observed.monitoring), (Some(0), false));
    }

    #[test]
    fn m54w_empty_readback_and_reconnect_cannot_restore_old_monitor_or_reuse_release() {
        let (mut r, original) = presented_worker_fixture();
        let session = original.witness.session;
        let old = FixtureWorker::new();
        assert!(r.start_with(&original, 200, true, |_, _| Ok(old.clone())));
        assert_eq!(read_locked(&mut r, &original).unwrap().phase, Phase::Starting);
        old.sample(0, true);
        assert_eq!(read_locked(&mut r, &original).unwrap().level, Some(0));
        // Lost measurement is different from silence. A backend observation
        // with no valid frame after a real sample is a one-way stop.
        old.read.set(Readback { phase: Phase::Running, level: None, monitoring: true, released: false });
        assert_eq!(read_locked(&mut r, &original), Some(stopped(false)));
        assert_eq!(old.readback(), stopped(false), "the readback actually stops the worker");
        // Even a late contradictory notification on the retired attempt
        // must not revive the displayed level or a playback indicator.
        old.read.set(Readback { phase: Phase::Running, level: Some(90), monitoring: true, released: false });
        assert_eq!(read_locked(&mut r, &original), Some(stopped(false)));
        assert!(!r.start_with(&original, 201, false, |_, _| panic!("empty sample is not release")));
        // The actual actor disconnects before asynchronous worker teardown.
        r.disconnect(session);
        let session2 = VoiceSessionScope { epoch: session.epoch + 1, ..session };
        r.bind(session2);
        let mut w = witness_fixture(session2);
        w.inventory += 1;
        w.output = Some("replacement-out".into());
        r.publish(session2, Some(w.clone()));
        let current = Scope { witness: w, login: original.login + 1, admission: r.admission,
            ..original.clone() };
        r.retain(Some(&current));
        r.publish(session, Some(original.witness.clone())); // delayed old actor
        r.retain(Some(&original));
        assert_eq!(read_locked(&mut r, &original), None);
        assert_eq!(read_locked(&mut r, &current), Some(stopped(false)));
        assert!(!r.start_with(&current, 1, true, |_, _| panic!("old worker release fence")));
        // Both stop and actual asynchronous release have now completed.
        old.read.set(stopped(false));
        old.worker_released();
        assert_eq!(read_locked(&mut r, &current), None);
        assert!(!r.start_with(&original, 201, true, |_, _| panic!("old consent after reconnect")));
        let next = FixtureWorker::new();
        assert!(r.start_with(&current, 1, true, |input, output| {
            assert_eq!(input, "synthetic-mic");
            assert_eq!(output.as_deref(), Some("replacement-out"));
            Ok(next.clone())
        }));
        r.stop_scope(&original);
        old.sample(100, true);
        assert_eq!(read_locked(&mut r, &current).unwrap().phase, Phase::Starting);
        next.sample(7, true);
        let fresh = read_locked(&mut r, &current).unwrap();
        assert_eq!((fresh.level, fresh.monitoring), (Some(7), true));
        r.stop_scope(&current);
        assert_eq!(read_locked(&mut r, &current), Some(stopped(false)));
        next.worker_released();
        assert_eq!(read_locked(&mut r, &current), Some(stopped(true)));
        assert!(!r.start_with(&current, 1, false, |_, _| panic!("replayed reconnect gesture")));
    }
}
