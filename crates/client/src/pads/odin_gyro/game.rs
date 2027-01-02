//! Transient opt-in for the otherwise unpaired Odin Deck. Never borrow
//! another controller's virtual pad, identity, activation or calibration.
use crate::pads::{
    self,
    gyro::{GyroActivation, GyroBehavior, GyroConfig, GyroTriggerState},
};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicU64, Ordering},
};
use std::time::Instant;
use super::{OdinGyroCalibration as BiasState, OdinGyroCalibrationAction as BiasAction};

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use super::evidence::Estimate;

type Key = (u64, u64, u32, u64); // account, login, app, launch
type Live = Arc<dyn Fn() -> bool + Send + Sync>;

#[derive(Clone, Copy)]
struct Selection {
    key: Key,
    generation: u64,
    config: GyroConfig,
}

impl Selection {
    fn matches(self, generation: u64, key: Key) -> bool {
        self.generation == generation && self.key == key
    }

    fn config_for(
        self,
        generation: u64,
        key: Key,
        available: impl FnOnce(u64, Key) -> bool,
    ) -> Option<GyroConfig> {
        (self.matches(generation, key) && supported(self.config) && available(generation, key))
            .then_some(self.config)
    }
}

#[cfg(test)]
mod game_config_readback_tests {
    use super::*;

    const READER: u64 = 7;

    fn mouse(sensitivity: f32, activation: GyroActivation) -> GyroConfig {
        GyroConfig {
            behavior: GyroBehavior::AsMouse,
            activation,
            sensitivity,
            ..GyroConfig::default()
        }
    }

    fn read(selection: Selection, reader: u64, key: Key, observed: Option<(u64, Key)>)
        -> Option<GyroConfig>
    {
        selection.config_for(reader, key, |g, k| observed == Some((g, k)))
    }

    #[test]
    fn m49s_gyro_play_relaunch_and_version_require_own_config() {
        let first = (1, 2, 42, 100);
        let restarted = (1, 2, 42, 101);
        // The launch observer identifies a new incarnation, not a display
        // title or a particular executable version string.
        let new_version = (1, 2, 42, 102);
        let game_b = (1, 2, 43, 103);
        let a = mouse(1.25, GyroActivation::LeftTriggerPull);
        let a_next = mouse(2.5, GyroActivation::RightTriggerPull);
        let b = mouse(4.0, GyroActivation::AlwaysOn);
        let original = Selection { key: first, generation: READER, config: a };
        assert_eq!(read(original, READER, first, Some((READER, first))), Some(a));
        for next in [restarted, new_version, game_b, (2, 2, 42, 100), (1, 3, 42, 100)] {
            assert_eq!(read(original, READER, next, Some((READER, next))), None,
                "a current observation is not authority to reuse another selection: {next:?}");
        }
        for (key, config) in [(restarted, a_next), (new_version, a_next), (game_b, b)] {
            let freshly_armed = Selection { key, generation: READER, config };
            assert_eq!(read(freshly_armed, READER, key, Some((READER, key))), Some(config));
            assert_eq!(read(freshly_armed, READER, first, Some((READER, first))), None,
                "a delayed observation from the departed launch cannot read the new configuration");
        }
    }

    #[test]
    fn m49s_gyro_play_foreground_return_and_reader_rotation_are_distinct() {
        let active = (1, 2, 42, 100);
        let config = mouse(3.0, GyroActivation::AlwaysOn);
        let selection = Selection { key: active, generation: READER, config };
        // The local selection and receipt authority are separate. The
        // availability callback is a synthetic snapshot, not a focus grant.
        assert_eq!(read(selection, READER, active, None), None);
        assert_eq!(read(selection, READER, active, Some((READER, active))), Some(config));
        assert_eq!(read(selection, READER + 1, active, Some((READER + 1, active))), None);
        let retained = ("fixture-incarnation".to_owned(), 10, 11);
        assert!(same_target(Some(&retained), ("fixture-incarnation", 10, 11)));
        assert!(!same_target(Some(&retained), ("fixture-incarnation", 10, 12)));
        assert_eq!(read(Selection { config: GyroConfig::default(), ..selection },
            READER, active, Some((READER, active))), None);
        assert_eq!(read(Selection { config: mouse(f32::NAN, GyroActivation::AlwaysOn), ..selection },
            READER, active, Some((READER, active))), None);
    }
}

struct Arm {
    selection: Selection,
    live: Option<Live>,
    // A new compositor grant may renew focus, never follow a replacement
    // process, surface or seat with the old selection.
    target: Option<(String, u32, u32)>,
    // Non-reused motion/packet-source revision: explicit bias transitions
    // cannot reuse the old packet or the relative scope even when
    // Start/Cancel returns to the same numeric bias within one reader poll.
    source_revision: u64,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    bias: GameBias,
}

static ARMED: Mutex<Option<Arm>> = Mutex::new(None);
static ELIGIBLE: AtomicU64 = AtomicU64::new(0);
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
static GRAVITY: AtomicU64 = AtomicU64::new(0);

/// A request made without a foreground grant may wait for its first one.
/// A request that has seen a grant cannot follow a regrant, even before the
/// first sensor packet. A grant loss or source change destroys it, including
/// a completed bias. Nothing here is persisted or copied from activity tests.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
pub(super) enum GameBias {
    #[default]
    Idle,
    Waiting { until: Instant, front_grant: Option<u64> },
    Bound { epoch: u64, until: Instant, last_report: Instant, estimate: Estimate },
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl GameBias {
    const REQUEST_AGE: std::time::Duration = std::time::Duration::from_secs(15);

    pub(super) fn state(&self) -> BiasState {
        match self {
            Self::Idle => BiasState::Idle,
            Self::Waiting { .. } => BiasState::Waiting,
            Self::Bound { estimate, .. } => estimate.game_state(),
        }
    }

    pub(super) fn reconcile(&mut self, epoch: Option<u64>, now: Instant, bind: bool) {
        let epoch = epoch.filter(|value| *value != 0);
        match self {
            Self::Waiting { until, front_grant } => {
                if now >= *until || (front_grant.is_some() && *front_grant != epoch) {
                    *self = Self::Idle;
                } else if let Some(epoch) = epoch {
                    if bind {
                        let mut estimate = Estimate::default();
                        estimate.begin_game(now);
                        *self = Self::Bound { epoch, until: *until, last_report: now, estimate };
                    } else {
                        // Seeing a grant pins the request, but only the reader can start sampling.
                        *front_grant = Some(epoch);
                    }
                }
            }
            Self::Bound { epoch: bound, until, last_report, estimate }
                if epoch != Some(*bound)
                    || (now >= *until && !matches!(estimate.game_state(), BiasState::Applied { .. }))
                    || now.checked_duration_since(*last_report)
                        .is_none_or(|age| age >= pads::GYRO_REPORT_MAX_AGE) =>
            {
                *self = Self::Idle;
            }
            _ => {}
        }
    }

    pub(super) fn control(&mut self, action: BiasAction, epoch: Option<u64>, now: Instant) -> BiasState {
        self.reconcile(epoch, now, false);
        match action {
            BiasAction::Start if matches!(self.state(), BiasState::Idle | BiasState::Applied { .. }) => {
                *self = Self::Waiting {
                    until: now + Self::REQUEST_AGE,
                    front_grant: epoch.filter(|value| *value != 0),
                };
            }
            BiasAction::Cancel | BiasAction::Clear => *self = Self::Idle,
            _ => {} // Inspect and repeated Start are never a lease renewal.
        }
        self.state()
    }

    pub(super) fn sampling(&self) -> bool {
        matches!(self, Self::Bound { estimate, .. }
            if !matches!(estimate.game_state(), BiasState::Applied { .. }))
    }

    pub(super) fn estimate(&mut self) -> Option<&mut Estimate> {
        match self {
            Self::Bound { estimate, .. }
                if !matches!(estimate.game_state(), BiasState::Applied { .. }) => Some(estimate),
            _ => None,
        }
    }

    pub(super) fn report(&mut self, single: bool, now: Instant) {
        if let Self::Bound { last_report, .. } = self
            && single && now >= *last_report
        {
            *last_report = now;
        }
    }

    pub(super) fn observe_reports(
        &mut self,
        events: &mut super::evidence::HostEvents,
        reports: &mut super::evidence::Reports,
        generation: u64, ready: Instant, ns: u64, now: Instant,
    ) -> bool {
        if !events.observe_game(reports, generation, ready, ns, now, self.estimate()) {
            *self = Self::Idle;
            return false;
        }
        self.report(events.current_sample(generation, now).is_some(), now);
        true
    }

    pub(super) fn bias(&self) -> pads::gyro::GyroBias {
        match self.state() {
            BiasState::Applied { offset_deg_s } => pads::gyro::GyroBias { offset_deg_s, calibrated: true },
            _ => Default::default(),
        }
    }
}

#[cfg(test)]
#[test]
fn m42v_start_on_visible_game_cannot_cross_regrant_before_first_packet() {
    use std::time::Duration;
    let now = Instant::now();
    let after = now + Duration::from_millis(1);
    for observed in [None, Some(42)] {
        let mut bias = GameBias::default();
        assert_eq!(bias.control(BiasAction::Start, Some(41), now), BiasState::Waiting);
        assert!(!bias.sampling(), "only the input worker starts collecting");
        bias.reconcile(observed, after, true);
        bias.reconcile(Some(42), after, true);
        assert_eq!(bias.state(), BiasState::Idle, "a new grant must not inherit the old Start");
        assert!(bias.estimate().is_none() && !bias.bias().calibrated);
    }
    let mut same = GameBias::default();
    same.control(BiasAction::Start, Some(41), now);
    same.reconcile(Some(41), after, true);
    assert!(same.sampling(), "the same foreground still gets its explicit request");
}

#[cfg(test)]
#[test]
fn m42v_pending_start_survives_only_until_its_first_game_grant() {
    use std::time::Duration;
    let now = Instant::now();
    let at = |ms| now + Duration::from_millis(ms);
    let mut bias = GameBias::default();
    bias.control(BiasAction::Start, None, now);
    bias.reconcile(None, at(1), false);
    assert_eq!(bias.state(), BiasState::Waiting, "explicit pre-focus selection is supported");
    bias.reconcile(Some(41), at(2), false); // compositor grants; no sensor observation yet
    assert!(!bias.sampling());
    bias.reconcile(Some(42), at(3), false); // same pad and window, different grant
    bias.reconcile(Some(42), at(4), true);
    assert_eq!(bias.state(), BiasState::Idle, "an unpolled first grant is not reusable");

    bias.control(BiasAction::Start, None, at(5));
    bias.reconcile(Some(43), at(6), false);
    bias.reconcile(Some(43), at(7), true);
    assert!(bias.sampling(), "collect only on the first verified grant");
    bias.reconcile(Some(43), at(7) + pads::GYRO_REPORT_MAX_AGE, false);
    assert_eq!(bias.state(), BiasState::Idle, "no report means no renewal");
}

// Isolate this sampler from the unrelated SDL/evdev roster. In particular,
// a virtual Xbox poll must neither claim nor renew this endpoint.
fn output() -> &'static Mutex<pads::GyroOutputState> {
    static STATE: OnceLock<Mutex<pads::GyroOutputState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(Default::default()))
}

fn matches_reader(generation: u64, key: Key) -> bool {
    generation != 0
        && u32::try_from(generation).is_ok()
        && key.0 != 0
        && key.1 != 0
        && key.2 != 0
        && key.3 != 0
        && ELIGIBLE.load(Ordering::Acquire) == generation
        && super::odin_gyro_generation() == Some(generation)
        && pads::vpad_active()
        && crate::input_config::active_game_app_id() == key.2
}

fn managed_output_capability(reader_current: bool, policy_enabled: bool) -> pads::GyroOutputCapability {
    // The sole managed HID reader has a target-relative compositor sink.
    // InputPlumber owns the native Deck pad. vpad_active is a launch-wide
    // forwarding count, NOT a writer for this reader's exact generation.
    // No SDL/vpad roster, product name or model match can extend this route.
    if reader_current && policy_enabled { pads::GyroOutputCapability::RelativeOnly }
    else { pads::GyroOutputCapability::Unavailable }
}

/// Read the actual same-generation managed editor route without enabling
/// sampling, granting foreground or claiming a game write. NativePad would
/// require a verified writer for this exact InputPlumber-owned pad (including
/// physical-axis composition and revocation); the existing route is relative.
pub fn odin_gyro_game_output_capability(generation: u64, key: Key) -> pads::GyroOutputCapability {
    let ready=odin_gyro_game_available(generation,key);
    // Repeat the read-only generation/launch observation after the policy
    // lock was released; a replaced reader cannot inherit the old result.
    // This is an editor readback, not a new lock on the hot sampler path.
    managed_output_capability(ready && matches_reader(generation,key),ready)
}

/// Whether the already verified, sole managed motion source can be chosen.
/// This is not foreground authorization.
pub fn odin_gyro_game_available(generation: u64, key: Key) -> bool {
    matches_reader(generation, key)
        && pads::settings_lock()
            .lock()
            .is_ok_and(|s| s.families.generic && s.calibration.gyro_enabled)
}

