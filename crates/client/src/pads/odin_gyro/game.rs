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
}

struct Arm {
    selection: Selection,
    live: Option<Live>,
    // A new compositor grant may renew focus, never follow a replacement
    // process, surface or seat with the old selection.
    target: Option<(String, u32, u32)>,
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    bias: GameBias,
}

static ARMED: Mutex<Option<Arm>> = Mutex::new(None);
static ELIGIBLE: AtomicU64 = AtomicU64::new(0);
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
static GRAVITY: AtomicU64 = AtomicU64::new(0);

/// Only a pending explicit request can survive until its first foreground
/// grant. Once bound, any grant loss or source change destroys it, including
/// a completed bias. Nothing here is persisted or copied from activity tests.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
pub(super) enum GameBias {
    #[default]
    Idle,
    Waiting { until: Instant },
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
        match self {
            Self::Waiting { until } if now >= *until => *self = Self::Idle,
            Self::Waiting { until } if bind && epoch.is_some_and(|epoch| epoch != 0) => {
                let mut estimate = Estimate::default();
                estimate.begin_game(now);
                *self = Self::Bound { epoch: epoch.unwrap(), until: *until, last_report: now, estimate };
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
                *self = Self::Waiting { until: now + Self::REQUEST_AGE };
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
        self.report(reports.single_source(), now);
        true
    }

    pub(super) fn lose_foreground(&mut self) {
        if matches!(self, Self::Bound { .. }) { *self = Self::Idle; }
    }

    pub(super) fn bias(&self) -> pads::gyro::GyroBias {
        match self.state() {
            BiasState::Applied { offset_deg_s } => pads::gyro::GyroBias { offset_deg_s, calibrated: true },
            _ => Default::default(),
        }
    }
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
    c.behavior == GyroBehavior::AsMouse
        && c == c.clamped()
        && match c.activation {
            GyroActivation::AlwaysOn
            | GyroActivation::LeftTriggerPull
            | GyroActivation::RightTriggerPull => true,
            GyroActivation::ButtonHold => button(c.activation_button_mask).is_some(),
            _ => false,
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
        GyroActivation::ButtonHold => {
            t.button_hold = bytes[8] & button(c.activation_button_mask)? != 0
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
    if arm.take().is_some()
        && let Ok(mut out) = output().lock()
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
        live: None, target: None, bias: GameBias::default(),
    };
    assert_eq!(arm_tune(Some(&arm), 5, key, next), ArmTune::Replace);
    assert_eq!(arm.bias.control(BiasAction::Start, None, now), BiasState::Waiting);
    assert_eq!(arm_tune(Some(&arm), 5, key, next), ArmTune::CalibrationOwnsArm);
    assert_eq!(arm_tune(Some(&arm), 5, key, cfg), ArmTune::Unchanged);
    assert_eq!(arm.selection.config, cfg);
    let GameBias::Waiting { until } = &arm.bias else { panic!("original request preserved"); };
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
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        bias: GameBias::default(),
    });
    true
}