#[cfg(test)]
#[test]
fn w52_odin_managed_output_capability_never_borrows_a_native_pad() {
    use pads::{GyroOutputCapability as Cap, ScopedGyroMode as Mode};
    for (reader,policy,expected) in [(true,true,Cap::RelativeOnly),(false,true,Cap::Unavailable),
        (true,false,Cap::Unavailable),(false,false,Cap::Unavailable)] {
        let cap=managed_output_capability(reader,policy);
        assert_eq!(cap,expected);
        assert_eq!(cap.allows(Mode::AsMouse),reader&&policy);
        assert!(!cap.allows(Mode::AsRightStick));
    }
    let cfg=GyroConfig{behavior:GyroBehavior::AsMouse,activation:GyroActivation::AlwaysOn,..Default::default()};
    let mut packet=[0u8;64];
    packet[..4].copy_from_slice(&[1,0,9,64]);
    assert!(gate(cfg,&packet).is_some());
    for behavior in [GyroBehavior::Off,GyroBehavior::AsRightStick,GyroBehavior::AsLeftStick,GyroBehavior::AsDpad] {
        let unsupported=GyroConfig{behavior,..cfg};
        assert!(!supported(unsupported));
        assert!(gate(unsupported,&packet).is_none());
    }
}

fn supported(c: GyroConfig) -> bool {
    c.behavior == GyroBehavior::AsMouse && supported_activation(c)
}

fn supported_activation(c: GyroConfig) -> bool {
    c == c.clamped()
        && match c.activation {
            GyroActivation::AlwaysOn
            | GyroActivation::LeftTriggerPull
            | GyroActivation::RightTriggerPull => true,
            GyroActivation::ButtonHold | GyroActivation::ButtonNotHeld => button(c.activation_button_mask).is_some(),
            _ => false,
        }
}

/// Data from an independently authenticated *game-side* consumer binding.
/// This is not a device/focus grant: a compositor display receipt, a vpad
/// count or an InputPlumber capability cannot create this binding. The future
/// single-pad consumer must bind the exact reader and launch to its own
/// non-reused connection generation before constructing it.
#[derive(Clone, PartialEq, Eq)]
pub struct OwnedAnalogTicket {
    // An actual same-source match cannot be assembled from public numeric IDs.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    reader_match: Option<super::target_identity::ReaderMatch>,
    pub launch: (u64, u64, u32, u64),
    pub reader_generation: u64,
    /// Generation of the actual existing pad in the game-side input reader.
    pub pad_generation: u64,
    pub consumer_generation: u64,
    /// Non-reused explicit motion arm/config/calibration generation.
    pub arm_generation: u64,
    pub compositor_instance: String,
    pub foreground_epoch: u32,
    pub surface: u32,
    pub seat: u32,
}

impl OwnedAnalogTicket {
    /// For a *future* already-authorized native game consumer: join the real
    /// managed Reader with the independently held DeckProof, not a second
    /// pad or a compositor display receipt. This matches source only. The
    /// caller still needs its independently authenticated live game, focus,
    /// arm and consumption boundary. Today no such native consumer calls it;
    /// in particular the managed fallback excludes the SDL Deck path.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[allow(clippy::too_many_arguments)]
    pub(in crate::pads) fn bind_current_source(
        launch: Key, reader_generation: u64, consumer_generation: u64, arm_generation: u64,
        compositor_instance: String, foreground_epoch: u32, surface: u32, seat: u32,
        proof: &pads::deck_uhid_identity::DeckProof, now: Instant,
    ) -> Option<Self> {
        if !odin_gyro_game_available(reader_generation, launch) || pads::inspection::active() { return None; }
        let (binding, target, pad_generation, owner_expires, witness) = proof.current_binding(now)?;
        let (source, expires) = super::managed::current_source(reader_generation, now)?;
        let reader_match = source.match_consumer(reader_generation, binding, target,
            pad_generation, witness, now, expires.min(owner_expires))?;
        let ticket = Self {
            reader_match: Some(reader_match), launch, reader_generation,
            pad_generation: u64::from(pad_generation), consumer_generation, arm_generation,
            compositor_instance, foreground_epoch, surface, seat,
        };
        ticket.complete().then_some(ticket)
    }

    fn source_current(&self, now: Instant) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let Some(matched) = self.reader_match.as_ref() else { return false; };
            if u64::from(matched.pad_generation) != self.pad_generation
                || !odin_gyro_game_available(self.reader_generation, self.launch) || pads::inspection::active() {
                return false;
            }
            super::managed::current_source(self.reader_generation, now).is_some_and(|(current, _)|
                matched.current(&current, self.reader_generation, now))
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { let _ = now; false }
    }

    fn complete(&self) -> bool {
        let (owner, login, app, launch) = self.launch;
        owner != 0 && login != 0 && app != 0 && launch != 0
            && self.reader_generation != 0 && u32::try_from(self.reader_generation).is_ok()
            && self.pad_generation != 0 && self.consumer_generation != 0
            && self.arm_generation != 0
            && !self.compositor_instance.is_empty() && self.compositor_instance.len() <= 1024
            && self.foreground_epoch != 0 && self.surface != 0 && self.seat != 0
    }
}

/// A raw game report, not the separate activity-test UI sample. The producer
/// must obtain this from the same verified HID reader/activation observation
/// and keep its original monotonic timestamps through the handoff. It is not
/// sufficient to construct one from a display snapshot or repeated sampler poll.
pub struct OwnedAnalogReport<'a> {
    pub ticket: &'a OwnedAnalogTicket,
    pub sequence: u64,
    pub host_event_ns: u64,
    pub received_at: Instant,
    pub raw_degrees_per_second: [f32; 3],
    pub trigger: GyroTriggerState,
}

/// Physical axes from the existing pad at the current consumer read. The
/// independently bound pad witness is part of every actual physical sample,
/// so a second pad's neutral frame cannot admit this source's contribution.
pub struct OwnedAnalogPhysicalFrame<'a> {
    pub ticket: &'a OwnedAnalogTicket,
    pub observed_at: Instant,
    pub axes: [i16; 2],
}

/// Bounded, in-memory receiver for one actual managed game's existing native
/// right-stick stream. The caller supplies that same pad's fresh physical axes
/// *after* its existing deadzone/calibration (XInput sign, +Y up). This receiver
/// never opens devices, creates a pad, writes output, or claims a receipt.
///
/// There is deliberately no production caller or NativePad capability yet:
/// a real per-game, same-device reader/output binding must supply `current`
/// below at the final consumption boundary. In particular, do not adapt the
/// existing mouse sink, display-only ForegroundProof, global SendEvent or the
/// Windows-only XInput shared mapping into this boundary.
pub struct OwnedAnalogConsumer {
    ticket: OwnedAnalogTicket,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    source_arm: Option<(u64,u64,u64)>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    source_deadline: Option<Instant>,
    #[cfg(test)]
    fixture: bool,
    aim: pads::gyro::AimStream,
    retired: bool,
    manual: bool,
    last_poll: Instant,
    after: Instant,
    last_report: Option<(u64, u64, Instant)>,
    projected: Option<([i16; 2], Instant)>,
}

impl OwnedAnalogConsumer {
    const MAX_AGE: std::time::Duration = std::time::Duration::from_millis(20);

    /// The caller already has one actual consumer binding and its same-game
    /// stationary bias (or default uncalibrated zero), not an activity bias.
    /// Binding a new target/config/bias always requires a new non-reused
    /// arm generation and creates a cold receiver.
    pub fn new(
        ticket: OwnedAnalogTicket, config: GyroConfig, bias: pads::gyro::GyroBias, now: Instant,
    ) -> Option<Self> {
        if !ticket.source_current(now) { return None; }
        Self::new_inner(ticket, config, bias, now)
    }

    // Only the unit tests can exercise the existing pure receiver without an
    // actual native producer/consumer match. Production cannot opt into it.
    #[cfg(test)]
    fn new_fixture(ticket: OwnedAnalogTicket, config: GyroConfig, bias: pads::gyro::GyroBias,
        now: Instant) -> Option<Self> {
        let mut consumer = Self::new_inner(ticket, config, bias, now)?;
        consumer.fixture = true;
        Some(consumer)
    }

    fn new_inner(ticket: OwnedAnalogTicket, config: GyroConfig, bias: pads::gyro::GyroBias,
        now: Instant) -> Option<Self> {
        if !ticket.complete() || config.behavior != GyroBehavior::AsRightStick
            || !supported_activation(config)
            || !bias.offset_deg_s.iter().all(|axis| axis.is_finite())
            || (!bias.calibrated && bias.offset_deg_s != [0.; 3])
        {
            return None;
        }
        let mut aim = pads::gyro::AimStream::default();
        aim.configure(ticket.launch.2, Some(config), bias);
        aim.retire_scope();
        Some(Self {
            ticket,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            source_arm: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            source_deadline: None,
            #[cfg(test)]
            fixture: false,
            aim, retired: false, manual: false, last_poll: now, after: now,
            last_report: None, projected: None,
        })
    }

    /// Drop only this receiver's contribution; never write zero over a
    /// currently held physical stick. A retired ticket cannot reacquire.
    pub fn revoke(&mut self) {
        self.retired = true;
        self.projected = None;
        self.aim.retire_scope();
    }

    fn clear_at(&mut self, now: Instant) {
        self.after = self.after.max(now);
        self.projected = None;
        self.aim.retire_scope();
    }

    /// Consume one game-side physical read. `current` must be supplied on
    /// every read from the independently verified, still-owned binding, not
    /// cached at the producer. Missing physical read isn't a centered stick:
    /// return None and permanently retire this contribution. The caller must
    /// still apply its ordinary disconnect semantics.
    pub fn consume_native_read(
        &mut self, current: Option<&OwnedAnalogTicket>,
        physical: Option<OwnedAnalogPhysicalFrame<'_>>,
    ) -> Option<[i16; 2]> {
        let now = Instant::now();
        let Some(frame) = physical.filter(|p| now.checked_duration_since(p.observed_at)
            .is_some_and(|age| age < Self::MAX_AGE)) else { self.revoke(); return None; };
        let original = frame.axes;
        let observed_at = frame.observed_at;
        if !super::analog_consumer::may_take(self.retired, self.last_poll, now) {
            self.revoke();
            return Some(original);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let value = current.filter(|t| *t == &self.ticket && frame.ticket == *t).and_then(|ticket| {
            let matched = ticket.reader_match.as_ref()?;
            let (reader, _) = super::managed::current_source(ticket.reader_generation, now)?;
            with_current_same_report_scope(ticket, |scope, at| {
                if !matched.current(&reader, ticket.reader_generation, at)
                    || !super::analog_consumer::same_source_arm(&mut self.source_arm,
                        scope.reader_generation, scope.source_grant_epoch, scope.source_revision) {
                    return None;
                }
                let packet = matched.take_same_game_report(&reader, scope, at);
                // The producer's raw stick bytes must never stand in for this
                // game's actual calibrated physical read or its manual mapping.
                let report = if let Some(p) = packet {
                    if !p.fields.motion_changed || p.received_at > observed_at {
                        self.source_deadline = None;
                        self.clear_at(at);
                        None
                    } else {
                        self.source_deadline = Some(p.expires);
                        Some(OwnedAnalogReport { ticket, sequence: p.delivery_sequence, host_event_ns: p.host_event_ns,
                            received_at: p.received_at, raw_degrees_per_second: p.fields.raw_degrees_per_second,
                            trigger: p.fields.trigger })
                    }
                } else {
                    if self.source_deadline.is_none_or(|end| at >= end) { self.clear_at(at); }
                    None
                };
                let projected = self.reduce_frame(Some(ticket), Some(frame), report, at)?;
                let after = Instant::now();
                if !matched.current(&reader, ticket.reader_generation, after) { return None; }
                Some(if self.source_deadline.is_some_and(|end| after < end) { projected } else { original })
            })
        });
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let value = { let _ = current; None };
        // The native reader/foreground must still be live after the reduction.
        // Failure revokes only this consumer, never the ordinary gamepad.
        if value.is_none() { self.revoke(); }
        let final_read = super::analog_consumer::finish_read(original, observed_at, Instant::now(), Self::MAX_AGE, value);
        if final_read.is_none() { self.revoke(); }
        final_read
    }

    /// Compatibility entry. A production caller cannot introduce arbitrary
    /// rates, relabel a packet, supply a made-up observation time or bypass
    /// the live native read. Only the test-only fixture may inject input.
    pub fn consume_frame(
        &mut self, current: Option<&OwnedAnalogTicket>, physical: Option<OwnedAnalogPhysicalFrame<'_>>,
        report: Option<OwnedAnalogReport<'_>>, now: Instant,
    ) -> Option<[i16; 2]> {
        #[cfg(test)]
        if self.fixture { return self.reduce_frame(current,physical,report,now); }
        let _ = (report, now);
        self.consume_native_read(current, physical)
    }

    fn reduce_frame(
        &mut self,
        current: Option<&OwnedAnalogTicket>,
        physical: Option<OwnedAnalogPhysicalFrame<'_>>,
        report: Option<OwnedAnalogReport<'_>>,
        now: Instant,
    ) -> Option<[i16; 2]> {
        let Some(physical) = physical.filter(|frame| {
            now.checked_duration_since(frame.observed_at).is_some_and(|age| age < Self::MAX_AGE)
        }) else {
            self.revoke();
            return None;
        };
        // A renewed current consumer ticket may have fresh independently
        // observed deadlines but must retain the exact source identity. Both
        // reader replacement/retirement and an expired consumer proof revoke.
        let source_current = current.is_some_and(|ticket| ticket.source_current(now));
        #[cfg(test)]
        let source_current = self.fixture || source_current;
        if self.retired || now < self.last_poll || current != Some(&self.ticket)
            || !source_current || physical.ticket != &self.ticket
        {
            self.revoke();
            return Some(physical.axes);
        }
        self.last_poll = now;
        // Quiet input expires the prior activation as well as its projection,
        // even if no projection was produced by its initial boundary sample.
        // A fresh report after the gap can anchor a new scope, never skip it.
        if self.last_report.is_some_and(|(_, _, at)| {
            now.checked_duration_since(at).is_none_or(|age| age >= Self::MAX_AGE)
        }) {
            self.projected = None;
            self.aim.retire_scope();
        }
        let physical = physical.axes;
        let manual = physical != [0, 0];
        let boundary = manual || self.manual;
        self.manual = manual;
        // The whole physical vector takes priority; do not add gyro onto
        // either axis of a non-neutral physical stick. The release frame
        // itself also cannot reuse a report generated while manual was held.
        if boundary {
            self.clear_at(now);
        }
        if let Some(report) = report {
            let strictly_new = self.last_report.is_none_or(|(seq, ns, received)| {
                report.sequence > seq && report.host_event_ns > ns && report.received_at > received
            });
            if report.ticket != &self.ticket || report.sequence == 0 || report.host_event_ns == 0
                || !strictly_new
                || now.checked_duration_since(report.received_at).is_none_or(|age| age >= Self::MAX_AGE)
                || !report.raw_degrees_per_second.iter().all(|axis| axis.is_finite())
                || ![report.trigger.left_trigger, report.trigger.right_trigger]
                    .iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v))
            {
                self.clear_at(now);
                return Some(physical);
            }
            // Record even a manual/gate-boundary sample, so a late repeat
            // cannot be used after the physical stick or button is released.
            self.last_report = Some((report.sequence, report.host_event_ns, report.received_at));
            if boundary || report.received_at <= self.after {
                return Some(physical);
            }
            if !self.aim.admit_scoped_live(true, true, true, report.trigger) {
                self.projected = None;
                return Some(physical);
            }
            let out = self.aim.gamepad(Some(report.raw_degrees_per_second), report.trigger);
            let Some(pads::gyro::GyroOutput::RightStick { x, y }) = out else {
                self.clear_at(now);
                return Some(physical);
            };
            if !x.is_finite() || !y.is_finite() {
                self.clear_at(now);
                return Some(physical);
            }
            let axis = |v: f32| (v.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            self.projected = Some(([axis(x), axis(y)], report.received_at));
        }
        if boundary {
            return Some(physical);
        }
        // Absolute projection may remain current for at most the source
        // report budget; duplicate reports never refresh this deadline.
        if let Some((axes, at)) = self.projected {
            if now.checked_duration_since(at).is_some_and(|age| age < Self::MAX_AGE) {
                return Some(axes);
            }
            self.clear_at(now);
        }
        Some(physical)
    }
}

#[cfg(test)]
mod owned_analog_tests {
    use super::*;
    use std::time::Duration;

    fn ticket() -> OwnedAnalogTicket {
        OwnedAnalogTicket {
            reader_match: None,
            launch: (1, 2, 3, 4), reader_generation: 7, pad_generation: 6, consumer_generation: 8,
            arm_generation: 12,
            compositor_instance: "fixture".into(), foreground_epoch: 9, surface: 10, seat: 11,
        }
    }

    fn config() -> GyroConfig {
        GyroConfig {
            behavior: GyroBehavior::AsRightStick,
            activation: GyroActivation::ButtonHold, activation_button_mask: 0x1000,
            sensitivity: 2.0, deadzone_deg_s: 5.0, stick_full_scale_deg_s: 180.0,
            ..Default::default()
        }
    }

    fn report<'a>(ticket: &'a OwnedAnalogTicket, base: Instant, seq: u64, held: bool)
        -> OwnedAnalogReport<'a>
    {
        OwnedAnalogReport {
            ticket, sequence: seq, host_event_ns: seq * 1000,
            received_at: base + Duration::from_millis(seq),
            raw_degrees_per_second: [0., -90., 0.],
            trigger: GyroTriggerState { button_hold: held, ..Default::default() },
        }
    }

    fn axes(t: &OwnedAnalogTicket, at: Instant, values: [i16; 2]) -> Option<OwnedAnalogPhysicalFrame<'_>> {
        Some(OwnedAnalogPhysicalFrame { ticket: t, observed_at: at, axes: values })
    }

    fn frame(
        c: &mut OwnedAnalogConsumer, t: &OwnedAnalogTicket, base: Instant, seq: u64,
        physical: [i16; 2], held: bool,
    ) -> [i16; 2] {
        c.consume_frame(Some(t), axes(t, base + Duration::from_millis(seq), physical),
            Some(report(t, base, seq, held)), base + Duration::from_millis(seq)).unwrap()
    }

    #[test]
    fn m48b_reassigned_game_stick_drops_old_activation_and_recenters() {
        let base = Instant::now();
        let at = |i| base + Duration::from_millis(i);
        let old = OwnedAnalogTicket { compositor_instance: reassign_fixture::OLD.into(), ..ticket() };
        for (instance, surface, seat) in reassign_fixture::REPLACEMENTS {
            let next = OwnedAnalogTicket { compositor_instance: instance.into(), surface, seat, ..old.clone() };

            let new = |t: &OwnedAnalogTicket, when| {
                OwnedAnalogConsumer::new_fixture(t.clone(), config(), Default::default(), when).unwrap()
            };
            let mut a = new(&old, base);
            assert_eq!(frame(&mut a, &old, base, 1, [0, 0], true), [0, 0]);
            assert_ne!(frame(&mut a, &old, base, 2, [0, 0], true), [0, 0]);
            assert_eq!(a.consume_frame(None, axes(&old, at(3), [41, -17]), None, at(3)),
                Some([41, -17]), "focus loss must not center a held physical stick");
            assert_eq!(frame(&mut a, &next, base, 4, [0, 0], true), [0, 0]);
            assert_eq!(frame(&mut a, &old, base, 5, [0, 0], true), [0, 0]);

            let mut b = new(&next, at(5));
            // A late held report gets a plausible newer sequence and arrival.
            // Neither its button nor its rate is an observation for the new game.
            for k in [6, 7] {
                assert_eq!(b.consume_frame(Some(&next), axes(&next, at(k), [0, 0]),
                    Some(report(&old, base, k, true)), at(k)), Some([0, 0]));
            }
            assert_eq!(frame(&mut b, &next, base, 8, [0, 0], false), [0, 0]);
            assert_eq!(frame(&mut b, &next, base, 9, [0, 0], true), [0, 0]);
            assert_ne!(frame(&mut b, &next, base, 10, [0, 0], true), [0, 0]);
            assert_eq!(frame(&mut b, &next, base, 11, [-800, 601], true), [-800, 601]);
            assert_eq!(frame(&mut b, &next, base, 12, [0, 0], true), [0, 0]);
            assert_eq!(b.consume_frame(Some(&next), axes(&next, at(13), [0, 0]),
                None, at(13)), Some([0, 0]), "recenter must not replay the prior projection");
            assert_eq!(frame(&mut b, &next, base, 14, [0, 0], true), [0, 0]);
            assert_ne!(frame(&mut b, &next, base, 15, [0, 0], true), [0, 0]);
        }
    }

    #[test]
    fn w52_owned_analog_receiver_preserves_manual_axes_and_gate_boundaries() {
        let t = ticket();
        let base = Instant::now();
        let cfg = config();
        let bias = pads::gyro::GyroBias { calibrated: true, offset_deg_s: [0., -10., 0.] };
        let mut c = OwnedAnalogConsumer::new_fixture(t.clone(), cfg, bias, base).unwrap();
        assert_eq!(frame(&mut c, &t, base, 1, [0, 0], true), [0, 0]);
        let got = frame(&mut c, &t, base, 2, [0, 0], true);
        let pads::gyro::GyroOutput::RightStick { x, y } = pads::gyro::GyroProcessor::with_bias(cfg, bias, true)
            .step([0., -90., 0.], GyroTriggerState { button_hold: true, ..Default::default() }, 0.0)
        else { panic!("right-stick projection"); };
        assert_eq!(got, [(x * 32767.).round() as i16, (y * 32767.).round() as i16]);
        assert_ne!(got, [0, 0]);
        assert_eq!(frame(&mut c, &t, base, 3, [-32768, 123], true), [-32768, 123]);
        assert_eq!(frame(&mut c, &t, base, 4, [0, 234], true), [0, 234]);
        assert_eq!(frame(&mut c, &t, base, 5, [0, 0], true), [0, 0]); // release boundary
        assert_eq!(frame(&mut c, &t, base, 6, [0, 0], true), [0, 0]); // scope anchor
        assert_eq!(frame(&mut c, &t, base, 7, [0, 0], true), got);
        assert_eq!(frame(&mut c, &t, base, 8, [0, 0], false), [0, 0]);
        assert_eq!(frame(&mut c, &t, base, 9, [0, 0], true), [0, 0]);
        assert_eq!(frame(&mut c, &t, base, 10, [0, 0], true), got);
        assert_eq!(c.consume_frame(Some(&t), axes(&t, base + Duration::from_millis(29), [0, 0]), None,
            base + Duration::from_millis(29)), Some(got));
        assert_eq!(c.consume_frame(Some(&t), axes(&t, base + Duration::from_millis(30), [0, 0]), None,
            base + Duration::from_millis(30)), Some([0, 0])); // exact expiry
        assert_eq!(frame(&mut c, &t, base, 31, [0, 0], true), [0, 0]);
        assert_eq!(frame(&mut c, &t, base, 32, [0, 0], true), got);
        c.revoke();
        assert_eq!(frame(&mut c, &t, base, 33, [88, -99], true), [88, -99]);
        assert_eq!(frame(&mut c, &t, base, 34, [0, 0], true), [0, 0]);
    }

    #[test]
    fn w52_owned_analog_receiver_rejects_stale_replacement_and_missing_physical_read() {
        let t = ticket();
        let base = Instant::now();
        let new = || OwnedAnalogConsumer::new_fixture(t.clone(), config(), Default::default(), base).unwrap();
        let mut variants = Vec::new();
        for (i, launch) in [(0, (9, 2, 3, 4)), (1, (1, 9, 3, 4)),
            (2, (1, 2, 9, 4)), (3, (1, 2, 3, 9))] {
            let mut other = t.clone();
            other.launch = launch;
            variants.push((i, other));
        }
        for i in 4..=11 {
            let mut other = t.clone();
            match i {
                4 => other.reader_generation += 1,
                5 => other.consumer_generation += 1,
                6 => other.foreground_epoch += 1,
                7 => other.surface += 1,
                8 => other.seat += 1,
                9 => other.compositor_instance.push('x'),
                10 => other.pad_generation += 1,
                11 => other.arm_generation += 1,
                _ => unreachable!(),
            }
            variants.push((i, other));
        }
        for (i, other) in variants {
            let mut c = new();
            frame(&mut c, &t, base, 1, [0, 0], true);
            assert_ne!(frame(&mut c, &t, base, 2, [0, 0], true), [0, 0]);
            assert_eq!(c.consume_frame(Some(&other), axes(&t, base + Duration::from_millis(3), [11, -22]), Some(report(&t, base, 3, true)),
                base + Duration::from_millis(3)), Some([11, -22]), "scope field {i}");
            assert_eq!(frame(&mut c, &t, base, 4, [0, 0], true), [0, 0]);
            assert_eq!(frame(&mut c, &t, base, 5, [0, 0], true), [0, 0]);
        }
        let mut c = new();
        frame(&mut c, &t, base, 1, [0, 0], true);
        assert_ne!(frame(&mut c, &t, base, 2, [0, 0], true), [0, 0]);
        assert_eq!(c.consume_frame(Some(&t), None, Some(report(&t, base, 3, true)),
            base + Duration::from_millis(3)), None);
        assert_eq!(frame(&mut c, &t, base, 4, [0, 0], true), [0, 0]);
        assert_eq!(frame(&mut c, &t, base, 5, [0, 0], true), [0, 0]);
        let mut c = new();
        frame(&mut c, &t, base, 1, [0, 0], true);
        assert_ne!(frame(&mut c, &t, base, 2, [0, 0], true), [0, 0]);
        assert_eq!(c.consume_frame(None, axes(&t, base + Duration::from_millis(3), [70, -80]), None, base + Duration::from_millis(3)),
            Some([70, -80]));
        assert_eq!(frame(&mut c, &t, base, 4, [0, 0], true), [0, 0]);
        let mut other = t.clone();
        other.pad_generation += 1;
        let mut c = new();
        frame(&mut c, &t, base, 1, [0, 0], true);
        assert_ne!(frame(&mut c, &t, base, 2, [0, 0], true), [0, 0]);
        assert_eq!(c.consume_frame(Some(&t), axes(&other, base + Duration::from_millis(3), [0, 0]),
            Some(report(&t, base, 3, true)), base + Duration::from_millis(3)), Some([0, 0]));
        assert_eq!(frame(&mut c, &t, base, 4, [0, 0], true), [0, 0]);
        let mut c = new();
        frame(&mut c, &t, base, 1, [0, 0], true);
        assert_ne!(frame(&mut c, &t, base, 2, [0, 0], true), [0, 0]);
        assert_eq!(c.consume_frame(Some(&t), axes(&t, base, [0, 0]),
            Some(report(&t, base, 20, true)), base + Duration::from_millis(20)), None);
        assert_eq!(frame(&mut c, &t, base, 21, [0, 0], true), [0, 0]);
    }

    #[test]
    fn w52_owned_analog_receiver_rejects_pregrant_replay_and_bad_packets() {
        let t = ticket();
        let base = Instant::now();
        let mut c = OwnedAnalogConsumer::new_fixture(t.clone(), config(), Default::default(), base).unwrap();
        let old_base = base - Duration::from_millis(1);
        assert_eq!(c.consume_frame(Some(&t), axes(&t, base, [0, 0]), Some(report(&t, old_base, 1, true)), base),
            Some([0, 0])); // pregrant boundary
        assert_eq!(frame(&mut c, &t, base, 2, [0, 0], true), [0, 0]);
        let got = frame(&mut c, &t, base, 3, [0, 0], true);
        assert_ne!(got, [0, 0]);
        assert_eq!(c.consume_frame(Some(&t), axes(&t, base + Duration::from_millis(4), [0, 0]), Some(report(&t, base, 3, true)),
            base + Duration::from_millis(4)), Some([0, 0]));
        assert_eq!(frame(&mut c, &t, base, 5, [0, 0], true), [0, 0]);
        assert_eq!(frame(&mut c, &t, base, 6, [0, 0], true), got);
        let mut malformed = report(&t, base, 7, true);
        malformed.raw_degrees_per_second[0] = f32::NAN;
        assert_eq!(c.consume_frame(Some(&t), axes(&t, base + Duration::from_millis(7), [0, 0]), Some(malformed), base + Duration::from_millis(7)),
            Some([0, 0]));
        assert_eq!(frame(&mut c, &t, base, 8, [0, 0], true), [0, 0]);
        assert_eq!(frame(&mut c, &t, base, 9, [0, 0], true), got);
        let mut malformed = report(&t, base, 10, true);
        malformed.trigger.right_trigger = f32::INFINITY;
        assert_eq!(c.consume_frame(Some(&t), axes(&t, base + Duration::from_millis(10), [0, 0]), Some(malformed), base + Duration::from_millis(10)),
            Some([0, 0]));
        let mut other = t.clone();
        other.reader_generation += 1;
        assert_eq!(c.consume_frame(Some(&t), axes(&t, base + Duration::from_millis(11), [0, 0]), Some(report(&other, base, 11, true)),
            base + Duration::from_millis(11)), Some([0, 0]));
        assert_eq!(frame(&mut c, &t, base, 12, [0, 0], true), [0, 0]);
        assert_eq!(frame(&mut c, &t, base, 13, [0, 0], true), got);
        let mut c = OwnedAnalogConsumer::new_fixture(t.clone(), config(), Default::default(), base).unwrap();
        assert_eq!(frame(&mut c, &t, base, 1, [0, 0], true), [0, 0]);
        // A gap while still waiting for the first output must also re-anchor.
        assert_eq!(frame(&mut c, &t, base, 21, [0, 0], true), [0, 0]);
        assert_eq!(frame(&mut c, &t, base, 22, [0, 0], true), got);
        let mut future = report(&t, base, 25, true);
        future.host_event_ns += 1;
        assert_eq!(c.consume_frame(Some(&t), axes(&t, base + Duration::from_millis(23), [0, 0]), Some(future),
            base + Duration::from_millis(23)), Some([0, 0]));
    }

    #[test]
    fn w52_owned_analog_production_constructor_requires_real_source_not_numeric_ticket() {
        let t = ticket(); // Every numeric field is nonzero but no native match.
        assert!(t.complete());
        assert!(OwnedAnalogConsumer::new(t, config(), Default::default(), Instant::now()).is_none());
    }

    #[test]
    fn w52_owned_analog_receiver_has_no_relative_or_unproven_activation_fallback() {
        let t = ticket();
        let base = Instant::now();
        for behavior in [GyroBehavior::AsMouse, GyroBehavior::AsLeftStick, GyroBehavior::AsDpad, GyroBehavior::Off] {
            assert!(OwnedAnalogConsumer::new_fixture(t.clone(), GyroConfig { behavior, ..config() },
                Default::default(), base).is_none());
        }
        for activation in [GyroActivation::StickTouch, GyroActivation::BackPaddle] {
            assert!(OwnedAnalogConsumer::new_fixture(t.clone(), GyroConfig { activation, ..config() },
                Default::default(), base).is_none());
        }
        let mut incomplete = t.clone();
        incomplete.consumer_generation = 0;
        assert!(OwnedAnalogConsumer::new_fixture(incomplete, config(), Default::default(), base).is_none());
        assert_eq!(managed_output_capability(true, true), pads::GyroOutputCapability::RelativeOnly);
        assert!(!supported(config()));
    }

    #[test]
    fn m28c_guide_qam_rearm_rapid_activation_and_route_switch_stay_neutral_and_drift_free() {
        let t = ticket();
        let base = Instant::now();
        let cfg = config();
        let old_bias = pads::gyro::GyroBias { calibrated: true, offset_deg_s: [0., -20., 0.] };
        let expected = |cfg: GyroConfig, bias: pads::gyro::GyroBias| {
            let pads::gyro::GyroOutput::RightStick { x, y } =
                pads::gyro::GyroProcessor::with_bias(cfg, bias, true).step(
                    [0., -90., 0.],
                    GyroTriggerState { button_hold: true, ..Default::default() },
                    0.0,
                )
            else { panic!("right-stick projection"); };
            [(x * 32767.).round() as i16, (y * 32767.).round() as i16]
        };
        let with_old_bias = expected(cfg, old_bias);
        let mut c = OwnedAnalogConsumer::new_fixture(t.clone(), cfg, old_bias, base).unwrap();
        assert_eq!(frame(&mut c, &t, base, 1, [0, 0], true), [0, 0]);
        assert_eq!(frame(&mut c, &t, base, 2, [0, 0], true), with_old_bias);

        // Rapid activation taps: unactivated stays silent and each tap restarts neutrally.
        assert_eq!(frame(&mut c, &t, base, 3, [0, 0], false), [0, 0]);
        assert_eq!(frame(&mut c, &t, base, 4, [0, 0], true), [0, 0]);
        assert_eq!(frame(&mut c, &t, base, 5, [0, 0], false), [0, 0]);
        assert_eq!(frame(&mut c, &t, base, 6, [0, 0], true), [0, 0]);
        assert_eq!(frame(&mut c, &t, base, 7, [0, 0], true), with_old_bias);

        // Guide/QAM opens: foreground drops and permanently revokes the old consumer.
        assert_eq!(
            c.consume_frame(None, axes(&t, base + Duration::from_millis(8), [0, 0]),
                Some(report(&t, base, 8, true)), base + Duration::from_millis(8)),
            Some([0, 0]),
        );
        assert_eq!(frame(&mut c, &t, base, 9, [0, 0], true), [0, 0]);

        // Returning from Guide/QAM binds a new foreground epoch/arm with fresh bias and sensitivity.
        let mut resumed_ticket = t.clone();
        resumed_ticket.foreground_epoch += 1;
        resumed_ticket.arm_generation += 1;
        let resumed_cfg = GyroConfig { sensitivity: 1.5, ..cfg };
        let fresh_bias = pads::gyro::GyroBias::default();
        let without_old_drift = expected(resumed_cfg, fresh_bias);
        assert_ne!(without_old_drift, with_old_bias);
        let return_at = base + Duration::from_millis(10);
        let mut resumed =
            OwnedAnalogConsumer::new_fixture(resumed_ticket.clone(), resumed_cfg, fresh_bias, return_at).unwrap();
        assert_eq!(frame(&mut resumed, &resumed_ticket, return_at, 1, [0, 0], true), [0, 0]);
        assert_eq!(frame(&mut resumed, &resumed_ticket, return_at, 2, [0, 0], true), without_old_drift);

        // Switching device or foreground game immediately silences and revokes the active route.
        for switch in [0u8, 1, 2] {
            let mut switched = resumed_ticket.clone();
            match switch {
                0 => switched.reader_generation += 1,
                1 => switched.launch.2 += 1,
                2 => switched.launch.3 += 1,
                _ => unreachable!(),
            }
            let mut active =
                OwnedAnalogConsumer::new_fixture(resumed_ticket.clone(), resumed_cfg, fresh_bias, return_at).unwrap();
            assert_eq!(frame(&mut active, &resumed_ticket, return_at, 1, [0, 0], true), [0, 0]);
            assert_eq!(frame(&mut active, &resumed_ticket, return_at, 2, [0, 0], true), without_old_drift);
            assert_eq!(
                active.consume_frame(Some(&switched), axes(&resumed_ticket, return_at + Duration::from_millis(3), [0, 0]),
                    Some(report(&resumed_ticket, return_at, 3, true)), return_at + Duration::from_millis(3)),
                Some([0, 0]),
                "route switch {switch}",
            );
            assert_eq!(frame(&mut active, &resumed_ticket, return_at, 4, [0, 0], true), [0, 0]);
        }
    }
}