pub fn odin_gyro_game_enabled(generation: u64, key: Key) -> Option<GyroConfig> {
    let arm = ARMED.lock().ok()?;
    let s = arm.as_ref()?.selection;
    (s.key == key && s.generation == generation && supported(s.config)
        && odin_gyro_game_available(generation, key)).then_some(s.config)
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
            out.cancel_pending_relative();
            return None;
        }
        let now = Instant::now();
        let epoch = live_target_epoch(arm, &out, now);
        let before = arm.bias.state();
        let state = arm.bias.control(action, epoch, now);
        if before != state {
            // Expiry/foreground loss seen during Inspect is fail-closed too;
            // it never starts or renews sampling.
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

fn same_target(
    current: Option<&(String, u32, u32)>,
    (instance, surface, seat): (&str, u32, u32),
) -> bool {
    !instance.is_empty()
        && surface != 0
        && seat != 0
        && current.is_none_or(|(i, s, t)| i == instance && *s == surface && *t == seat)
}

pub fn authorize_odin_gyro_game(
    key: Key,
    device: &pads::GyroInputEndpoint,
    target: (&str, u32, u32),
    sink: pads::GyroTargetRelativeSink,
    live: Live,
) -> Option<pads::GyroForegroundLease> {
    let mut arm = ARMED.lock().ok()?;
    if !same_target(arm.as_ref()?.target.as_ref(), target) {
        retire(&mut arm);
        return None;
    }
    let arm = arm.as_mut()?;
    let s = arm.selection;
    if key != s.key
        || s.generation != u64::from(device.device_generation)
        || device.app != key.2
        || !supported(s.config)
        || !odin_gyro_game_available(s.generation, key)
        || !live()
    {
        return None;
    }
    let lease = pads::authorize_gyro_output(
        output(),
        key.2,
        key.3,
        device.device_generation,
        &device.id,
        Some(sink),
    )?;
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    arm.bias.lose_foreground();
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
    use std::time::Duration;

    #[derive(Default)]
    pub(crate) struct Lane {
        epoch: Option<u64>,
        reports: Reports,
        events: HostEvents,
        aim: AimStream,
        scope: Option<(u64, u64, MotionClock)>,
        changed: Option<Instant>,
    }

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
                out.cancel_pending_relative();
                self.aim.retire_live();
                self.scope = None;
                self.changed = None;
                return;
            };
            let clock = MotionClock::OdinHost(s.generation);
            let raw = sample.filter(|v| {
                v.generation == s.generation
                    && v.host_event_ns != 0
                    && now
                        .checked_duration_since(v.received_at)
                        .is_some_and(|age| age < Duration::from_millis(20))
            });
            // Identical forwarded states never produce motion. Also do not
            // integrate over a quiet interval when a new change does arrive.
            if self.changed.is_some_and(|last| {
                now.saturating_duration_since(last) >= Duration::from_millis(20)
            }) {
                self.aim.reset_motion();
                self.changed = None;
            }
            if raw.is_some() {
                self.changed = Some(now);
            }
            let Some(id) = out
                .endpoint
                .as_ref()
                .filter(|(e, _)| e.device_generation == s.generation as u32 && e.app == s.key.2)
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
            let admitted =
                self.aim
                    .admit_scoped_live(self.scope.is_some(), current, raw.is_some(), t);
            let samples = raw.into_iter().map(|v| TimedRate {
                clock,
                ns: v.host_event_ns,
                degrees_per_second: v.degrees_per_second,
            });
            if !out.drive_relative(&mut self.aim, target.as_ref(), admitted, t, samples) {
                self.scope = None;
            }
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

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        pub(crate) fn poll(
            &mut self,
            generation: u64,
            has_gravity: bool,
            file: &mut std::fs::File,
            current: impl Fn() -> bool,
        ) -> Option<Option<(super::super::OdinGyroStatus, Instant)>> {
            use std::os::fd::AsRawFd;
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
            if self.epoch != Some(epoch) {
                *self = Self::default();
                self.epoch = Some(epoch);
                self.apply_bias(s, &mut out, arm.bias.bias());
                // Throw away the entire pre-focus queue before activation.
                return self.reports.drain(file, Instant::now()).map(Some);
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
                out.settle_relative(start, false);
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
            if !valid() || live_target_epoch(arm, &out, Instant::now()) != Some(epoch) {
                arm.bias = GameBias::Idle;
                out.clear();
                *self = Self::default();
                return Some(None);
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
        fn w52_managed_right_stick_cannot_consume_or_retain_a_relative_lease() {
            let now=Instant::now();
            let config=GyroConfig{behavior:GyroBehavior::AsRightStick,..config()};
            let s=Selection{config,generation:7,key:(1,2,3,4)};
            let mut lane=Lane::default();
            let mut out=pads::GyroOutputState::default();
            out.observe(3,7,"same-reader-fixture",true);
            out.target=Some(pads::GyroOutputTarget{epoch:1,session:4,app:3,device:7,
                id:"same-reader-fixture".into(),expires:now+Duration::from_secs(1),
                relative:Some(Arc::new(|_,_|panic!("no relative fallback for a stick request")))});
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
            let sink = Arc::new(move |x: i32, y: i32| {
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
    }
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) use motion::Lane;