fn button(mask: u16) -> Option<u8> {
    // InputPlumber v0.83.0 steam_deck/hid_report.rs byte 8, msb0.
    Some(match mask {
        0x1000 => 0x80,
        0x4000 => 0x40,
        0x2000 => 0x20,
        0x8000 => 0x10,
        0x0100 => 0x08,
        0x0200 => 0x04,
        _ => return None,
    })
}

// Reduce only the explicitly selected channel to a gate. Do not keep
// button bits, trigger values or parse any other input.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn gate(c: GyroConfig, bytes: &[u8]) -> Option<GyroTriggerState> {
    if bytes.len() != 64 || bytes[..4] != [1, 0, 9, 64] || !supported(c) {
        return None;
    }
    let mut t = GyroTriggerState::default();
    match c.activation {
        GyroActivation::AlwaysOn => {}
        GyroActivation::ButtonHold | GyroActivation::ButtonNotHeld => {
            t.button_hold = bytes[8] & button(c.activation_button_mask)? != 0;
            t.observed_button_mask = c.activation_button_mask;
        }
        GyroActivation::LeftTriggerPull | GyroActivation::RightTriggerPull => {
            let left = c.activation == GyroActivation::LeftTriggerPull;
            let i = if left { 44 } else { 46 };
            let raw = u16::from_le_bytes([bytes[i], bytes[i + 1]]);
            if raw > 32767 {
                return None;
            }
            let pressed = if f32::from(raw) / 32767. >= c.trigger_threshold {
                1.
            } else {
                0.
            };
            if left {
                t.left_trigger = pressed;
            } else {
                t.right_trigger = pressed;
            }
        }
        _ => return None,
    }
    Some(t)
}

fn retire(arm: &mut Option<Arm>) {
    retire_output(arm, output());
}

fn retire_output(arm: &mut Option<Arm>, output: &Mutex<pads::GyroOutputState>) {
    if arm.take().is_some()
        && let Ok(mut out) = output.lock()
    {
        out.clear();
        out.endpoint = None;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ArmTune {
    Replace,
    Unchanged,
    CalibrationOwnsArm,
}

fn arm_tune(current: Option<&Arm>, generation: u64, key: Key, config: GyroConfig) -> ArmTune {
    let Some(current) = current.filter(|arm| arm.selection.matches(generation, key)) else {
        // Never migrate a calibration across a different owner/connection.
        return ArmTune::Replace;
    };
    if current.selection.config == config {
        return ArmTune::Unchanged;
    }
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    if !matches!(current.bias.state(), BiasState::Idle) {
        // The old explicit calibration owns this arm until Inspect expires it
        // or the user deliberately cancels/clears it. No re-arm or deadline
        // renewal is performed by a numerical setting.
        return ArmTune::CalibrationOwnsArm;
    }
    ArmTune::Replace
}

#[cfg(test)]
#[test]
fn w52_game_tuning_cannot_replace_or_extend_the_exact_pending_arm() {
    use std::time::Duration;
    let now = Instant::now();
    let cfg = GyroConfig::default();
    let mut next = cfg;
    next.sensitivity = cfg.sensitivity + 0.25;
    let key = (1, 2, 3, 4);
    let mut arm = Arm {
        selection: Selection { key, generation: 5, config: cfg },
        live: None, target: None, source_revision: 1, bias: GameBias::default(),
    };
    assert_eq!(arm_tune(Some(&arm), 5, key, next), ArmTune::Replace);
    assert_eq!(arm.bias.control(BiasAction::Start, None, now), BiasState::Waiting);
    assert_eq!(arm_tune(Some(&arm), 5, key, next), ArmTune::CalibrationOwnsArm);
    assert_eq!(arm_tune(Some(&arm), 5, key, cfg), ArmTune::Unchanged);
    assert_eq!(arm.selection.config, cfg);
    let GameBias::Waiting { until, .. } = &arm.bias else { panic!("original request preserved"); };
    assert_eq!(*until, now + Duration::from_secs(15));
    assert_eq!(arm_tune(Some(&arm), 6, key, next), ArmTune::Replace,
        "a new source never borrows the old request");
    arm.bias.reconcile(Some(10), now + Duration::from_secs(14), true);
    assert!(matches!(&arm.bias, GameBias::Bound { until, .. } if *until == now + Duration::from_secs(15)));
    assert_eq!(arm_tune(Some(&arm), 5, key, next), ArmTune::CalibrationOwnsArm);
    arm.bias.report(true, now + Duration::from_secs(15)); // isolate the deadline from the report-age guard
    arm.bias.reconcile(Some(10), now + Duration::from_secs(15), false);
    assert_eq!(arm_tune(Some(&arm), 5, key, next), ArmTune::Replace, "original deadline not renewed");
    arm.bias.control(BiasAction::Start, None, now + Duration::from_secs(30));
    assert_eq!(arm.bias.control(BiasAction::Cancel, None, now + Duration::from_secs(31)), BiasState::Idle);
    assert_eq!(arm_tune(Some(&arm), 5, key, next), ArmTune::Replace, "explicit cancel restores editing");
}

/// Explicit, non-persistent selection. No game report is processed until
/// the launcher separately grants a current target-bound foreground lease.
pub fn odin_gyro_game_enable(generation: u64, key: Key, config: GyroConfig) -> bool {
    let Ok(mut arm) = ARMED.lock() else {
        return false;
    };
    if !supported(config) || !odin_gyro_game_available(generation, key) {
        return false;
    }
    // Check the actual arm while the same lock protects retirement. A UI
    // Inspect can race a new Start, so a painter-side check is not enough.
    match arm_tune(arm.as_ref(), generation, key, config) {
        ArmTune::CalibrationOwnsArm => return false,
        ArmTune::Unchanged => return true,
        ArmTune::Replace => {}
    }
    retire(&mut arm);
    *arm = Some(Arm {
        selection: Selection {
            generation,
            key,
            config,
        },
        live: None,
        target: None,
        source_revision: 1,
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        bias: GameBias::default(),
    });
    true
}

pub fn odin_gyro_game_enabled(generation: u64, key: Key) -> Option<GyroConfig> {
    let arm = ARMED.lock().ok()?;
    let s = arm.as_ref()?.selection;
    s.config_for(generation, key, odin_gyro_game_available)
}

/// Explicit session-only game bias, independent of the activity-test meter.
/// Start may arm one short pending request on this exact enabled reader;
/// only the real foreground worker can bind it and consume raw reports.
pub fn odin_gyro_game_calibration(
    generation: u64,
    key: (u64, u64, model::AppId, u64),
    action: BiasAction,
) -> Option<BiasState> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let mut guard = ARMED.lock().ok()?;
        let arm = guard.as_mut()?;
        if !arm.selection.matches(generation, key) {
            return None; // A stale UI must not cancel a new owner's request.
        }
        let mut out = output().lock().ok()?;
        if !odin_gyro_game_available(generation, key)
            || GRAVITY.load(Ordering::Acquire) != generation
            || pads::inspection::active()
        {
            arm.bias = GameBias::Idle;
            arm.source_revision = if arm.source_revision != 0 { arm.source_revision.checked_add(1).unwrap_or(0) } else { 0 };
            out.cancel_pending_relative();
            return None;
        }
        let now = Instant::now();
        let epoch = live_target_epoch(arm, &out, now);
        let before = arm.bias.state();
        let state = arm.bias.control(action, epoch, now);
        if before != state || matches!(action, BiasAction::Cancel | BiasAction::Clear) {
            arm.source_revision = if arm.source_revision != 0 { arm.source_revision.checked_add(1).unwrap_or(0) } else { 0 };
            // An explicit Cancel/Clear also invalidates an in-flight motion
            // request when its numerical bias was already unchanged.
            // Expiry/foreground loss seen during Inspect is fail-closed too.
            out.cancel_pending_relative();
            if epoch.is_some() {
                out.receipt = pads::GyroOutputReceipt::Idle;
            } else {
                out.clear();
            }
        }
        Some(state)
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        let _ = (generation, key, action);
        None
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn live_target_epoch(arm: &Arm, out: &pads::GyroOutputState, now: Instant) -> Option<u64> {
    let s = arm.selection;
    let t = out.target.as_ref()?;
    let (endpoint, observed) = out.endpoint.as_ref()?;
    (t.epoch != 0 && t.expires > now && t.session == s.key.3 && t.app == s.key.2
        && now.checked_duration_since(*observed)
            .is_some_and(|age| age < std::time::Duration::from_millis(100))
        && t.device == s.generation as u32 && endpoint.app == t.app
        && endpoint.device_generation == t.device && endpoint.id == t.id
        && t.relative.is_some() && arm.target.is_some()
        && arm.live.as_ref().is_some_and(|live| live()))
        .then_some(t.epoch)
}

/// Source readout is valid only while the *actual* current game drain's
/// original grant and arm still exist. This is not an analog permission or
/// a new foreground ticket. Try-lock so a competing reader fails closed.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn with_current_same_report_scope<T>(
    ticket: &OwnedAnalogTicket,
    take: impl FnOnce(super::target_identity::GameReportScope, Instant) -> Option<T>,
) -> Option<T> {
    // The independently bound native consumer owns the analog arm. The
    // source arm below only qualifies packet data; it never grants output.
    let guard = ARMED.try_lock().ok()?;
    let out = output().try_lock().ok()?;
    let arm = guard.as_ref()?;
    let target = arm.target.as_ref()?;
    if !arm.selection.matches(ticket.reader_generation, ticket.launch)
        || target.0.as_str() != ticket.compositor_instance || target.1 != ticket.surface || target.2 != ticket.seat
        || !supported(arm.selection.config) || arm.source_revision == 0 || arm.bias.sampling() {
        return None;
    }
    super::analog_consumer::on_same_grant(|| {
        if pads::inspection::active() || !odin_gyro_game_available(ticket.reader_generation, ticket.launch) {
            return None;
        }
        live_target_epoch(arm, &out, Instant::now())
    }, |epoch| {
        let scope = super::target_identity::GameReportScope { launch: ticket.launch,
            reader_generation: ticket.reader_generation, source_grant_epoch: epoch,
            source_revision: arm.source_revision, config: arm.selection.config };
        take(scope, Instant::now())
    })
}

pub fn odin_gyro_game_disable() {
    if let Ok(mut arm) = ARMED.lock() {
        retire(&mut arm);
    }
}

/// Called by the existing game observer only after it verifies a live target.
pub fn odin_gyro_game_endpoint(key: Key) -> Option<pads::GyroInputEndpoint> {
    let mut arm = ARMED.lock().ok()?;
    let s = arm.as_ref()?.selection;
    if s.key != key || !supported(s.config) || !odin_gyro_game_available(s.generation, key) {
        retire(&mut arm);
        return None;
    }
    let device = u32::try_from(s.generation).ok()?;
    let id = format!("odin-deck-motion:{}", s.generation);
    let mut out = output().lock().ok()?;
    out.observe(key.2, device, &id, true);
    out.endpoint.as_ref().map(|(e, _)| e.clone())
}

// The unpaired raw reader never adopts a native SDL layer/output identity,
// even when both counters happen to have the same numeric generation.
fn exact_managed_endpoint(s: Selection, key: Key, device: &pads::GyroInputEndpoint) -> bool {
    key == s.key && s.generation != 0 && s.generation == u64::from(device.device_generation)
        && device.app == key.2 && device.id == format!("odin-deck-motion:{}", s.generation)
}
#[cfg(test)]
#[test]
fn w52_managed_gyro_does_not_borrow_a_layered_sdl_output() {
    let key = (1, 2, 42, 3);
    let s = Selection { key, generation: 7, config: GyroConfig::default() };
    let mut endpoint = pads::GyroInputEndpoint { app: 42, device_generation: 7, id: "sdl-11-7".into() };
    assert!(!exact_managed_endpoint(s, key, &endpoint));
    endpoint.id = "odin-deck-motion:7".into();
    assert!(exact_managed_endpoint(s, key, &endpoint));
    assert!(!exact_managed_endpoint(s, (1, 2, 42, 4), &endpoint));
    endpoint.app = 43;
    assert!(!exact_managed_endpoint(s, key, &endpoint));
}

fn same_target(
    current: Option<&(String, u32, u32)>,
    (instance, surface, seat): (&str, u32, u32),
) -> bool {
    !instance.is_empty()
        && surface != 0
        && seat != 0
        && current.is_none_or(|(i, s, t)| i == instance && *s == surface && *t == seat)
}

// Synthetic compositor stamps use the isolated launch key's login=2, launch=4.
// Game titles are deliberately absent: two windows may share one title.
#[cfg(test)]
mod reassign_fixture {
    pub(super) const OLD: &str = "0000000000000002-0000000000000004-0000000c-0000000000000050";
    pub(super) const REPLACEMENTS: [(&str, u32, u32); 3] = [
        ("0000000000000002-0000000000000004-0000000d-0000000000000050", 10, 11), // PID
        ("0000000000000002-0000000000000004-0000000c-0000000000000051", 10, 11), // PID reuse
        (OLD, 12, 11), // window only
    ];
}

// Identity is rechecked on every compositor reattachment. Keep retirement of
// the arm and its outstanding relative request at the same decision point.
fn arm_for_target<'a>(
    arm: &'a mut Option<Arm>, target: (&str, u32, u32), output: &Mutex<pads::GyroOutputState>,
) -> Option<&'a mut Arm> {
    if !same_target(arm.as_ref()?.target.as_ref(), target) {
        retire_output(arm, output);
        return None;
    }
    arm.as_mut()
}

fn authorized_arm_for_target<'a>(
    arm: &'a mut Option<Arm>, output: &Mutex<pads::GyroOutputState>,
    key: Key, device: &pads::GyroInputEndpoint, target: (&str, u32, u32),
    available: impl FnOnce(u64, Key) -> bool, live: impl FnOnce() -> bool,
) -> Option<&'a mut Arm> {
    let s = arm.as_ref()?.selection;
    // A stale request is not authority to revoke a newer arm. In particular
    // the observer's live gate can close after its preceding focus check.
    // Check the exact claim before treating a different target as a verified
    // replacement. A verified replacement still retires the old arm.
    if !exact_managed_endpoint(s, key, device)
        || !supported(s.config)
        || !available(s.generation, key)
        || !live()
    {
        return None;
    }
    arm_for_target(arm, target, output)
}

#[cfg(test)]
#[test]
fn m57c_retired_game_or_covered_claim_cannot_retire_new_arm() {
    use std::sync::{atomic::AtomicBool, mpsc};
    use std::time::Duration;
    let now = Instant::now();
    let old_key = (1, 2, 42, 10);
    // Same AppID re-launch and distinct App B use different exact keys.
    for key in [(1, 2, 42, 11), (1, 2, 43, 12)] {
        let config = GyroConfig { behavior: GyroBehavior::AsMouse,
            activation: GyroActivation::RightTriggerPull, sensitivity: 2.5, ..Default::default() };
        let old = Selection { key: old_key, generation: 7,
            config: GyroConfig { activation: GyroActivation::LeftTriggerPull, sensitivity: 1.25, ..config } };
        let s = Selection { key, generation: 7, config };
        assert!(old.config_for(7, key, |_, _| true).is_none());
        let current_target = ("new-launch", 20, 21);
        let old_target = ("old-launch", 10, 11);
        let endpoint = pads::GyroInputEndpoint { app: key.2, device_generation: 7,
            id: "odin-deck-motion:7".into() };
        let stale_endpoint = pads::GyroInputEndpoint { app: old_key.2, ..endpoint.clone() };
        let local = Mutex::new(pads::GyroOutputState::default());
        let mut arm = Some(Arm { selection: s, live: Some(Arc::new(|| true)),
            target: Some((current_target.0.into(), current_target.1, current_target.2)),
            source_revision: 1, bias: GameBias::default() });
        let gate = Arc::new(AtomicBool::new(true));
        let (ack, proof) = mpsc::channel();
        {
            let mut out = local.lock().unwrap();
            out.observe(key.2, 7, &endpoint.id, true);
            out.target = Some(pads::GyroOutputTarget { epoch: 12, session: key.3,
                app: key.2, device: 7, id: endpoint.id.clone(),
                expires: now + Duration::from_secs(5), relative: Some(Arc::new(|_, _, _| panic!("authorization must not emit motion"))) });
            out.pending_relative = Some(pads::GyroRelativePending::new(
                now + Duration::from_secs(5), proof, gate.clone()));
        }

        // A delayed authorization from A is not a current target witness.
        // A closed overlay/foreground gate with an otherwise current key
        // is equally unable to replace the live arm. Neither may spend its
        // pending request or mutate the new configuration.
        assert!(authorized_arm_for_target(&mut arm, &local, old_key, &stale_endpoint,
            old_target, |_, _| true, || true).is_none());
        assert!(arm.is_some(), "stale launch cannot retire the current arm");
        assert!(authorized_arm_for_target(&mut arm, &local, key, &endpoint,
            old_target, |_, _| true, || false).is_none());
        assert!(arm.is_some(), "revoked observer cannot retire the current arm");
        let wrong_device = pads::GyroInputEndpoint { id: "foreign-source".into(), ..endpoint.clone() };
        assert!(authorized_arm_for_target(&mut arm, &local, key, &wrong_device,
            old_target, |_, _| true, || true).is_none());
        assert!(authorized_arm_for_target(&mut arm, &local, key, &endpoint,
            old_target, |_, _| false, || true).is_none());
        assert_eq!(arm.as_ref().unwrap().selection.config_for(7, key, |_, _| true), Some(config));
        assert!(arm.as_ref().unwrap().selection.config_for(7, old_key, |_, _| true).is_none());
        assert!(gate.load(Ordering::Acquire));
        assert!(local.lock().unwrap().pending_relative.is_some());

        // A live same-target observation remains valid. A live exact
        // replacement must still revoke the prior selection and ACK.
        assert!(authorized_arm_for_target(&mut arm, &local, key, &endpoint,
            current_target, |_, _| true, || true).is_some());
        assert!(authorized_arm_for_target(&mut arm, &local, key, &endpoint,
            ("verified-other-window", 22, 21), |_, _| true, || true).is_none());
        assert!(arm.is_none() && !gate.load(Ordering::Acquire));
        assert!(ack.send(Some(now)).is_err());
        assert_eq!(local.lock().unwrap().readback(12, now), Default::default());

        // Only fresh explicit selection can restore the same exact key
        // under this independently verified replacement; old settings
        // and old in-flight mouse request are gone.
        arm = Some(Arm { selection: s, live: None, target: None,
            source_revision: 1, bias: GameBias::default() });
        assert!(authorized_arm_for_target(&mut arm, &local, key, &endpoint,
            ("verified-other-window", 22, 21), |_, _| true, || true).is_some());
        assert_eq!(arm.as_ref().unwrap().selection.config, config);
        assert!(local.lock().unwrap().pending_relative.is_none());
    }
}

pub fn authorize_odin_gyro_game(
    key: Key,
    device: &pads::GyroInputEndpoint,
    target: (&str, u32, u32),
    sink: pads::GyroTargetRelativeSink,
    live: Live,
) -> Option<pads::GyroForegroundLease> {
    let mut arm = ARMED.lock().ok()?;
    let arm = authorized_arm_for_target(&mut arm, output(), key, device, target,
        odin_gyro_game_available, || live())?;
    let lease = pads::authorize_gyro_output(
        output(),
        key.2,
        key.3,
        device.device_generation,
        &device.id,
        Some(sink),
    )?;
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    {
        let before = arm.bias.state();
        // A grant that comes and goes between two reader polls still counts.
        arm.bias.reconcile(Some(lease.epoch), Instant::now(), false);
        if arm.bias.state() != before {
            arm.source_revision = if arm.source_revision != 0 {
                arm.source_revision.checked_add(1).unwrap_or(0)
            } else {
                0
            };
        }
    }
    arm.target = Some((target.0.to_owned(), target.1, target.2));
    arm.live = Some(live);
    Some(lease)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn roster(generation: Option<u64>, has_gravity: bool) -> bool {
    ELIGIBLE.store(generation.unwrap_or(0), Ordering::Release);
    GRAVITY.store(generation.filter(|_| has_gravity).unwrap_or(0), Ordering::Release);
    let Ok(mut arm) = ARMED.lock() else {
        return false;
    };
    if let Some(s) = arm.as_ref().map(|a| a.selection) {
        if Some(s.generation) == generation && matches_reader(s.generation, s.key) {
            if !has_gravity && let Some(arm) = arm.as_mut()
                && !matches!(arm.bias.state(), BiasState::Idle)
            {
                arm.bias = GameBias::Idle;
                arm.source_revision = if arm.source_revision != 0 { arm.source_revision.checked_add(1).unwrap_or(0) } else { 0 };
                if let Ok(mut out) = output().lock() { out.cancel_pending_relative(); }
            }
            return true;
        }
        retire(&mut arm);
    }
    false
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn pause() {
    // Activity test takes the reader; even an unbound game request may not
    // silently follow that separate consent/measurement session.
    if let Ok(mut guard) = ARMED.lock() && let Some(arm) = guard.as_mut() {
        arm.bias = GameBias::Idle;
    }
    if let Ok(mut out) = output().lock() {
        out.clear();
        out.endpoint = None;
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) mod motion {
    use super::*;
    use crate::pads::gyro::{AimStream, MotionClock, TimedRate};
    use crate::pads::odin_gyro::evidence::{HostEvents, Reports};
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    use crate::pads::odin_gyro::target_identity::{GameReportScope, ReaderSource};
    use std::time::Duration;

    #[derive(Default)]
    pub(crate) struct Lane {
        epoch: Option<u64>,
        source_revision: Option<u64>,
        reports: Reports,
        events: HostEvents,
        aim: AimStream,
        scope: Option<(u64, u64, MotionClock)>,
        changed: Option<Instant>,
    }

    // This managed HID lane has a tighter motion budget than the generic pad.
    const MOTION_AGE: Duration = Duration::from_millis(20);

    impl Lane {
        fn consume(
            &mut self,
            s: Selection,
            out: &mut pads::GyroOutputState,
            now: Instant,
            trigger: Option<GyroTriggerState>,
            sample: Option<super::super::OdinGyroSample>,
        ) {
            // A non-relative mode cannot use this lease even if a caller
            // hands us a trigger or valid sample. Retire the exact old
            // relative ACK/request before touching the motion integrator.
            if !supported(s.config) {
                out.clear();
                out.endpoint = None;
                *self = Self::default();
                return;
            }
            let Some(t) = trigger.filter(|_| sample.is_none_or(|v| v.generation == s.generation))
            else {
                self.pause_motion(out);
                return;
            };
            let clock = MotionClock::OdinHost(s.generation);
            let raw = sample.filter(|v| {
                v.generation == s.generation
                    && v.host_event_ns != 0
                    && now
                        .checked_duration_since(v.received_at)
                        .is_some_and(|age| age < MOTION_AGE)
            });
            // A held/repeated rate is not a fresh observation. Retire the
            // old request before prepare_aim_scope can accept its late ACK.
            self.expire_motion(out, now);
            let Some(id) = out
                .endpoint
                .as_ref()
                .filter(|(e, _)| {
                    e.device_generation == s.generation as u32
                        && e.app == s.key.2
                        && out.target.as_ref().is_none_or(|t| t.session == s.key.3)
                })
                .map(|(e, _)| e.id.clone())
            else {
                out.clear();
                *self = Self::default();
                return;
            };
            let (target, current) = out.prepare_aim_scope(
                &mut self.aim,
                &mut self.scope,
                s.key.2,
                s.generation as u32,
                &id,
                true,
                Some(clock),
                raw.is_some(),
                Some(s.config),
                t,
            );
            if self.scope.is_none() {
                self.changed = None;
            } else if let Some(observation) = raw {
                self.changed = Some(observation.received_at);
            }
            let admitted =
                self.aim
                    .admit_scoped_live(self.scope.is_some(), current, raw.is_some(), t);
            let samples = raw.into_iter().map(|v| TimedRate {
                clock,
                ns: v.host_event_ns,
                degrees_per_second: v.degrees_per_second,
            });
            if !out.drive_relative(&mut self.aim, target.as_ref(), admitted, t, samples, None) {
                self.scope = None;
                self.changed = None;
            }
        }

        fn expire_motion(&mut self, out: &mut pads::GyroOutputState, now: Instant) {
            if self.changed.is_some_and(|observed| {
                now.checked_duration_since(observed)
                    .is_none_or(|age| age >= MOTION_AGE)
            }) {
                // No current sample owns a deferred move. Keep the foreground
                // lease and previously recorded history, not the old request,
                // fractional motion or activation for the returning input.
                self.pause_motion(out);
            }
        }

        fn settle_quiet(&mut self, out: &mut pads::GyroOutputState, now: Instant) {
            self.expire_motion(out, now);
            out.settle_relative(now, false);
        }

        // Bias changes are a control boundary, not another timed sample.
        // Suppress calibration output and reset the existing mouse anchor
        // before the next post-consent raw report may drive anything.
        fn apply_bias(
            &mut self, s: Selection, out: &mut pads::GyroOutputState, bias: pads::gyro::GyroBias,
        ) -> bool {
            if self.aim.configure(s.key.2, Some(s.config), bias) {
                self.pause_motion(out);
                return true;
            }
            false
        }

        fn pause_motion(&mut self, out: &mut pads::GyroOutputState) {
            out.cancel_pending_relative();
            if out.target.is_some() {
                // The prior write remains history, never a current ACK from
                // a calibration or transition that emitted no game motion.
                out.receipt = pads::GyroOutputReceipt::Idle;
            }
            self.aim.retire_live();
            self.scope = None;
            self.changed = None;
        }

        // New grant/reader resets everything as before. An explicit control
        // revision inside that same grant can change and return to the same
        // numerical bias before the next poll; it still owns a boundary.
        // Retain the same-reader transport ordering while retiring its motion.
        fn reconcile_source_boundary(
            &mut self, s: Selection, out: &mut pads::GyroOutputState,
            bias: pads::gyro::GyroBias, epoch: u64, revision: u64,
        ) -> bool {
            if self.epoch != Some(epoch) {
                *self = Self::default();
                self.epoch = Some(epoch);
                self.source_revision = Some(revision);
                self.apply_bias(s, out, bias);
                return true;
            }
            if self.source_revision != Some(revision) {
                self.source_revision = Some(revision);
                self.pause_motion(out);
                self.events.discard_game_boundary(&mut self.reports);
                self.apply_bias(s, out, bias);
                return true;
            }
            false
        }

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        pub(crate) fn poll(
            &mut self,
            generation: u64,
            has_gravity: bool,
            file: &mut std::fs::File,
            source: Option<&Arc<ReaderSource>>, owner_expires: Instant,
            current: impl Fn() -> bool,
        ) -> Option<Option<(super::super::OdinGyroStatus, Instant)>> {
            use std::os::fd::AsRawFd;
            self.events.discard_same_report();
            let mut guard = ARMED.lock().ok()?;
            let mut out = output().lock().ok()?;
            let Some(arm) = guard.as_mut().filter(|a| a.selection.generation == generation) else {
                if self.epoch.is_some() { *self = Self::default(); }
                return Some(None);
            };
            let s = arm.selection;
            let valid = || current()
                && !pads::inspection::active()
                && supported(s.config)
                && odin_gyro_game_available(generation, s.key);
            let source_live = valid();
            let epoch = if source_live { live_target_epoch(arm, &out, Instant::now()) } else { None };
            if !source_live || !has_gravity || GRAVITY.load(Ordering::Acquire) != generation {
                // Existing relative route can still run without accelerometer,
                // but it has no game bias. Loss of the reader/owner cancels all.
                arm.bias = GameBias::Idle;
            } else {
                arm.bias.reconcile(epoch, Instant::now(), true);
            }
            let Some(epoch) = epoch else {
                if self.epoch.is_some() { *self = Self::default(); }
                out.clear();
                return Some(None);
            };
            if arm.source_revision == 0 {
                // Exhausted source revision cannot regain motion authority.
                arm.bias = GameBias::Idle;
                out.clear();
                *self = Self::default();
                return Some(None);
            }
            if self.reconcile_source_boundary(s, &mut out, arm.bias.bias(), epoch, arm.source_revision) {
                // The initial queue, including a same-grant calibration or
                // control change, is only a transport drain, never output.
                let result = self.reports.drain(file, Instant::now());
                self.events.discard_game_boundary(&mut self.reports);
                return result.map(Some);
            }

            let mut fd = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            let start = Instant::now();
            let n = unsafe { libc::poll(&mut fd, 1, 0) }; // borrowed descriptor, no wait
            if n == 0 {
                self.reports.quiet(start);
                // An applied bias cannot outlive a missing actual reader report.
                arm.bias.reconcile(Some(epoch), start, false);
                self.apply_bias(s, &mut out, arm.bias.bias());
                if arm.bias.sampling() { self.pause_motion(&mut out); }
                self.settle_quiet(&mut out, start);
                return Some(Some(self.reports.status(start)));
            }
            if n != 1 || fd.revents != libc::POLLIN { return None; }

            let ready = Instant::now();
            let ns = pads::platform::motion_monotonic_ns()?;
            let sampling = arm.bias.sampling();
            let status = self.reports.drain_game_calibrating(file, ready, s.config, sampling)?;
            let now = Instant::now();
            // Never feed a stationary estimator if the foreground/reader
            // changed during the actual drain. The identical raw rate and
            // accelerometer coordinates are already checked by HostEvents.
            if !valid() || live_target_epoch(arm, &out, now) != Some(epoch) {
                arm.bias = GameBias::Idle;
                out.clear();
                *self = Self::default();
                return Some(None);
            }
            arm.bias.reconcile(Some(epoch), now, false);
            if !arm.bias.observe_reports(
                &mut self.events, &mut self.reports, generation, ready, ns, now,
            ) { return None; }
            let sample = self.events.take(generation, now);
            let same_report = self.events.take_same_report(generation, now);
            let trigger = self.reports.game_trigger.take();

            if !valid() || live_target_epoch(arm, &out, Instant::now()) != Some(epoch) {
                arm.bias = GameBias::Idle;
                out.clear();
                *self = Self::default();
                return Some(None);
            }
            let changed = self.apply_bias(s, &mut out, arm.bias.bias());
            if sampling || arm.bias.sampling() || changed {
                // The real exact single raw report can refresh only the
                // original sampled endpoint. No foreground lease or write
                // proof is minted while calibration motion is suppressed.
                if self.reports.single_source() {
                    let id = out.target.as_ref()?.id.clone();
                    out.observe(s.key.2, generation as u32, &id, true);
                }
                // Do not use the completion packet or an old held activation.
                self.pause_motion(&mut out);
                return Some(Some(status));
            }
            self.consume(s, &mut out, now, trigger, sample);
            // Relative input's existing ACK and same-target checks still own
            // all writes. A failed output fence also revokes the game bias.
            // Reuse that very same final observation for the data source;
            // never perform an extra native validity/sysfs query per report.
            let source_live = valid();
            let publish_at = Instant::now();
            if !source_live || live_target_epoch(arm, &out, publish_at) != Some(epoch) {
                arm.bias = GameBias::Idle;
                out.clear();
                *self = Self::default();
                return Some(None);
            }
            // Actual same-report source publication. The existing relative
            // path above is unchanged and remains the only granted output.
            // The source packet cannot outlive the original game/reader
            // lease, and is cleared at every Reader poll including quiet,
            // activity test, loss of focus, bias change or invalid drain.
            if let (Some(source), Some(report)) = (source, same_report)
                && let Some(target) = out.target.as_ref()
            {
                source.publish_game_report(GameReportScope {
                    launch: s.key, reader_generation: generation, source_grant_epoch: epoch,
                    config: s.config, source_revision: arm.source_revision,
                }, report, owner_expires.min(target.expires), publish_at);
            }
            Some(Some(status))
        }
    }
    #[cfg(test)]
    pub(in crate::pads::odin_gyro) mod checks {
        use super::*;
        use crate::pads::OdinGyroSample;
        use std::sync::{atomic::AtomicBool, mpsc};

        fn config() -> GyroConfig {
            GyroConfig {
                behavior: GyroBehavior::AsMouse,
                activation: GyroActivation::ButtonHold,
                activation_button_mask: 0x1000,
                sensitivity: 2.,
                deadzone_deg_s: 5.,
                mouse_counts_per_deg: 3.,
                ..Default::default()
            }
        }
        fn packet() -> [u8; 64] {
            let mut p = [0; 64];
            p[..4].copy_from_slice(&[1, 0, 9, 64]);
            p
        }

        pub(in crate::pads::odin_gyro) fn check_gate() {
            let mut p = packet();
            let mut c = config();
            for (button, bit) in [
                (0x1000, 128),
                (0x2000, 32),
                (0x4000, 64),
                (0x8000, 16),
                (0x0100, 8),
                (0x0200, 4),
            ] {
                c.activation_button_mask = button;
                p[8] = bit;
                assert!(c.activation_active(gate(c, &p).unwrap()));
                p[8] = !bit;
                assert!(!c.activation_active(gate(c, &p).unwrap()));
                let inverse = GyroConfig { activation: GyroActivation::ButtonNotHeld, ..c };
                assert!(inverse.activation_active(gate(inverse, &p).unwrap()));
                p[8] = bit;
                assert!(!inverse.activation_active(gate(inverse, &p).unwrap()));
                assert!(!inverse.activation_active(GyroTriggerState::default()));
                assert!(gate(inverse,&p[..63]).is_none());
            }
            c.activation_button_mask = 0x3000;
            assert!(gate(c, &p).is_none());
            c = config();
            for mode in [GyroActivation::StickTouch, GyroActivation::BackPaddle] {
                c.activation = mode;
                assert!(gate(c, &p).is_none());
            }
            c.activation = GyroActivation::LeftTriggerPull;
            c.trigger_threshold = 0.5;
            p[44..46].copy_from_slice(&16383u16.to_le_bytes());
            p[46..48].copy_from_slice(&16384u16.to_le_bytes());
            assert!(!c.activation_active(gate(c, &p).unwrap()));
            c.activation = GyroActivation::RightTriggerPull;
            assert!(c.activation_active(gate(c, &p).unwrap()));
            p[47] = 128;
            assert!(gate(c, &p).is_none());
            c.activation = GyroActivation::AlwaysOn;
            assert!(gate(c, &p[..63]).is_none());
            c.behavior = GyroBehavior::AsRightStick;
            assert!(!supported(c));
        }

        pub(in crate::pads::odin_gyro) fn check_bias_scope() {
            let s = Selection { generation: 7, key: (1, 2, 3, 4), config: config() };
            assert!(s.matches(7, (1, 2, 3, 4)));
            for key in [(9, 2, 3, 4), (1, 9, 3, 4), (1, 2, 9, 4), (1, 2, 3, 9)] {
                assert!(!s.matches(7, key));
            }
            assert!(!s.matches(8, s.key));
            let mut lane = Lane::default();
            let mut out = pads::GyroOutputState::default();
            assert!(lane.apply_bias(s, &mut out, Default::default()));
            lane.scope = Some((1, 4, MotionClock::OdinHost(7)));
            lane.changed = Some(Instant::now());
            let bias = pads::gyro::GyroBias { offset_deg_s: [0.2, -0.3, 0.4], calibrated: true };
            assert!(lane.apply_bias(s, &mut out, bias));
            assert!(lane.scope.is_none() && lane.changed.is_none());
            assert!(!lane.apply_bias(s, &mut out, bias));
            lane.scope = Some((1, 4, MotionClock::OdinHost(7)));
            lane.changed = Some(Instant::now());
            assert!(lane.apply_bias(s, &mut out, Default::default()));
            assert!(lane.scope.is_none() && lane.changed.is_none(), "clear retires old motion anchor");
        }

        #[test]
        fn m46l_same_grant_control_pair_first_motion_must_be_neutral() {
            let base=Instant::now();
            let at=|ms|base+Duration::from_millis(ms);
            let s=Selection { generation:7,key:(1,2,3,4),config:config() };
            let mut lane=Lane::default();
            let mut out=pads::GyroOutputState::default();
            let (tx,rx)=mpsc::channel();
            out.observe(3,7,"fixture",true);
            out.target=Some(pads::GyroOutputTarget{
                epoch:1,session:4,app:3,device:7,id:"fixture".into(),
                expires:base+Duration::from_secs(5),
                relative:Some(Arc::new(move|x,y,layer|{
                    assert!(layer.is_none());
                    tx.send((x,y)).unwrap();
                    let (ack,proof)=mpsc::sync_channel(1);
                    let now=Instant::now();ack.send(Some(now)).unwrap();
                    Some(pads::GyroRelativePending::new(now+Duration::from_secs(5),proof,
                        Arc::new(AtomicBool::new(true))))
                }))
            });
            let mut bias=GameBias::default();
            assert!(lane.reconcile_source_boundary(s,&mut out,bias.bias(),1,1));
            let tick=|lane:&mut Lane,out:&mut pads::GyroOutputState,ms|{
                lane.consume(s,out,at(ms),Some(GyroTriggerState {
                    button_hold:true,..Default::default()
                }),Some(OdinGyroSample { generation:7,received_at:at(ms),
                    host_event_ns:ms*1_000_000,degrees_per_second:[0.,-105.,0.] }));
            };
            tick(&mut lane,&mut out,1);tick(&mut lane,&mut out,2);tick(&mut lane,&mut out,12);
            assert_eq!(rx.try_recv().unwrap(),(6,0));
            assert_eq!(bias.control(BiasAction::Start,Some(1),at(13)),BiasState::Waiting);
            assert_eq!(bias.control(BiasAction::Cancel,Some(1),at(14)),BiasState::Idle);
            assert_eq!(bias.bias(),pads::gyro::GyroBias::default());
            out.cancel_pending_relative();
            // Both controls happened before the reader poll. The grant and
            // numerical bias/config happen to equal the old ones.
            assert!(lane.reconcile_source_boundary(s,&mut out,bias.bias(),1,3));
            assert!(!lane.reconcile_source_boundary(s,&mut out,bias.bias(),1,3),"same revision is not a recurring reset");
            assert!(lane.scope.is_none() && lane.changed.is_none());
            tick(&mut lane,&mut out,22);
            assert!(rx.try_recv().is_err(),"first held sample after control boundary emitted stale relative delta");
            tick(&mut lane,&mut out,23);
            assert!(rx.try_recv().is_err(),"scope/timestamp acquisition must remain neutral");
            tick(&mut lane,&mut out,33);
            assert_eq!(rx.try_recv().unwrap(),(6,0));
        }

        #[test]
        fn m46l_same_grant_revision_retires_pending_relative_ack() {
            let base=Instant::now();
            let at=|ms|base+Duration::from_millis(ms);
            let s=Selection{generation:7,key:(1,2,3,4),config:config()};
            let mut lane=Lane::default();
            let mut out=pads::GyroOutputState::default();
            let (sent,received)=mpsc::channel();
            out.observe(3,7,"fixture",true);
            out.target=Some(pads::GyroOutputTarget {
                epoch:1,session:4,app:3,device:7,id:"fixture".into(),expires:base+Duration::from_secs(5),
                relative:Some(Arc::new(move |x,y,layer|{
                    assert!(layer.is_none());
                    let gate=Arc::new(AtomicBool::new(true));
                    let (ack,proof)=mpsc::sync_channel(1);
                    sent.send(((x,y),gate.clone(),ack)).unwrap();
                    Some(pads::GyroRelativePending::new(base+Duration::from_secs(5),proof,gate))
                }))
            });
            assert!(lane.reconcile_source_boundary(s,&mut out,Default::default(),1,1));
            for ms in [1,2,12] {
                lane.consume(s,&mut out,at(ms),Some(GyroTriggerState{button_hold:true,..Default::default()}),
                    Some(OdinGyroSample{generation:7,received_at:at(ms),host_event_ns:ms*1_000_000,
                        degrees_per_second:[0.,-105.,0.]}));
            }
            let (motion,gate,ack)=received.try_recv().unwrap();
            assert_eq!(motion,(6,0));
            assert!(gate.load(Ordering::Acquire));
            assert!(out.pending_relative.is_some());
            assert!(lane.reconcile_source_boundary(s,&mut out,Default::default(),1,2));
            assert!(!gate.load(Ordering::Acquire));
            assert!(out.pending_relative.is_none() && out.last_write.is_none());
            assert!(out.target.is_some() && lane.scope.is_none() && lane.changed.is_none());
            let _=ack.send(Some(at(13)));
            lane.settle_quiet(&mut out,at(13));
            assert!(out.last_write.is_none());
            assert_eq!(out.receipt,pads::GyroOutputReceipt::Idle);
        }

        #[test]
        fn quiet_expiry_cancels_old_relative_request_before_ack_and_rearms_from_new_reports() {
            let base = Instant::now();
            let at = |ms| base + Duration::from_millis(ms);
            let s = Selection { config: config(), generation: 7, key: (1, 2, 3, 4) };
            let mut lane = Lane::default();
            lane.aim.configure(3, Some(s.config), Default::default());
            let mut out = pads::GyroOutputState::default();
            let (sent, received) = mpsc::channel();
            out.observe(3, 7, "held-gyro", true);
            out.target = Some(pads::GyroOutputTarget {
                epoch: 1, session: 4, app: 3, device: 7, id: "held-gyro".into(),
                expires: base + Duration::from_secs(5),
                relative: Some(Arc::new(move |x, y, layer| {
                    assert!(layer.is_none());
                    let gate = Arc::new(AtomicBool::new(true));
                    let (ack, proof) = mpsc::sync_channel(1);
                    sent.send(((x, y), gate.clone(), ack)).unwrap();
                    Some(pads::GyroRelativePending::new(base + Duration::from_secs(5), proof, gate))
                })),
            });
            let tick = |lane: &mut Lane, out: &mut pads::GyroOutputState, read_ms, poll_ms| {
                lane.consume(s, out, at(poll_ms),
                    Some(GyroTriggerState { button_hold: true, ..Default::default() }),
                    Some(OdinGyroSample { generation: 7, received_at: at(read_ms),
                        host_event_ns: read_ms * 1_000_000, degrees_per_second: [0., -105., 0.] }));
            };
            // Anchor, first timed event, then 10ms of active input. It took
            // another 5ms for the real packet to reach consume().
            tick(&mut lane, &mut out, 1, 1);
            tick(&mut lane, &mut out, 2, 2);
            tick(&mut lane, &mut out, 12, 17);
            let (motion, old_gate, old_ack) = received.try_recv().unwrap();
            assert_eq!(motion, (6, 0));
            lane.settle_quiet(&mut out, at(31));
            assert!(old_gate.load(Ordering::Acquire));
            // The queued proof must not become even a new historical write
            // once its observation has expired, although the grant still lives.
            old_ack.send(Some(at(32))).unwrap();
            lane.settle_quiet(&mut out, at(32));
            assert!(!old_gate.load(Ordering::Acquire));
            assert!(out.pending_relative.is_none() && out.last_write.is_none());
            assert_eq!(out.receipt, pads::GyroOutputReceipt::Idle);
            assert!(out.target.is_some() && lane.scope.is_none() && lane.changed.is_none());
            tick(&mut lane, &mut out, 33, 33);
            tick(&mut lane, &mut out, 35, 35);
            assert!(received.try_recv().is_err(), "reacquisition cannot use pre-gap dt");
            tick(&mut lane, &mut out, 45, 45);
            assert_eq!(received.try_recv().unwrap().0, (6, 0));
        }

        #[test]
        fn w52_managed_right_stick_cannot_consume_or_retain_a_relative_lease() {
            let now=Instant::now();
            let config=GyroConfig{behavior:GyroBehavior::AsRightStick,..config()};
            let s=Selection{config,generation:7,key:(1,2,3,4)};
            let mut lane=Lane::default();
            let mut out=pads::GyroOutputState::default();
            out.observe(3,7,"same-reader-fixture",true);
            out.target=Some(pads::GyroOutputTarget{epoch:1,session:4,app:3,device:7,
                id:"same-reader-fixture".into(),expires:now+Duration::from_secs(1),
                relative:Some(Arc::new(|_,_,_|panic!("no relative fallback for a stick request")))});
            let gate=Arc::new(AtomicBool::new(true));
            let (_ack,proof)=mpsc::sync_channel(1);
            out.pending_relative=Some(pads::GyroRelativePending::new(now+Duration::from_secs(1),proof,gate.clone()));
            lane.epoch=Some(1);
            lane.scope=Some((1,4,MotionClock::OdinHost(7)));
            lane.consume(s,&mut out,now,Some(GyroTriggerState::default()),Some(OdinGyroSample{
                generation:7,received_at:now,host_event_ns:10,degrees_per_second:[0.,-105.,0.]}));
            assert!(out.target.is_none() && out.endpoint.is_none() && out.pending_relative.is_none());
            assert!(!gate.load(Ordering::Acquire));
            assert_eq!(out.receipt,pads::GyroOutputReceipt::Unavailable);
            assert!(lane.epoch.is_none() && lane.scope.is_none());
        }

        #[test]
        fn m48b_reassigned_game_retires_old_relative_request_and_activation() {
            for target in reassign_fixture::REPLACEMENTS {
                // Same game title, owner, launch and reader. Only its actual
                // process instance or window changes at the next focus grant.
                let s = Selection { key: (1, 2, 42, 4), generation: 7, config: config() };
                let local = Mutex::new(pads::GyroOutputState::default());
                let mut arm = Some(Arm { selection: s, live: Some(Arc::new(|| true)),
                    target: Some((reassign_fixture::OLD.to_owned(), 10, 11)),
                    source_revision: 1, bias: Default::default() });
                let base = Instant::now();
                let mut lane = Lane::default();
                let (tx, rx) = mpsc::channel();
                let install = |epoch| {
                    let tx = tx.clone();
                    let mut out = local.lock().unwrap();
                    out.observe(42, 7, "odin-deck-motion:7", true);
                    out.target = Some(pads::GyroOutputTarget {
                        epoch, session: 4, app: 42, device: 7, id: "odin-deck-motion:7".into(),
                        expires: base + Duration::from_secs(10),
                        relative: Some(Arc::new(move |dx, dy, layer| {
                            assert!(layer.is_none());
                            let (ack, proof) = mpsc::channel();
                            let gate = Arc::new(AtomicBool::new(true));
                            tx.send((epoch, dx, dy, ack, gate.clone())).unwrap();
                            Some(pads::GyroRelativePending::new(base + Duration::from_secs(10), proof, gate))
                        })),
                    });
                };
                let tick = |lane: &mut Lane, i: u64, pressed| {
                    let at = base + Duration::from_millis(10 * i);
                    let mut p = packet();
                    if pressed { p[8] = 0x80; }
                    lane.consume(s, &mut local.lock().unwrap(), at, gate(s.config, &p),
                        Some(OdinGyroSample { generation: 7, received_at: at,
                            host_event_ns: 10_000_000 * i, degrees_per_second: [0., -105., 0.] }));
                };

                install(1);
                assert!(lane.reconcile_source_boundary(s, &mut local.lock().unwrap(), Default::default(), 1, 1));
                assert!(arm_for_target(&mut arm, (reassign_fixture::OLD, 10, 11), &local).is_some());
                for i in 1..=3 { tick(&mut lane, i, true); }
                let (epoch, dx, dy, late_ack, old_gate) = rx.try_recv().unwrap();
                assert_eq!(epoch, 1);
                assert_ne!((dx, dy), (0, 0));
                assert!(old_gate.load(Ordering::Acquire));
                assert!(arm_for_target(&mut arm, target, &local).is_none());
                assert!(arm.is_none() && !old_gate.load(Ordering::Acquire));
                assert!(late_ack.send(Some(base)).is_err());
                assert_eq!(local.lock().unwrap().readback(1, base), Default::default());
                tick(&mut lane, 4, true);
                assert!(arm_for_target(&mut arm, target, &local).is_none());
                assert!(rx.try_recv().is_err());

                // Separate new fixture grant. Reuse the same lane so leaking
                // the old activation/fraction would be visible immediately.
                arm = Some(Arm { selection: s, live: None, target: None,
                    source_revision: 2, bias: Default::default() });
                assert!(arm_for_target(&mut arm, target, &local).is_some());
                install(2);
                assert!(lane.reconcile_source_boundary(s, &mut local.lock().unwrap(), Default::default(), 2, 2));
                tick(&mut lane, 5, false);
                tick(&mut lane, 6, true);
                tick(&mut lane, 7, true);
                assert!(rx.try_recv().is_err(), "fresh press and first time anchor emit nothing");
                tick(&mut lane, 8, true);
                let (epoch, dx, dy, _, _) = rx.try_recv().unwrap();
                assert_eq!(epoch, 2);
                assert_ne!((dx, dy), (0, 0));
            }
        }

        pub(in crate::pads::odin_gyro) fn check_relative() {
            let bound = ("fixture".to_owned(), 7, 8);
            assert!(same_target(None, ("fixture", 7, 8)));
            assert!(same_target(Some(&bound), ("fixture", 7, 8)));
            for other in [("replaced", 7, 8), ("fixture", 9, 8), ("fixture", 7, 9)] {
                assert!(!same_target(Some(&bound), other));
            }
            let mut out = pads::GyroOutputState::default();
            let s = Selection {
                config: config(),
                generation: 7,
                key: (1, 2, 3, 4),
            };
            let mut lane = Lane::default();
            lane.aim.configure(3, Some(s.config), Default::default());
            let (tx, rx) = mpsc::channel();
            let sink = Arc::new(move |x: i32, y: i32, layer: Option<pads::GyroLayerWitness>| {
                assert!(layer.is_none());
                tx.send((x, y)).unwrap();
                let (ack, proof) = mpsc::sync_channel(1);
                let now = Instant::now();
                ack.send(Some(now)).unwrap();
                Some(pads::GyroRelativePending::new(
                    now + Duration::from_secs(2),
                    proof,
                    Arc::new(AtomicBool::new(true)),
                ))
            });
            let now = Instant::now();
            out.observe(3, 7, "fixture", true);
            out.target = Some(pads::GyroOutputTarget {
                epoch: 1,
                session: 4,
                app: 3,
                device: 7,
                id: "fixture".into(),
                expires: now + Duration::from_secs(10),
                relative: Some(sink),
            });
            let mut next = 0u64;
            let mut tick =
                |out: &mut pads::GyroOutputState, pressed: bool, generation: u64, y: f32| {
                    next += 1u64;
                    let at = now + Duration::from_millis(10 * next);
                    let sample = OdinGyroSample {
                        generation,
                        received_at: at,
                        host_event_ns: 10_000_000 * next,
                        degrees_per_second: [0., y, 0.],
                    };
                    let mut p = packet();
                    if pressed {
                        p[8] = 128;
                    }
                    lane.consume(s, out, at, gate(s.config, &p), Some(sample));
                };
            for _ in 0..4 {
                tick(&mut out, false, 7, -105.);
            }
            tick(&mut out, true, 7, -105.);
            tick(&mut out, true, 7, -105.);
            assert!(rx.try_recv().is_err());
            tick(&mut out, true, 7, -105.);
            assert_eq!(rx.try_recv().unwrap(), (6, 0)); // (105 - 5) * 2 * 3 * .01
            tick(&mut out, true, 7, -4.);
            tick(&mut out, false, 7, -105.);
            tick(&mut out, true, 7, -105.);
            tick(&mut out, true, 8, -105.);
            out.target.as_mut().unwrap().epoch = 2;
            tick(&mut out, true, 7, -105.);
            tick(&mut out, true, 7, -105.);
            out.clear();
            tick(&mut out, true, 7, -105.);
            assert!(rx.try_recv().is_err());
        }

        #[test]
        fn m28c_guide_qam_return_rapid_taps_and_session_switch_never_reuse_drift_or_jump() {
            let base = Instant::now();
            let mut step = 0u64;
            let (tx, rx) = mpsc::channel();
            let make_sink = || {
                let tx = tx.clone();
                Arc::new(move |x: i32, y: i32, layer: Option<pads::GyroLayerWitness>| {
                    assert!(layer.is_none());
                    tx.send((x, y)).unwrap();
                    let (ack, proof) = mpsc::sync_channel(1);
                    let now = Instant::now();
                    ack.send(Some(now)).unwrap();
                    Some(pads::GyroRelativePending::new(
                        now + Duration::from_secs(2),
                        proof,
                        Arc::new(AtomicBool::new(true)),
                    ))
                })
            };
            let cfg_l1 = GyroConfig {
                activation_button_mask: 0x0100,
                ..config()
            };
            let s1 = Selection { config: cfg_l1, generation: 7, key: (1, 2, 42, 10) };
            let old_bias = pads::gyro::GyroBias { calibrated: true, offset_deg_s: [0., -20., 0.] };
            let mut lane = Lane::default();
            let mut out = pads::GyroOutputState::default();
            out.observe(42, 7, "odin-deck-motion:7", true);
            out.target = Some(pads::GyroOutputTarget {
                epoch: 1, session: 10, app: 42, device: 7, id: "odin-deck-motion:7".into(),
                expires: base + Duration::from_secs(10), relative: Some(make_sink()),
            });
            assert!(lane.apply_bias(s1, &mut out, old_bias));

            let mut tick = |lane: &mut Lane, out: &mut pads::GyroOutputState,
                            sel: Selection, buttons: u8, generation: u64, y: f32| {
                step += 1;
                let at = base + Duration::from_millis(10 * step);
                let sample = OdinGyroSample {
                    generation, received_at: at, host_event_ns: 10_000_000 * step,
                    degrees_per_second: [0., y, 0.],
                };
                let mut p = packet();
                p[8] = buttons;
                lane.consume(sel, out, at, gate(sel.config, &p), Some(sample));
            };

            // Cold start under L1 (bit 0x08) with calibrated old_bias:
            // (125 - 20 - 5) * 2.0 * 3.0 * 0.01 = 6.
            tick(&mut lane, &mut out, s1, 0x08, 7, -125.);
            tick(&mut lane, &mut out, s1, 0x08, 7, -125.);
            assert!(rx.try_recv().is_err());
            tick(&mut lane, &mut out, s1, 0x08, 7, -125.);
            assert_eq!(rx.try_recv().unwrap(), (6, 0));

            // Rapid activation taps: release silences & clears scope/changed; single tap stays neutral.
            tick(&mut lane, &mut out, s1, 0x00, 7, -125.);
            assert!(lane.scope.is_none() && lane.changed.is_none());
            tick(&mut lane, &mut out, s1, 0x08, 7, -125.);
            tick(&mut lane, &mut out, s1, 0x00, 7, -125.);
            assert!(lane.scope.is_none() && lane.changed.is_none());
            tick(&mut lane, &mut out, s1, 0x08, 7, -125.);
            tick(&mut lane, &mut out, s1, 0x08, 7, -125.);
            assert!(rx.try_recv().is_err(), "taps must not integrate across inactive gaps");
            tick(&mut lane, &mut out, s1, 0x08, 7, -125.);
            assert_eq!(rx.try_recv().unwrap(), (6, 0));

            // Guide/QAM opens: foreground lease drops and bound game bias is cleared.
            let mut game_bias = GameBias::default();
            assert_eq!(game_bias.control(BiasAction::Start, None, base), BiasState::Waiting);
            game_bias.reconcile(Some(1), base, true);
            out.clear();
            game_bias.reconcile(None, base, false);
            assert_eq!(game_bias.state(), BiasState::Idle);
            assert!(!game_bias.bias().calibrated);
            tick(&mut lane, &mut out, s1, 0x08, 7, -125.);
            assert!(lane.scope.is_none() && lane.changed.is_none());
            assert!(rx.try_recv().is_err());

            // Return from Guide/QAM: new epoch, remapped activation R1 (0x0200 -> bit 0x04),
            // new sensitivity 2.5, and cleared bias (no old drift).
            let cfg_r1 = GyroConfig {
                activation_button_mask: 0x0200,
                sensitivity: 2.5,
                ..config()
            };
            let s2 = Selection { config: cfg_r1, generation: 7, key: (1, 2, 42, 10) };
            out.observe(42, 7, "odin-deck-motion:7", true);
            out.target = Some(pads::GyroOutputTarget {
                epoch: 2, session: 10, app: 42, device: 7, id: "odin-deck-motion:7".into(),
                expires: base + Duration::from_secs(10), relative: Some(make_sink()),
            });
            assert!(lane.apply_bias(s2, &mut out, game_bias.bias()));
            // Old activation button (L1, bit 0x08) must stay completely silent.
            tick(&mut lane, &mut out, s2, 0x08, 7, -125.);
            tick(&mut lane, &mut out, s2, 0x08, 7, -125.);
            assert!(lane.scope.is_none() && lane.changed.is_none());
            assert!(rx.try_recv().is_err());
            // New activation button (R1, bit 0x04) restarts neutrally, then emits
            // (125 - 5) * 2.5 * 3.0 * 0.01 = 9 with no old drift.
            tick(&mut lane, &mut out, s2, 0x04, 7, -125.);
            tick(&mut lane, &mut out, s2, 0x04, 7, -125.);
            assert!(rx.try_recv().is_err());
            tick(&mut lane, &mut out, s2, 0x04, 7, -125.);
            assert_eq!(rx.try_recv().unwrap(), (9, 0));

            // Switching device generation pauses motion without output.
            tick(&mut lane, &mut out, s2, 0x04, 8, -125.);
            assert!(lane.scope.is_none() && lane.changed.is_none());
            assert!(rx.try_recv().is_err());

            // Switching foreground launch session clears the stale target and lane.
            out.target.as_mut().unwrap().session = 11;
            tick(&mut lane, &mut out, s2, 0x04, 7, -125.);
            assert!(out.target.is_none() && lane.scope.is_none() && lane.changed.is_none());
            assert!(rx.try_recv().is_err());
        }
    }
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) use motion::Lane;
