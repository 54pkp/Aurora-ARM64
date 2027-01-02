//! Steam Game Mode controller ergonomics: rumble, UI haptics, thumbstick LED
//! presets, dual-stage analog triggers, and joystick response curves.
//!
//! All types in this module are pure configuration and deterministic input
//! evaluation models. In particular, [`ThumbstickLedPreset`] is strictly a
//! data model and never performs automatic sysfs writes.

use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// Minimum allowed soft-pull threshold for dual-stage triggers.
pub const SOFT_PULL_MIN: f32 = 0.05;
/// Maximum allowed soft-pull threshold for dual-stage triggers.
pub const SOFT_PULL_MAX: f32 = 0.90;
/// Minimum allowed full-pull threshold for dual-stage triggers.
pub const FULL_PULL_MIN: f32 = 0.50;
/// Maximum allowed full-pull threshold for dual-stage triggers.
pub const FULL_PULL_MAX: f32 = 1.00;
/// Minimum allowed hair-trigger release/re-engage delta.
pub const HAIR_TRIGGER_DELTA_MIN: f32 = 0.01;
/// Maximum allowed hair-trigger release/re-engage delta.
pub const HAIR_TRIGGER_DELTA_MAX: f32 = 0.50;

/// Maximum allowed radial inner deadzone.
pub const STICK_INNER_DEADZONE_MAX: f32 = 0.50;
/// Minimum allowed radial outer deadzone.
pub const STICK_OUTER_DEADZONE_MIN: f32 = 0.50;
/// Minimum separation enforced between inner and outer deadzones.
pub const STICK_DEADZONE_MIN_SPAN: f32 = 0.05;
/// Maximum allowed radial anti-deadzone floor.
pub const STICK_ANTI_DEADZONE_MAX: f32 = 0.50;

fn finite_clamp(v: f32, min: f32, max: f32, fallback: f32) -> f32 {
    let out = if v.is_finite() {
        v.clamp(min, max)
    } else {
        fallback.clamp(min, max)
    };
    if out == 0.0 { 0.0 } else { out }
}

const fn clamp_pct(pct: u8) -> u8 {
    if pct > 100 { 100 } else { pct }
}

// ------------------------------------------------------------------ Haptics & Rumble

/// UI navigation haptic feedback strength (Steam Game Mode Settings -> Controller).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HapticUiStrength {
    Off,
    Low,
    #[default]
    Medium,
    High,
}

impl HapticUiStrength {
    pub const ALL: [Self; 4] = [Self::Off, Self::Low, Self::Medium, Self::High];

    /// Normalized gain in `0.0..=1.0` for UI haptic pulses.
    pub const fn gain(self) -> f32 {
        match self {
            Self::Off => 0.0,
            Self::Low => 0.35,
            Self::Medium => 0.70,
            Self::High => 1.0,
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
        }
    }

    pub const fn label_zh_cn(self) -> &'static str {
        match self {
            Self::Off => "关闭",
            Self::Low => "低",
            Self::Medium => "中",
            Self::High => "高",
        }
    }

    pub const fn label(self, zh_cn: bool) -> &'static str {
        if zh_cn {
            self.label_zh_cn()
        } else {
            self.label_en()
        }
    }
}

/// Global controller rumble and UI haptic feedback configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RumbleConfig {
    pub enabled: bool,
    /// Global rumble intensity percentage, clamped to `0..=100`.
    pub intensity_pct: u8,
    pub ui_haptics: HapticUiStrength,
}

impl Default for RumbleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            intensity_pct: 100,
            ui_haptics: HapticUiStrength::Medium,
        }
    }
}

impl RumbleConfig {
    pub const fn clamped(self) -> Self {
        Self {
            enabled: self.enabled,
            intensity_pct: clamp_pct(self.intensity_pct),
            ui_haptics: self.ui_haptics,
        }
    }

    /// Effective game rumble multiplier in `0.0..=1.0`.
    pub fn effective_rumble_scale(self) -> f32 {
        if !self.enabled {
            return 0.0;
        }
        f32::from(clamp_pct(self.intensity_pct)) / 100.0
    }

    /// Scale a 16-bit low/high-frequency motor value according to this config.
    pub fn scale_motor(self, raw_motor: u16) -> u16 {
        if !self.enabled { return 0; }
        // SDL, evdev and a verified companion receive the same half-up gain,
        // including exact 0.5 boundaries. The saved profile remains unchanged.
        ((u32::from(raw_motor) * u32::from(clamp_pct(self.intensity_pct)) + 50) / 100) as u16
    }

    /// User-requested diagnostics are short, amplitude-limited probes, not game rumble.
    /// Accepting a probe is not evidence that a physical motor moved.
    pub(crate) const TEST_PULSE_MS: u32 = 120;

    pub(crate) fn test_motors(self, enabled_for_pad: bool) -> (u16, u16) {
        if !enabled_for_pad { return (0, 0); }
        (self.scale_motor(0x4000), self.scale_motor(0x4000))
    }

    /// Effective UI haptic pulse gain in `0.0..=1.0`.
    pub const fn effective_ui_haptic_scale(self) -> f32 {
        self.ui_haptics.gain()
    }
}

/// State of an explicit controller diagnostic. An accepted command is not proof
/// of physical movement; there is no motor position sensor in the feedback path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PulseFeedback { Requested, DriverAccepted, NotDelivered }

impl PulseFeedback {
    pub(super) fn observed(self, elapsed: std::time::Duration) -> Option<Self> {
        if elapsed.as_secs() >= 8 { return None; }
        Some(if self == Self::Requested && elapsed.as_secs() >= 2 { Self::NotDelivered } else { self })
    }
}

/// Queue one bounded pulse and one receipt per live connection, not per
/// hardware model. The stamp also fences late driver completion callbacks.
pub(super) type PulseStamp = u64;

/// The actual opened motor, not the UI route or hardware model, owns the last
/// successful write. Legacy identify and game/UI writers are never test leases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MotorSource { Diagnostic(PulseStamp), Game { origin: u32, ticket: u64 }, Other }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MotorTransport { Sdl, Evdev, Hidraw }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MotorWrite { Blocked, Rejected, Accepted(Option<u64>) }

impl MotorWrite {
    pub(super) fn accepted(self) -> bool { matches!(self, Self::Accepted(_)) }
}

const SDL_STOP_ATTEMPTS: u8 = 3;
const SDL_STOP_RETRY: Duration = Duration::from_millis(16);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MotorLease {
    serial: u64,
    source: MotorSource,
    transport: MotorTransport,
    deadline: Instant,
    motors: (u16, u16),
    revoked: bool,
    sdl_stop_attempts: u8,
    sdl_last_stop: Option<Instant>,
}

#[derive(Default)]
pub(super) struct AcceptedMotor {
    // Keep the last writer's notification beyond natural expiry so a later
    // UI/diagnostic writer can fence that retired game's scheduled repeats.
    game_signal: Option<(MotorSource,std::sync::Arc<std::sync::atomic::AtomicBool>)>,
    lease: Option<MotorLease>,
    serial: u64,
    route_generation: u64,
    retired: bool,
}

impl AcceptedMotor {
    fn expire(&mut self, now: Instant) {
        // A bounded driver's natural expiry never authorizes another zero.
        if self.lease.is_some_and(|lease| now >= lease.deadline) { self.lease = None; }
    }

    pub(super) fn write(&mut self, source: MotorSource, transport: MotorTransport,
        motors: (u16, u16), ms: u32, now: Instant, deliver: impl FnOnce() -> Option<Instant>,
    ) -> MotorWrite {
        self.expire(now);
        if self.retired || (matches!(source, MotorSource::Diagnostic(_)) && self.lease.is_some()) {
            return MotorWrite::Blocked;
        }
        let Some(serial) = self.serial.checked_add(1) else { return MotorWrite::Blocked; };
        // No receipt/ownership mutation from a failed driver submission.
        let Some(accepted_at) = deliver() else { return MotorWrite::Rejected; };
        if self.game_signal.as_ref().is_some_and(|(old,_)| *old != source) { self.fence_game(); }
        self.serial = serial;
        self.lease = if ms != 0 && motors != (0, 0) {
            Some(MotorLease { serial, source, transport, motors, revoked: false,
                deadline: accepted_at + Duration::from_millis(u64::from(ms)),
                sdl_stop_attempts: 0, sdl_last_stop: None })
        } else { None };
        MotorWrite::Accepted(self.lease.map(|lease| lease.serial))
    }

    /// The worker may have uploaded an effect while another intent used this
    /// same open motor. Don't play that old upload after any accepted write,
    /// even when the newer effect's bounded lifetime has already elapsed.
    #[cfg(any(not(windows), test))]
    pub(super) fn write_pending_evdev(
        &mut self,
        cursor: (u64, u64),
        source: MotorSource,
        motors: (u16, u16),
        ms: u32,
        now: Instant,
        deliver: impl FnOnce() -> Option<Instant>,
    ) -> MotorWrite {
        if !self.route_is_current(cursor.0) || self.serial != cursor.1 {
            return MotorWrite::Blocked;
        }
        // A queued refresh of this motor's last accepted game writer is not
        // a new edge. Expiry, revocation and worker cleanup can end the lease
        // without changing the cursor while the upload is in flight.
        if self.game_signal.as_ref().is_some_and(|(writer, _)| *writer == source)
            && !self.can_refresh_game(source, now)
        {
            return MotorWrite::Blocked;
        }
        self.write(source, MotorTransport::Evdev, motors, ms, now, deliver)
    }

    pub(super) fn release_sdl(&mut self, now: Instant, keep: impl FnOnce(PulseStamp) -> bool,
        stop_exact: impl FnOnce() -> bool,
    ) {
        self.expire(now);
        if self.retired { return; }
        let Some(lease) = self.lease.as_mut() else { return; };
        let MotorSource::Diagnostic(stamp) = lease.source else { return; };
        if lease.transport != MotorTransport::Sdl { return; }

        // Losing the exact route is irreversible for this accepted effect,
        // even if the same logical endpoint is advertised in a later sample.
        if !lease.revoked && keep(stamp) { return; }
        lease.revoked = true;
        if lease.sdl_stop_attempts >= SDL_STOP_ATTEMPTS
            || lease.sdl_last_stop.is_some_and(|last| {
                now.checked_duration_since(last).is_none_or(|age| age < SDL_STOP_RETRY)
            })
        {
            return;
        }
        // The reader can visit here twice per frame. Bound rejected zeroes
        // without scheduling a new wake or releasing another owner's motor.
        lease.sdl_stop_attempts += 1;
        lease.sdl_last_stop = Some(now);
        if stop_exact() { self.lease = None; }
    }

    pub(super) fn bind_game(&mut self, source:MotorSource, signal:std::sync::Arc<std::sync::atomic::AtomicBool>) {
        if self.lease.is_some_and(|l| l.source == source && matches!(source,MotorSource::Game {..})) {
            self.game_signal = Some((source,signal));
        }
    }

    fn fence_game(&mut self) {
        if let Some((_,signal)) = self.game_signal.take() { signal.store(false,std::sync::atomic::Ordering::Release); }
    }

    pub(super) fn cursor(&self) -> (u64, u64) { (self.route_generation, self.serial) }

    // A periodic refresh can renew only the original accepted writer. A new
    // physical handle, later UI write, expired lease or revoked route cannot inherit it.
    pub(super) fn can_refresh_game(&self, source: MotorSource, now: Instant) -> bool {
        !self.retired && matches!(source, MotorSource::Game { .. }) && self.lease.is_some_and(|l|
            l.source == source && !l.revoked && now < l.deadline)
    }

    // Called by the Linux reader on the *accepted handle*, never by resolving a
    // stale zero against the current pair. Keep the original deadline when scaling.
    pub(super) fn reconcile_game(&mut self, now: Instant,
        policy: impl FnOnce(u32, u64) -> Option<(u16, u16)>,
        mut write_exact: impl FnMut((u16,u16), u32) -> bool) {
        self.expire(now);
        let Some(l) = &mut self.lease else { return };
        let MotorSource::Game { origin, ticket } = l.source else { return };
        let next = (!self.retired && !l.revoked).then(|| policy(origin,ticket)).flatten()
            .filter(|v| *v != (0,0));
        if let Some(motors) = next {
            if l.motors == motors { return; }
            if l.transport == MotorTransport::Evdev {
                // The worker updates only this serial's already uploaded effect.
                l.motors = motors;
                return;
            }
            let left = l.deadline.saturating_duration_since(now).as_millis().min(u128::from(u32::MAX)) as u32;
            if left > 0 && write_exact(motors, left) { l.motors = motors; return; }
        }
        l.revoked = true;
        if l.transport != MotorTransport::Sdl || l.sdl_stop_attempts >= SDL_STOP_ATTEMPTS
            || l.sdl_last_stop.is_some_and(|last| now.saturating_duration_since(last) < SDL_STOP_RETRY) { return; }
        l.sdl_stop_attempts += 1;
        l.sdl_last_stop = Some(now);
        if write_exact((0,0), 0) { self.lease = None; }
    }

    pub(super) fn evdev_motors(&self, serial: u64, now: Instant) -> Option<(u16,u16)> {
        self.lease.filter(|_| self.owns_evdev(serial, now)).map(|l| l.motors)
    }

    pub(super) fn retire(&mut self) { self.fence_game(); self.retired = true; }

    pub(super) fn route_generation(&self) -> u64 { self.route_generation }

    pub(super) fn route_is_current(&self, generation: u64) -> bool {
        !self.retired && generation == self.route_generation
    }

    // Rebinding a composite target fences queued fallback work and retires
    // its diagnostic effect, regardless of which transport accepted it.
    // SDL stops only on the original reader; Evdev erases the original FD's
    // exact effect. Neither path takes ownership from a non-test writer.
    pub(super) fn invalidate_route(&mut self) {
        self.fence_game();
        if let Some(next) = self.route_generation.checked_add(1) { self.route_generation = next; }
        else { self.retire(); }
        if let Some(lease) = self.lease.as_mut()
            && !matches!(lease.source, MotorSource::Other)
        {
            lease.revoked = true;
        }
    }

    pub(super) fn revoke_evdev(&mut self, keep: impl FnOnce(PulseStamp) -> bool) {
        if let Some(lease) = self.lease.as_mut()
            && let MotorSource::Diagnostic(stamp) = lease.source
            && lease.transport == MotorTransport::Evdev && !lease.revoked && !keep(stamp)
        {
            lease.revoked = true;
        }
    }

    pub(super) fn owns_evdev(&self, serial: u64, now: Instant) -> bool {
        !self.retired && self.lease.is_some_and(|lease| lease.serial == serial
            && !lease.revoked && lease.transport == MotorTransport::Evdev && now < lease.deadline)
    }

    // The worker removes only its uploaded effect on its original open FD.
    // A later accepted SDL/other effect must never have its ledger cleared.
    pub(super) fn finish_evdev(&mut self, serial: u64) {
        if self.lease.is_some_and(|lease| lease.serial == serial && lease.transport == MotorTransport::Evdev) {
            self.lease = None;
        }
    }
}

/// Scoped to the actual reader-owned OS handle. An asynchronous fallback
/// borrows this same lease, not a fresh lookup of a reused controller slot.
pub(super) type MotorOwner = std::sync::Arc<std::sync::Mutex<AcceptedMotor>>;

/// A capability for one admitted Settings pulse. The connection ID is the
/// producer's per-open route, never a display name, VID/PID or virtual slot.
/// The private stamp prevents one UI visit from reading/canceling another.
#[derive(Debug, PartialEq, Eq)]
pub struct DiagnosticPulseTicket {
    id: String,
    stamp: PulseStamp,
    requested_at: Instant,
}

#[derive(Debug, PartialEq, Eq)]
struct DiagnosticPulseScope {
    name: String,
    backend: &'static str,
    transport: super::ConnectionKind,
    ids: (u16, u16),
    generation: Option<(u32, Instant)>,
    permit: DiagnosticGainPermit,
}

/// The diagnostic is bound to the actual admitted motor gain, not just a
/// boolean "on". A policy transition retires its receipt even if settings
/// return to their previous value before the reader's next poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DiagnosticGainPermit {
    revision: u64,
    motors: (u16, u16),
}

static DIAGNOSTIC_GAIN_REVISION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

// Record Off boundaries at the configuration writers, even if Off/On
// both happen between samples. A device calibration revokes only that key.
static GAME_GLOBAL_OFF: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static GAME_CALIBRATION_EPOCHS: std::sync::LazyLock<std::sync::Mutex<GameCalibrationEpochs>> =
    std::sync::LazyLock::new(Default::default);

#[derive(Default)]
struct GameCalibrationEpochs {
    default_off: u64,
    pads: std::collections::BTreeMap<String, GamePadEpoch>,
}

#[derive(Clone, Copy, Default)]
struct GamePadEpoch {
    scoped_off: u64,
    inherited_off_at_override: u64,
}

impl GameCalibrationEpochs {
    fn publish(&mut self, old: &super::ControllerSettings, new: &super::ControllerSettings) {
        let inherited_before = self.default_off;
        if old.calibration.rumble_enabled && !new.calibration.rumble_enabled {
            self.default_off = self.default_off.saturating_add(1);
        }
        for key in old.device_calibrations.keys().chain(new.device_calibrations.keys())
            .collect::<std::collections::BTreeSet<_>>()
        {
            if inherited_before != 0 && !old.device_calibrations.contains_key(key)
                && new.device_calibrations.contains_key(key)
            {
                // An explicit On must not recreate an epoch from before a
                // default Off. Take the old inherited stamp; a default Off
                // written atomically with explicit On never affected this pad.
                self.pads.entry(key.clone()).or_default().inherited_off_at_override =
                    inherited_before;
            }
            if old.calibration_for(key).rumble_enabled && !new.calibration_for(key).rumble_enabled {
                let pad = self.pads.entry(key.clone()).or_default();
                pad.scoped_off = pad.scoped_off.saturating_add(1);
            }
        }
    }

    fn stamp(&self, key: &str, explicit: bool) -> (u64, u64) {
        let pad = self.pads.get(key).copied().unwrap_or_default();
        let inherited_off = if explicit { pad.inherited_off_at_override } else { self.default_off };
        (pad.scoped_off, inherited_off)
    }
}

pub(super) fn game_rumble_off() { advance_gain_revision(&GAME_GLOBAL_OFF); }

pub(super) fn game_calibration_changed(old: &super::ControllerSettings, new: &super::ControllerSettings) {
    GAME_CALIBRATION_EPOCHS.lock().unwrap_or_else(|e| e.into_inner()).publish(old, new);
}

pub(super) fn game_policy(key: &str) -> ((u64,u64,u64), RumbleConfig, bool) {
    // Consistent snapshot with both writers; neither takes the other config lock.
    let cfg = super::settings_lock().lock().unwrap_or_else(|e| e.into_inner());
    let ergo = super::ergonomics_lock().lock().unwrap_or_else(|e| e.into_inner());
    let global = GAME_GLOBAL_OFF.load(std::sync::atomic::Ordering::Acquire);
    let key = key.trim();
    let (local, default) = GAME_CALIBRATION_EPOCHS.lock().unwrap_or_else(|e| e.into_inner())
        .stamp(key, cfg.device_calibrations.contains_key(key));
    ((global,local,default), ergo.rumble, [global,local,default].into_iter().all(|v| v != u64::MAX)
        && cfg.calibration_for(key).rumble_enabled)
}

fn advance_gain_revision(revision: &std::sync::atomic::AtomicU64) {
    use std::sync::atomic::Ordering;
    let _ = revision.fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| v.checked_add(1));
}

/// Called under the actual configuration writer's lock, before publication.
pub(super) fn diagnostic_gain_changed() {
    advance_gain_revision(&DIAGNOSTIC_GAIN_REVISION);
}

/// Only actual policy changes revoke a scoped diagnostic. Editing another
/// calibration field (stick/gyro/layout) must not invent a motor transition.
pub(super) fn diagnostic_calibration_policy_changed(
    old: &super::ControllerSettings, new: &super::ControllerSettings,
) -> bool {
    if old.calibration.rumble_enabled != new.calibration.rumble_enabled { return true; }
    if !old.calibration.rumble_enabled { return false; }
    old.device_calibrations.keys().chain(new.device_calibrations.keys()).any(|key|
        old.calibration_for(key).rumble_enabled != new.calibration_for(key).rumble_enabled)
}

impl DiagnosticGainPermit {
    fn capture(before: u64, after: u64, enabled: bool, rumble: RumbleConfig) -> Option<Self> {
        let motors = rumble.test_motors(enabled);
        (before == after && after != u64::MAX && motors != (0, 0))
            .then_some(Self { revision: after, motors })
    }
}

fn live_pulse_generation(id: &str) -> Option<(u32, Instant)> {
    let roster = super::ACTION_INPUT_DEVICES.get()?.lock().ok()?;
    roster.continuous_route(id, Instant::now())
}

/// Matches the same policy used for probe dispatch, including the global
/// override. A per-device profile cannot override a revoked global permit.
pub fn diagnostic_pulse_allowed(pad: &super::DetectedController) -> bool {
    if !pad.has_rumble || pad.id.trim().is_empty() || pad.backend == "sysfs" {
        return false;
    }
    diagnostic_rumble_enabled(pad.vendor_id, pad.product_id, &pad.name)
}

/// Read the saved permissions and intensity; this does not probe hardware.
pub fn diagnostic_rumble_enabled(vendor: u16, product: u16, name: &str) -> bool {
    diagnostic_gain_permit(vendor, product, name).is_some()
}

fn diagnostic_gain_permit(vendor: u16, product: u16, name: &str) -> Option<DiagnosticGainPermit> {
    use std::sync::atomic::Ordering;
    let before = DIAGNOSTIC_GAIN_REVISION.load(Ordering::Acquire);
    let key = super::device_calibration_key(vendor, product, name);
    let enabled = {
        let settings = super::settings_lock().lock().unwrap_or_else(|e| e.into_inner());
        settings.calibration.rumble_enabled && settings.calibration_for(&key).rumble_enabled
    };
    let rumble = super::ergonomics().rumble;
    let after = DIAGNOSTIC_GAIN_REVISION.load(Ordering::Acquire);
    DiagnosticGainPermit::capture(before, after, enabled, rumble)
}

#[cfg(test)]
fn diagnostic_gain_allowed(enabled: bool, rumble: RumbleConfig) -> bool {
    DiagnosticGainPermit::capture(1, 1, enabled, rumble).is_some()
}

impl DiagnosticPulseScope {
    fn from_observation(pad: &super::DetectedController, observed_generation: Option<u32>) -> Option<Self> {
        let generation = live_pulse_generation(&pad.id);
        if generation.map(|(generation, _)| generation) != observed_generation {
            return None;
        }
        Some(Self {
            name: pad.name.clone(),
            backend: pad.backend,
            transport: pad.connection,
            ids: (pad.vendor_id, pad.product_id),
            generation,
            permit: diagnostic_gain_permit(pad.vendor_id, pad.product_id, &pad.name)?,
        })
    }

    fn matches(&self, pad: &super::DetectedController) -> bool {
        self.name == pad.name && self.backend == pad.backend && self.transport == pad.connection
            && self.ids == (pad.vendor_id, pad.product_id)
    }

    fn is_current(&self, id: &str) -> bool {
        {
            let snapshot = super::snapshot_lock().lock().unwrap_or_else(|e| e.into_inner());
            let mut matches = snapshot.controllers.iter().filter(|pad| pad.id == id && pad.backend != "sysfs");
            let Some(pad) = matches.next() else { return false; };
            if matches.next().is_some() || !pad.has_rumble || !self.matches(pad) {
                return false;
            }
        }
        // The portable fallback still carries the producer's per-open ID;
        // a published route must also retain its actual continuous generation.
        live_pulse_generation(id) == self.generation
            && diagnostic_gain_permit(self.ids.0, self.ids.1, &self.name) == Some(self.permit)
    }
}

/// Queue against the exact observed endpoint and return the actual queue ticket.
/// This starts neither a new route nor a second hardware writer.
pub fn request_diagnostic_pulse(
    pad: &super::DetectedController,
    observed_generation: Option<u32>,
) -> Option<DiagnosticPulseTicket> {
    let scope = DiagnosticPulseScope::from_observation(pad, observed_generation)?;
    let stamp;
    let requested_at;
    {
        let mut pulses = super::TEST_PULSES.lock().unwrap_or_else(|e| e.into_inner());
        if !scope.is_current(&pad.id) {
            return None;
        }
        requested_at = Instant::now();
        stamp = pulses.request_inner(&pad.id, requested_at, Some(scope))?;
    }
    super::UI_LAST_POLL_MS.store(super::shm::now_ms(), std::sync::atomic::Ordering::Relaxed);
    super::platform::ensure_ui_reader();
    Some(DiagnosticPulseTicket { id: pad.id.clone(), stamp, requested_at })
}

impl DiagnosticPulseTicket {
    /// Anchor receipt and cooldown clocks to real queue admission.
    pub fn requested_at(&self) -> Instant { self.requested_at }

    /// Acknowledges this request only; DriverAccepted is not motor readback.
    pub fn feedback(&self, now: Instant) -> Option<PulseFeedback> {
        let pulses = super::TEST_PULSES.lock().unwrap_or_else(|e| e.into_inner());
        let entry = pulses.ticket_entry(self)?;
        let age = entry.age(now)?;
        if !entry.scope.as_ref()?.is_current(&self.id) { return None; }
        entry.state.observed(age)
    }

    /// Revoke this ticket only. The actual motor-owning reader/worker
    /// observes the retired accepted receipt and releases only its own effect;
    /// this UI path never writes hardware or resolves a replacement device.
    pub fn retire(&self) {
        super::TEST_PULSES.lock().unwrap_or_else(|e| e.into_inner()).cancel_ticket(self);
    }
}

#[derive(Default)]
pub(super) struct InstancePulses {
    entries: std::collections::BTreeMap<String, PulseEntry>,
    sequence: PulseStamp,
}
struct PulseEntry {
    stamp: PulseStamp,
    created: std::time::Instant,
    state: PulseFeedback,
    queued: bool,
    scope: Option<DiagnosticPulseScope>,
}

impl PulseEntry {
    fn age(&self, now: Instant) -> Option<Duration> {
        // Saturating a backwards sample to zero would make an old request
        // look freshly queued (or an old acknowledgement look current).
        now.checked_duration_since(self.created)
    }

    fn pending(&self, now: Instant) -> bool {
        self.state == PulseFeedback::Requested
            && self.age(now).is_some_and(|age| age.as_secs() < 2)
    }

    fn can_dispatch(&self, id: &str, now: Instant) -> bool {
        self.pending(now) && self.scope.as_ref().is_none_or(|scope| scope.is_current(id))
    }

    fn cancel(&mut self) {
        self.queued = false;
        if self.scope.take().is_some() || self.state == PulseFeedback::Requested {
            self.state = PulseFeedback::NotDelivered;
        }
    }
}

impl InstancePulses {
    pub fn request(&mut self, id: &str, now: Instant) -> bool {
        self.request_inner(id, now, None).is_some()
    }

    fn request_inner(&mut self, id: &str, now: Instant, scope: Option<DiagnosticPulseScope>) -> Option<PulseStamp> {
        self.entries.retain(|_, entry| entry.age(now).is_some_and(|age| age.as_secs() < 8));
        // An explicit new scoped request may replace a retired policy or
        // connection, but never shorten the original 350ms physical cooldown.
        // Keep legacy Identify requests independent of scoped cancellation.
        if let Some(new) = scope.as_ref()
            && let Some(entry) = self.entries.get_mut(id)
            && entry.scope.as_ref().is_some_and(|old| old != new)
        {
            entry.cancel();
        }
        if self.entries.get(id).is_some_and(|entry| {
            entry.age(now).is_some_and(|elapsed| elapsed.as_millis() < 350)
                || entry.pending(now)
        }) || (self.entries.len() >= 32 && !self.entries.contains_key(id)) {
            return None;
        }
        let next = self.sequence.checked_add(1)?;
        self.sequence = next;
        self.entries.insert(id.to_owned(), PulseEntry {
            stamp: next, created: now, state: PulseFeedback::Requested, queued: true, scope,
        });
        Some(next)
    }

    pub fn take(&mut self, now: std::time::Instant) -> std::collections::BTreeMap<String, PulseStamp> {
        self.entries.iter_mut().filter_map(|(id, entry)| {
            if !std::mem::take(&mut entry.queued) { return None; }
            if !entry.pending(now) {
                if entry.state == PulseFeedback::Requested {
                    entry.state = PulseFeedback::NotDelivered;
                }
                return None;
            }
            Some((id.clone(), entry.stamp))
        }).collect()
    }

    pub fn cancel(&mut self, id: &str) {
        if let Some(entry) = self.entries.get_mut(id) {
            entry.cancel();
        }
    }

    /// Revoke every existing scoped diagnostic request/receipt at sleep entry.
    /// Keep the monotonic stamp, original cooldown and unscoped Identify work;
    /// the motor-owning reader or worker performs any exact-effect release.
    pub(super) fn cancel_scoped_for_sleep(&mut self) {
        for entry in self.entries.values_mut() {
            if entry.scope.is_some() {
                entry.cancel();
            }
        }
    }

    fn ticket_entry(&self, ticket: &DiagnosticPulseTicket) -> Option<&PulseEntry> {
        self.entries.get(&ticket.id)
            .filter(|entry| entry.stamp == ticket.stamp && entry.scope.is_some())
    }

    fn cancel_ticket(&mut self, ticket: &DiagnosticPulseTicket) -> bool {
        let Some(entry) = self.entries.get_mut(&ticket.id)
            .filter(|entry| entry.stamp == ticket.stamp && entry.scope.is_some())
        else { return false; };
        entry.cancel();
        true
    }

    pub fn active(&self, stamp: PulseStamp, now: Instant) -> bool {
        self.entries.iter().any(|(id, entry)| entry.stamp == stamp && entry.can_dispatch(id, now))
    }

    pub fn active_for(&self, id: &str, stamp: PulseStamp, now: Instant) -> bool {
        self.entries.get(id).is_some_and(|entry| entry.stamp == stamp && entry.can_dispatch(id, now))
    }

    pub(super) fn source_for(&self, id: &str, stamp: PulseStamp, now: Instant) -> Option<MotorSource> {
        let entry = self.entries.get(id).filter(|e| e.stamp == stamp && e.can_dispatch(id, now))?;
        Some(if entry.scope.is_some() { MotorSource::Diagnostic(stamp) } else { MotorSource::Other })
    }

    pub(super) fn source(&self, stamp: PulseStamp, now: Instant) -> Option<MotorSource> {
        let (id, _) = self.entries.iter().find(|(_, entry)| entry.stamp == stamp)?;
        self.source_for(id, stamp, now)
    }

    /// The reader's frame may have cached an older gain before admission.
    /// Recheck the payload as well as the exact stamp at driver submission.
    pub(super) fn source_with_motors(&self, stamp: PulseStamp, now: Instant,
        motors: (u16, u16),
    ) -> Option<MotorSource> {
        let (id, entry) = self.entries.iter().find(|(_, entry)| entry.stamp == stamp)?;
        if entry.scope.as_ref().is_some_and(|scope| scope.permit.motors != motors) {
            return None;
        }
        self.source_for(id, stamp, now)
    }

    fn accepted_entry(&self, stamp: PulseStamp, now: Instant) -> Option<(&str, &DiagnosticPulseScope)> {
        let (id, entry) = self.entries.iter().find(|(_, entry)| entry.stamp == stamp
            && entry.state == PulseFeedback::DriverAccepted
            && entry.age(now).is_some_and(|age| age.as_secs() < 8))?;
        Some((id.as_str(), entry.scope.as_ref()?))
    }

    pub(super) fn accepted_endpoint(&self, stamp: PulseStamp, now: Instant) -> Option<&str> {
        let (id, scope) = self.accepted_entry(stamp, now)?;
        scope.is_current(id).then_some(id)
    }

    pub(super) fn accepted_current(&self, stamp: PulseStamp, now: Instant) -> bool {
        self.accepted_endpoint(stamp, now).is_some()
    }

    pub fn record(&mut self, stamp: PulseStamp, success: bool, now: Instant) {
        if let Some(entry) = self.entries.values_mut().find(|entry| entry.stamp == stamp && entry.pending(now)) {
            entry.state = if success { PulseFeedback::DriverAccepted } else { PulseFeedback::NotDelivered };
        }
    }

    pub fn feedback(&self, id: &str, now: std::time::Instant) -> Option<PulseFeedback> {
        let entry = self.entries.get(id)?;
        entry.state.observed(entry.age(now)?)
    }
}

#[cfg(test)]
#[test]
fn m48x_delayed_evdev_refresh_requires_the_original_live_motor_lease() {
    use crate::vpad::LinkRecovery;
    use std::sync::atomic::Ordering;

    let t = Instant::now();
    let end = t + Duration::from_millis(1);
    let latest = end - Duration::from_micros(1);
    let motors = (1000, 2000);
    let epoch = (0, 0, 0);
    // The real game-ticket source may remain valid across a motor's finite
    // lifetime. Only the original per-open motor may renew the bounded write.
    let mut attempts_after_end = Vec::new();
    for transport in [MotorTransport::Sdl, MotorTransport::Evdev] {
        let mut origin = LinkRecovery::default();
        origin.game_scope(42, Some((1, 7)));
        let (ticket, _, true) = origin.observe_game(Some((motors, true)), epoch, |m| m).unwrap()
        else { panic!("new source edge"); };
        let game = MotorSource::Game { origin: 1, ticket };
        let signal = origin.owner_signal().unwrap();
        let mut old = AcceptedMotor::default();

        let MotorWrite::Accepted(Some(id)) = old.write(game, transport, motors, 1, t, || Some(t))
        else { panic!("initial fake motor acceptance"); };
        old.bind_game(game, signal.clone());
        assert!(old.can_refresh_game(game, latest));
        assert_eq!(origin.observe_game(Some((motors, false)), epoch, |m| m), Some((ticket, motors, false)));
        assert_eq!(old.write(game, MotorTransport::Sdl, motors, 1, latest, || None), MotorWrite::Rejected);
        let queued = old.cursor();
        // A rejected driver callback during the live window must be attempted
        // yet leave the current owner and queued cursor intact.
        let mut calls = 0;
        assert_eq!(old.write_pending_evdev(queued, game, motors, 1, latest, || {
            calls += 1;
            None
        }), MotorWrite::Rejected);
        assert_eq!(calls, 1);
        assert_eq!(old.cursor(), queued);

        if transport == MotorTransport::Evdev {
            old.finish_evdev(id); // original worker has erased its own effect
        }
        assert!(!old.can_refresh_game(game, end));
        assert!(signal.load(Ordering::Acquire));
        let result = old.write_pending_evdev(queued, game, motors, 1, end, || {
            calls += 1;
            Some(end)
        });
        attempts_after_end.push((result, calls));

        // Reopening the physical route does not transfer the old worker.
        old.retire();
        assert!(!signal.load(Ordering::Acquire));
        origin.prepare_game_poll(epoch, true);
        assert!(origin.observe_game(Some((motors, false)), epoch, |m| m).is_none());
        let (ticket, _, true) = origin.observe_game(Some((motors, true)), epoch, |m| m).unwrap()
        else { panic!("new edge after reconnect"); };
        let fresh = MotorSource::Game { origin: 1, ticket };
        assert_ne!(fresh, game);
        let mut replacement = AcceptedMotor::default();
        let cursor = replacement.cursor();
        let MotorWrite::Accepted(Some(serial)) =
            replacement.write_pending_evdev(cursor, fresh, motors, 1, end, || Some(end))
        else { panic!("a fresh evdev fallback must still play"); };
        replacement.bind_game(fresh, origin.owner_signal().unwrap());
        old.finish_evdev(id);
        assert_eq!(replacement.evdev_motors(serial, end), Some(motors));
    }
    assert_eq!(attempts_after_end, [(MotorWrite::Blocked, 1); 2],
        "deadline and original FD cleanup must retire the delayed refresh without a play");
}

#[cfg(test)]
#[test]
fn m48x_large_game_pulse_rescales_in_place_but_stop_cannot_leave_a_fallback() {
    use std::sync::{Arc, atomic::AtomicBool};

    let t = Instant::now();
    let now = t + Duration::from_millis(1);
    let stop = now + Duration::from_millis(1);
    let game = MotorSource::Game { origin: 1, ticket: 7 };
    let mut owner = AcceptedMotor::default();
    let gain = (240, 120);
    assert!(owner.write(game, MotorTransport::Sdl, (900, 450), u32::MAX, t, || Some(t)).accepted());
    owner.bind_game(game, Arc::new(AtomicBool::new(true)));
    let mut writes = Vec::new();
    for _ in 0..2 {
        owner.reconcile_game(now, |_, _| Some(gain), |m, ms| {
            writes.push((m, ms));
            true
        });
    }
    assert_eq!(writes, [(gain, u32::MAX - 1)],
        "rescaling transfers neither ownership nor the original deadline");
    assert!(owner.can_refresh_game(game, stop));
    let queued = owner.cursor();
    owner.reconcile_game(stop, |_, _| None, |m, ms| {
        writes.push((m, ms));
        true
    });
    assert_eq!(writes, [(gain, u32::MAX - 1), ((0, 0), 0)]);
    owner.reconcile_game(stop, |_, _| None, |_, _| panic!("stop must be one-shot"));
    assert!(!owner.can_refresh_game(game, stop));
    let mut plays = 0;
    let result = owner.write_pending_evdev(queued, game, gain, 120, stop, || {
        plays += 1;
        Some(stop)
    });
    assert_eq!((result, plays), (MotorWrite::Blocked, 0),
        "even a successful in-place stop must fence the deferred replay");
}

#[cfg(test)]
#[test]
fn m57m_inherited_off_survives_explicit_on_and_fences_both_transports() {
    use crate::vpad::LinkRecovery;
    use std::sync::atomic::Ordering;

    for restore_default_first in [false, true] {
        let mut epochs = GameCalibrationEpochs::default();
        let mut inherited = super::ControllerSettings::default();
        inherited.calibration.rumble_enabled = true;
        let mut off = inherited.clone();
        off.calibration.rumble_enabled = false;
        let (local, default) = epochs.stamp("old", false);
        let before = (0, local, default);

        let t = Instant::now();
        let now = t + Duration::from_millis(100);
        let raw = (1000, 2000);
        let mut origin = LinkRecovery::default();
        assert!(!origin.prepare_game_poll(before, true));
        let (ticket, motors, edge) = origin.observe_game(Some((raw, true)), before, |r| r).unwrap();
        let source = MotorSource::Game { origin: 3, ticket };
        assert!(edge);
        let mut sdl = AcceptedMotor::default();
        let mut evdev = AcceptedMotor::default();
        assert!(sdl.write(source, MotorTransport::Sdl, motors, 5000, t, || Some(t)).accepted());
        let MotorWrite::Accepted(Some(serial)) =
            evdev.write(source, MotorTransport::Evdev, motors, 5000, t, || Some(t))
        else { panic!("expected accepted effect"); };
        let signal = origin.owner_signal().unwrap();
        evdev.bind_game(source, signal.clone());
        let queued_refresh = evdev.cursor();

        epochs.publish(&inherited, &off);
        let old = if restore_default_first {
            epochs.publish(&off, &inherited);
            &inherited
        } else { &off };
        let mut next = old.clone();
        next.set_device_calibration("old", inherited.calibration);
        epochs.publish(old, &next);
        assert!(next.calibration_for("old").rumble_enabled);
        let (local, default) = epochs.stamp("old", true);
        let after = (0, local, default);
        let policy = |_, ticket| {
            let (accepted, raw) = origin.game_evidence(ticket)?;
            (accepted == after).then_some(raw)
        };
        let mut commands = Vec::new();
        sdl.reconcile_game(now, policy, |motors, ms| { commands.push((motors, ms)); true });
        evdev.reconcile_game(now, policy, |_, _| panic!("evdev erases only its own effect"));
        assert_eq!(commands, [((0, 0), 0)]);
        assert_eq!(evdev.evdev_motors(serial, now), None);
        assert_eq!(evdev.write_pending_evdev(queued_refresh, source, raw, 5000, now,
            || panic!("stale uploaded refresh must not play")), MotorWrite::Blocked);
        assert!(origin.prepare_game_poll(after, true));
        assert!(!signal.load(Ordering::Acquire));
        assert!(origin.observe_game(Some((raw, false)), after, |r| r).is_none());
        let (fresh, _, edge) = origin.observe_game(Some((raw, true)), after, |r| r).unwrap();
        assert!(edge && fresh != ticket);
    }
}

#[cfg(test)]
#[test]
fn m57m_inherited_off_does_not_interrupt_an_unaffected_explicit_pad() {
    let mut epochs = GameCalibrationEpochs::default();
    let mut start = super::ControllerSettings::default();
    start.calibration.rumble_enabled = true;
    start.set_device_calibration("existing", start.calibration);
    let initial = epochs.stamp("existing", true);
    // Keep a nonzero inherited stamp so this also detects accidentally using
    // the newly published default Off instead of the pad's prior stamp.
    let mut earlier_off = start.clone();
    earlier_off.calibration.rumble_enabled = false;
    epochs.publish(&start, &earlier_off);
    epochs.publish(&earlier_off, &start);
    let atomic_before = epochs.stamp("atomic", false);
    assert_ne!(atomic_before, (0, 0));
    let mut next = start.clone();
    next.calibration.rumble_enabled = false;
    next.set_device_calibration("atomic", start.calibration);
    epochs.publish(&start, &next);
    assert_eq!(epochs.stamp("existing", true), initial);
    assert_eq!(epochs.stamp("atomic", true), atomic_before);
    assert_ne!(epochs.stamp("still-inherited", false), atomic_before);

    let mut local_off = next.clone();
    local_off.set_device_calibration("atomic", next.calibration);
    epochs.publish(&next, &local_off);
    epochs.publish(&local_off, &next);
    assert_ne!(epochs.stamp("atomic", true), atomic_before);
    assert_eq!(epochs.stamp("existing", true), initial);
}

#[cfg(test)]
#[test]
fn w53_active_game_rumble_reconciles_policy_without_raw_feedback_edge() {
    use crate::vpad::LinkRecovery;
    let t = Instant::now();
    let at = |ms| t + Duration::from_millis(ms);
    let raw = (1000,2000);
    let scaled = |gain| move |(a,b)| {
        let config = RumbleConfig { intensity_pct:gain, ..Default::default() };
        super::scale_rumble_motors(config,true,a,b)
    };
    let mut origin = LinkRecovery::default();
    let mut old = AcceptedMotor::default();
    let mut replacement = AcceptedMotor::default();
    origin.game_scope(42,Some((1,7)));
    let (ticket,motors,edge) = origin.observe_game(Some((raw,true)), (0,0,0), scaled(70)).unwrap();
    let game = MotorSource::Game { origin:11,ticket };
    assert!(edge);
    assert_eq!(motors,(700,1400));
    assert!(old.write(game,MotorTransport::Sdl,motors,30_000,t,||Some(t)).accepted());
    assert!(origin.observe_game(None,(0,0,0),scaled(30)).is_none());
    let mut writes = Vec::new();
    for ms in [100,100,101] {
        old.reconcile_game(at(ms),|id,k| (id==11).then(||origin.game_motors(k)).flatten(),
            |m,d| {writes.push((m,d)); true});
    }
    assert_eq!(writes,[((300,600),29_900)]);
    assert!(!replacement.can_refresh_game(game,at(101)));
    // Off -> On occurred under the writer lock without a reader sample or FF edge.
    assert!(origin.observe_game(None,(1,0,0),scaled(70)).is_none());
    assert!(origin.observe_game(Some((raw,false)),(1,0,0),scaled(70)).is_none());
    for ms in [102,102,117,118,134,150,166] {
        old.reconcile_game(at(ms),|_,k|origin.game_motors(k), |m,d| {writes.push((m,d));false});
        replacement.reconcile_game(at(ms),|_,_|None,|_,_| panic!("never stop a replacement motor"));
    }
    assert_eq!(&writes[1..], [((0,0),0);3]);
    assert!(!old.can_refresh_game(game,at(200)));
    let (later,motors,_) = origin.observe_game(Some((raw,true)),(1,0,0),scaled(30)).unwrap();
    let new = MotorSource::Game { origin:11,ticket:later };
    assert_ne!(new,game);
    assert!(old.write(new,MotorTransport::Sdl,motors,30_000,at(200),||Some(at(200))).accepted());
    // The old companion remains connected; rebind retires *its* accepted write.
    old.invalidate_route();
    origin.game_scope(42,Some((1,8)));
    old.reconcile_game(at(210), |_,_|Some(raw), |m,d| {writes.push((m,d));true});
    assert_eq!(writes.last(),Some(&((0,0),0)));
    assert!(origin.observe_game(Some((raw,false)),(1,0,0),scaled(70)).is_none());
    let (latest,motors,_) = origin.observe_game(Some((raw,true)),(1,0,0),scaled(70)).unwrap();
    let last = MotorSource::Game { origin:11,ticket:latest };
    assert!(replacement.write(last,MotorTransport::Sdl,motors,30_000,at(220),||Some(at(220))).accepted());
    replacement.bind_game(last,origin.owner_signal().unwrap());
    assert!(replacement.write(MotorSource::Other,MotorTransport::Sdl,(8,9),50,at(221),||Some(at(221))).accepted());
    assert!(origin.prepare_game_poll((1,0,0),true));
    assert_eq!(origin.game_motors(latest),None);
    assert!(!replacement.can_refresh_game(last,at(222)));
    replacement.reconcile_game(at(222),|_,_|None,|_,_|panic!("must not stop the later UI writer"));
    assert!(replacement.write(MotorSource::Diagnostic(77),MotorTransport::Sdl,(2,3),120,at(300),||Some(at(300))).accepted());
    replacement.reconcile_game(at(301),|_,_|None,|_,_|panic!("must not stop a diagnostic"));
}

#[cfg(all(test,target_os="linux"))]
#[test]
fn w53_linux_reader_ff_recording_drives_fake_sdl_and_evdev_at_original_deadline() {
    use crate::vpad::{LinkRecovery,recorded_feedback};
    for transport in [MotorTransport::Sdl,MotorTransport::Evdev] {
        let mut ff = recorded_feedback((1000,2000));
        let mut source = LinkRecovery::default();
        let mut motor = AcceptedMotor::default();
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut writes = Vec::new();
        let mut id = 0;
        for (ms,play,epoch,gain) in [(0,true,0,70),(100,false,0,30),(101,false,0,30),
            (110,false,1,70),(111,false,1,70),(20_110,false,1,70),(20_112,true,1,70)] {
            let enabled = true;
            let boundary = source.prepare_game_poll((epoch,0,0),enabled);
            let sample = ff(at(ms),play,boundary);
            let config = RumbleConfig { enabled,intensity_pct:gain, ..Default::default() };
            if let Some((ticket,m,fresh)) = source.observe_game(sample,(epoch,0,0),
                |(a,b)|super::scale_rumble_motors(config,enabled,a,b)) {
                let s = MotorSource::Game{origin:1,ticket};
                assert!(fresh || motor.can_refresh_game(s,at(ms)));
                let length = if transport == MotorTransport::Evdev {120} else {30_000};
                let MotorWrite::Accepted(Some(serial)) = motor.write(s,transport,m,length,at(ms),
                    || {writes.push((ms,m));Some(at(ms))}) else {panic!()};
                id = serial;
                motor.bind_game(s,source.owner_signal().unwrap());
            }
            motor.reconcile_game(at(ms),|_,k|source.game_motors(k),
                |m,left| {if m != (0,0) {assert_eq!(left,29_900);} writes.push((ms,m));true});
            if transport == MotorTransport::Evdev && ms == 100 {assert_eq!(motor.evdev_motors(id,at(ms)),Some((300,600)));}
            if transport == MotorTransport::Evdev && ms == 110 {assert_eq!(motor.evdev_motors(id,at(ms)),None);}
        }
        if transport == MotorTransport::Sdl {
            assert_eq!(writes,[(0,(700,1400)),(100,(300,600)),(110,(0,0)),(20_112,(700,1400))]);
        } else {
            assert_eq!(writes,[(0,(700,1400)),(20_112,(700,1400))]); // same effect rescaled, no re-play
        }
    }
}

#[cfg(test)]
#[test]
fn w53_game_evdev_rescales_and_erases_only_the_original_accepted_effect() {
    let t = Instant::now();
    let mut motor = AcceptedMotor::default();
    let game = MotorSource::Game { origin:7,ticket:3 };
    let MotorWrite::Accepted(Some(id)) = motor.write(game,MotorTransport::Evdev,(700,350),120,t,||Some(t)) else {panic!()};
    let now = t + Duration::from_millis(100);
    motor.reconcile_game(now, |_,_|Some((300,150)), |_,_|panic!("no SDL write for evdev"));
    assert_eq!(motor.evdev_motors(id,now),Some((300,150)));
    assert_eq!(motor.evdev_motors(id,t + Duration::from_millis(120)),None);
    let prior = motor.cursor();
    motor.invalidate_route();
    assert_ne!(motor.cursor(),prior);
    assert_eq!(motor.evdev_motors(id,now),None);
    assert!(motor.write(MotorSource::Other,MotorTransport::Sdl,(3,2),120,now,||Some(now)).accepted());
    motor.finish_evdev(id);
    assert_eq!(motor.write(MotorSource::Diagnostic(51),MotorTransport::Sdl,(1,1),120,now,
        ||panic!("later UI remains live")),MotorWrite::Blocked);
}

#[cfg(test)]
#[test]
fn w53_late_evdev_identify_cannot_interrupt_an_accepted_ui_pulse() {
    let t = Instant::now();
    let mut motor = AcceptedMotor::default();
    let pending = motor.cursor();
    assert_eq!(motor.write(MotorSource::Other, MotorTransport::Sdl, (4, 5), 120, t,
        || None), MotorWrite::Rejected);
    assert_eq!(motor.cursor(), pending, "failure must not consume the writer stamp");

    let t2 = t + Duration::from_millis(1);
    let MotorWrite::Accepted(Some(new_owner)) =
        motor.write(MotorSource::Other, MotorTransport::Sdl, (6, 7), 30, t2, || Some(t2))
    else { panic!("fixture failed to accept the newer UI effect"); };
    let mut plays = 0;
    assert_eq!(motor.write_pending_evdev(pending, MotorSource::Other, (4, 5), 120, t2, || {
        plays += 1;
        Some(t2)
    }), MotorWrite::Blocked);
    assert_eq!(plays, 0);
    assert_eq!(motor.cursor(), (pending.0, new_owner));
    assert_eq!(motor.lease.unwrap().transport, MotorTransport::Sdl);
    assert_eq!(motor.lease.unwrap().motors, (6, 7));
}

#[cfg(test)]
#[test]
fn w53_pending_evdev_retired_on_successor_expiry_rebind_or_handle_retirement() {
    let t = Instant::now();
    let mut motor = AcceptedMotor::default();
    let old = motor.cursor();
    assert!(motor.write(MotorSource::Other, MotorTransport::Sdl, (8, 9), 25, t, || Some(t)).accepted());
    let later = t + Duration::from_millis(26);
    assert_eq!(motor.write_pending_evdev(old, MotorSource::Diagnostic(7), (4, 5), 120, later,
        || Some(later)), MotorWrite::Blocked, "expiry of the successor doesn't renew an old request");

    let before_rebind = motor.cursor();
    motor.invalidate_route();
    assert_eq!(motor.write_pending_evdev(before_rebind, MotorSource::Diagnostic(8), (4, 5), 120,
        later, || panic!("old route has no write capability")), MotorWrite::Blocked);

    let fresh = motor.cursor();
    let MotorWrite::Accepted(Some(serial)) = motor.write_pending_evdev(
        fresh, MotorSource::Diagnostic(9), (4, 5), 120, later, || Some(later)
    ) else { panic!("fresh request on rebound route must be allowed"); };
    assert_eq!(motor.evdev_motors(serial, later), Some((4, 5)));
    let before_retirement = motor.cursor();
    motor.retire();
    motor.finish_evdev(serial);
    assert_eq!(motor.write_pending_evdev(before_retirement, MotorSource::Other, (4, 5), 120,
        later, || panic!("retired handle must not write")), MotorWrite::Blocked);
    assert!(!motor.owns_evdev(serial, later));
    let mut replacement = AcceptedMotor::default();
    let cursor = replacement.cursor();
    assert!(replacement.write_pending_evdev(cursor, MotorSource::Diagnostic(10), (6, 7), 120,
        later, || Some(later)).accepted(), "same-slot new handle owns its own pulse");
}

#[cfg(test)]
#[test]
fn w53_zero_policy_retry_cannot_stop_a_fresh_game_pulse() {
    let t = Instant::now();
    let at = |ms| t + Duration::from_millis(ms);
    let mut motor = AcceptedMotor::default();
    let old = MotorSource::Game { origin: 7, ticket: 6 };
    let new = MotorSource::Game { origin: 7, ticket: 7 };
    assert!(motor.write(old, MotorTransport::Sdl, (30, 60), 120, t, || Some(t)).accepted());
    let pending = motor.cursor();
    let mut zeroes = 0;
    motor.reconcile_game(at(1), |_,_| Some((0, 0)), |m, ms| {
        assert_eq!((m, ms), ((0, 0), 0));
        zeroes += 1;
        false // immediate stop rejected, retry scheduled only for this lease
    });
    assert_eq!(zeroes, 1);
    assert!(!motor.can_refresh_game(old, at(2)));
    let MotorWrite::Accepted(Some(serial)) =
        motor.write(new, MotorTransport::Sdl, (40, 80), 120, at(2), || Some(at(2)))
    else { panic!("fresh physical input must be admitted"); };
    motor.reconcile_game(at(17), |origin, ticket| {
        assert_eq!((origin, ticket), (7, 7));
        Some((40, 80))
    }, |_,_| panic!("the retired timer must not zero the current owner"));
    assert_eq!(motor.write_pending_evdev(pending, old, (30, 60), 120, at(17),
        || panic!("old fallback must not write after quick re-press")), MotorWrite::Blocked);
    assert_eq!(motor.cursor().1, serial);
    assert!(motor.can_refresh_game(new, at(17)));
}

#[cfg(test)]
#[test]
fn w52_accepted_motor_stops_only_exact_test_after_rejection_or_revocation() {
    use std::{cell::Cell, time::Duration};
    let now = Instant::now();
    let stops = Cell::new(0);
    let stop = || { stops.set(stops.get() + 1); true };
    let mut motor = AcceptedMotor::default();
    let test = MotorSource::Diagnostic(12);
    assert_eq!(motor.write(test, MotorTransport::Sdl, (1, 2), 150, now, || None), MotorWrite::Rejected);
    motor.release_sdl(now, |_| false, stop);
    assert_eq!(stops.get(), 0, "rejected test has no owned effect");
    assert!(motor.write(test, MotorTransport::Sdl, (1, 2), 150, now, || Some(now)).accepted());
    motor.release_sdl(now, |stamp| stamp == 12, stop);
    assert_eq!(stops.get(), 0);
    assert_eq!(motor.write(MotorSource::Other, MotorTransport::Sdl, (3, 4), 150, now, || None), MotorWrite::Rejected);
    motor.release_sdl(now, |_| false, stop);
    assert_eq!(stops.get(), 1, "rejected successor did not transfer ownership");
    motor.release_sdl(now, |_| false, stop);
    assert_eq!(stops.get(), 1, "exact successful stop is one shot");
    assert!(motor.write(test, MotorTransport::Sdl, (1, 2), 150, now, || Some(now)).accepted());
    motor.release_sdl(now + Duration::from_millis(150), |_| false, stop);
    assert_eq!(stops.get(), 1, "natural expiry never issues a zero");
}

#[cfg(test)]
#[test]
fn w52_rebinding_latches_sdl_test_revoke_and_bounds_rejected_stops() {
    use std::cell::Cell;
    let t = Instant::now();
    let mut motor = AcceptedMotor::default();
    let stops = Cell::new(0);
    let stale = MotorSource::Diagnostic(21);
    assert!(motor.write(stale, MotorTransport::Sdl, (1, 2), 120, t, || Some(t)).accepted());
    motor.invalidate_route();
    // The route can compare equal again after a composite rebind. This old
    // accepted effect is still revoked and can never become current again.
    for ms in 0..120 {
        for _ in 0..2 {
            motor.release_sdl(t + Duration::from_millis(ms), |_| true, || {
                stops.set(stops.get() + 1);
                false
            });
        }
    }
    assert_eq!(stops.get(), 3);
    let soon = t + Duration::from_millis(119);
    assert_eq!(motor.write(MotorSource::Diagnostic(22), MotorTransport::Sdl, (1, 2), 120, soon,
        || panic!("rejected stops are not permission to replace the old lease")), MotorWrite::Blocked);
    let expired = t + Duration::from_millis(120);
    motor.release_sdl(expired, |_| false, || panic!("natural expiry must not send an extra zero"));
    assert!(motor.write(MotorSource::Diagnostic(22), MotorTransport::Sdl, (1, 2), 120,
        expired, || Some(expired)).accepted());
}

#[cfg(test)]
#[test]
fn w52_revoked_sdl_never_stops_an_accepted_successor_or_retries_a_done_stop() {
    let t = Instant::now();
    let mut motor = AcceptedMotor::default();
    assert!(motor.write(MotorSource::Diagnostic(30), MotorTransport::Sdl, (1, 2), 120, t, || Some(t)).accepted());
    motor.release_sdl(t, |_| false, || false);
    let before_retry = t + Duration::from_millis(15);
    motor.release_sdl(before_retry, |_| false, || panic!("too early to retry"));
    let retry = t + Duration::from_millis(16);
    motor.release_sdl(retry, |_| panic!("revocation must not be revalidated"), || true);
    motor.release_sdl(retry, |_| false, || panic!("one successful stop clears ownership"));

    assert!(motor.write(MotorSource::Diagnostic(31), MotorTransport::Sdl, (1, 2), 120, retry, || Some(retry)).accepted());
    motor.invalidate_route();
    assert!(motor.write(MotorSource::Other, MotorTransport::Sdl, (3, 4), 120, retry, || Some(retry)).accepted());
    motor.release_sdl(retry + Duration::from_millis(16), |_| false, || panic!("old retry stopped the successor"));
    assert_eq!(motor.write(MotorSource::Diagnostic(32), MotorTransport::Sdl, (1, 2), 120, retry,
        || panic!("successor must retain its lease")), MotorWrite::Blocked);
}

#[cfg(test)]
#[test]
fn w52_scoped_test_cannot_displace_or_stop_accepted_game_identify_or_ui() {
    use std::time::Duration;
    let now = Instant::now();
    for transport in [MotorTransport::Sdl, MotorTransport::Hidraw, MotorTransport::Evdev] {
        let mut motor = AcceptedMotor::default();
        assert!(motor.write(MotorSource::Other, transport, (5, 6), 150, now, || Some(now)).accepted());
        assert_eq!(motor.write(MotorSource::Diagnostic(4), MotorTransport::Sdl,
            (1, 2), 150, now, || panic!("blocked diagnostic touched a driver")), MotorWrite::Blocked);
        motor.release_sdl(now, |_| false, || panic!("test cancel stopped another source"));
        let later = now + Duration::from_millis(151);
        assert!(motor.write(MotorSource::Diagnostic(4), MotorTransport::Sdl,
            (1, 2), 150, later, || Some(later)).accepted());
        assert!(motor.write(MotorSource::Other, transport, (3, 4), 150, later, || Some(later)).accepted());
        motor.release_sdl(later, |_| false, || panic!("old test stopped accepted successor"));
    }
}

#[cfg(test)]
#[test]
fn w52_evdev_owner_serial_route_epoch_and_original_generation_fence_cleanup() {
    let now = Instant::now();
    let mut old = AcceptedMotor::default();
    let generation = old.route_generation();
    let MotorWrite::Accepted(Some(test)) = old.write(MotorSource::Diagnostic(10),
        MotorTransport::Evdev, (1, 2), 150, now, || Some(now)) else { panic!("fixture accept"); };
    assert!(old.owns_evdev(test, now));
    old.release_sdl(now, |_| false, || panic!("evdev effect must not use SDL zero"));
    old.invalidate_route();
    assert!(!old.route_is_current(generation));
    assert!(!old.owns_evdev(test, now), "original worker must erase its exact FD effect");
    assert_eq!(old.write(MotorSource::Diagnostic(11), MotorTransport::Evdev, (1, 2), 150, now,
        || panic!("old uploaded effect not yet erased")), MotorWrite::Blocked);
    assert!(old.write(MotorSource::Other, MotorTransport::Sdl, (2, 3), 150, now, || Some(now)).accepted());
    old.finish_evdev(test);
    assert_eq!(old.write(MotorSource::Diagnostic(11), MotorTransport::Evdev, (1, 2), 150, now,
        || panic!("old effect completion cleared a new SDL owner")), MotorWrite::Blocked);
    old.retire();
    assert!(!old.route_is_current(old.route_generation()));
    let mut replacement = AcceptedMotor::default();
    let MotorWrite::Accepted(Some(replacement_serial)) = replacement.write(MotorSource::Diagnostic(11),
        MotorTransport::Evdev, (1, 2), 150, now, || Some(now)) else { panic!("fresh handle accept"); };
    old.finish_evdev(test);
    assert!(replacement.owns_evdev(replacement_serial, now));
    replacement.revoke_evdev(|stamp| stamp != 11);
    assert!(!replacement.owns_evdev(replacement_serial, now));
    replacement.finish_evdev(replacement_serial);
    assert!(replacement.write(MotorSource::Diagnostic(12), MotorTransport::Evdev,
        (1, 2), 150, now, || Some(now)).accepted());
}

#[cfg(test)]
#[test]
fn w52_motor_receipt_requires_exact_accepted_scoped_stamp_not_pending_or_legacy() {
    use std::time::Duration;
    let start = Instant::now();
    let scope = || DiagnosticPulseScope { name: "Twin".into(), backend: "SDL3",
        transport: super::ConnectionKind::Wired, ids: (1, 2), generation: Some((7, start)),
        permit: DiagnosticGainPermit { revision: 1, motors: (0x4000, 0x4000) } };
    let mut queue = InstancePulses::default();
    let stamp = queue.request_inner("route", start, Some(scope())).unwrap();
    let ticket = DiagnosticPulseTicket { id: "route".into(), stamp, requested_at: start };
    assert!(queue.accepted_entry(stamp, start).is_none());
    assert_eq!(queue.take(start)["route"], stamp);
    queue.record(stamp, true, start);
    assert_eq!(queue.accepted_entry(stamp, start).map(|(id, _)| id), Some("route"));
    assert!(queue.cancel_ticket(&ticket));
    assert!(queue.accepted_entry(stamp, start).is_none());
    let later = start + Duration::from_millis(600);
    let legacy = queue.request_inner("route", later, None).unwrap();
    assert_eq!(queue.take(later)["route"], legacy);
    queue.record(legacy, true, later);
    assert!(queue.accepted_entry(legacy, later).is_none(), "unscoped Identify never becomes a cancellable test");
    assert!(queue.accepted_entry(stamp, later).is_none());
}

#[cfg(test)]
#[test]
fn w52_retired_diagnostic_ticket_cannot_cancel_or_read_a_replacement() {
    use std::time::Duration;
    let start = Instant::now();
    let scope = |generation, since| DiagnosticPulseScope {
        name: "Twin".to_owned(), backend: "SDL3", transport: super::ConnectionKind::Wired,
        ids: (1, 2), generation: Some((generation, since)),
        permit: DiagnosticGainPermit { revision: 1, motors: (0x4000, 0x4000) },
    };
    let mut queue = InstancePulses::default();
    let id = "same-input-id".to_owned();
    let stamp = queue.request_inner(&id, start, Some(scope(41, start))).unwrap();
    let old = DiagnosticPulseTicket { id: id.clone(), stamp, requested_at: start };
    assert_eq!(queue.take(start)[&id], stamp);
    assert!(queue.cancel_ticket(&old));
    queue.record(stamp, true, start);
    assert!(queue.ticket_entry(&old).is_none());
    let later = start + Duration::from_millis(600);
    let stamp = queue.request_inner(&id, later, Some(scope(42, later))).unwrap();
    let new = DiagnosticPulseTicket { id: id.clone(), stamp, requested_at: later };
    assert_ne!(old, new);
    assert!(!queue.cancel_ticket(&old));
    assert!(queue.ticket_entry(&new).unwrap().pending(later));
    assert_eq!(queue.take(later)[&id], stamp);
    queue.record(stamp, true, later);
    assert_eq!(queue.ticket_entry(&new).unwrap().state, PulseFeedback::DriverAccepted);
    assert!(queue.cancel_ticket(&new));
    assert!(queue.take(later).is_empty());
    assert!(queue.request("separate-identify-connection", later));
    let id = "separate-identify-connection".to_owned();
    let other = queue.take(later)[&id];
    assert!(!queue.cancel_ticket(&old));
    assert!(queue.active_for(&id, other, later));
}

#[cfg(test)]
#[test]
fn w52_sleep_retires_scoped_queue_claims_and_receipts_without_touching_identify_or_game() {
    let now = Instant::now();
    let scope = || DiagnosticPulseScope { name: "Twin".into(), backend: "SDL3",
        transport: super::ConnectionKind::Wired, ids: (1, 2), generation: Some((7, now)),
        permit: DiagnosticGainPermit { revision: 1, motors: (0x4000, 0x4000) } };
    let mut queue = InstancePulses::default();
    let accepted = queue.request_inner("accepted", now, Some(scope())).unwrap();
    let claimed = queue.request_inner("claimed", now, Some(scope())).unwrap();
    let legacy_accepted = queue.request_inner("legacy-accepted", now, None).unwrap();
    let batch = queue.take(now);
    assert_eq!(batch["accepted"], accepted);
    assert_eq!(batch["claimed"], claimed);
    assert_eq!(batch["legacy-accepted"], legacy_accepted);
    queue.record(accepted, true, now);
    queue.record(legacy_accepted, true, now);
    assert!(queue.accepted_entry(accepted, now).is_some());
    let pending = queue.request_inner("pending", now, Some(scope())).unwrap();
    let legacy_pending = queue.request_inner("legacy-pending", now, None).unwrap();

    let mut sdl = AcceptedMotor::default();
    assert!(sdl.write(MotorSource::Diagnostic(accepted), MotorTransport::Sdl,
        (1, 2), 150, now, || Some(now)).accepted());
    let mut evdev = AcceptedMotor::default();
    let MotorWrite::Accepted(Some(effect)) = evdev.write(MotorSource::Diagnostic(accepted),
        MotorTransport::Evdev, (1, 2), 150, now, || Some(now)) else { panic!("fixture accept"); };
    let mut game = AcceptedMotor::default();
    assert!(game.write(MotorSource::Other, MotorTransport::Sdl,
        (3, 4), 150, now, || Some(now)).accepted());

    queue.cancel_scoped_for_sleep();
    queue.cancel_scoped_for_sleep();
    for (id, stamp) in [("accepted", accepted), ("claimed", claimed), ("pending", pending)] {
        assert!(!queue.active_for(id, stamp, now));
        queue.record(stamp, true, now);
        assert!(queue.accepted_entry(stamp, now).is_none());
        assert!(queue.ticket_entry(&DiagnosticPulseTicket { id: id.into(), stamp, requested_at: now }).is_none());
        assert_eq!(queue.feedback(id, now), Some(PulseFeedback::NotDelivered));
    }
    let remaining = queue.take(now);
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining["legacy-pending"], legacy_pending);
    assert!(queue.active_for("legacy-pending", legacy_pending, now));
    assert_eq!(queue.feedback("legacy-accepted", now), Some(PulseFeedback::DriverAccepted));

    let keep = |stamp| queue.accepted_entry(stamp, now).is_some();
    let stops = std::cell::Cell::new(0);
    sdl.release_sdl(now, &keep, || { stops.set(stops.get() + 1); true });
    sdl.release_sdl(now, &keep, || panic!("sleep stop must remain one-shot"));
    assert_eq!(stops.get(), 1);
    evdev.revoke_evdev(&keep);
    assert!(!evdev.owns_evdev(effect, now));
    evdev.finish_evdev(effect);
    game.release_sdl(now, &keep, || panic!("sleep diagnostics must not stop game vibration"));
    assert_eq!(game.write(MotorSource::Diagnostic(pending), MotorTransport::Sdl,
        (1, 2), 150, now, || panic!("game retains the motor")), MotorWrite::Blocked);

    let later = now + Duration::from_millis(600);
    let fresh = queue.request_inner("pending", later, Some(scope())).unwrap();
    assert!(fresh > pending && fresh > legacy_pending);
    let old = DiagnosticPulseTicket { id: "pending".into(), stamp: pending, requested_at: now };
    assert!(!queue.cancel_ticket(&old));
    assert_eq!(queue.take(later)["pending"], fresh);
    queue.record(pending, true, later);
    assert!(queue.ticket_entry(&DiagnosticPulseTicket { id: "pending".into(), stamp: fresh, requested_at: later })
        .unwrap().pending(later));
}

#[cfg(test)]
#[test]
fn w53_new_gain_permission_retires_a_claim_but_preserves_cooldown() {
    let at = Instant::now();
    let scope = |revision| DiagnosticPulseScope { name: "Twin".into(), backend: "SDL3",
        transport: super::ConnectionKind::Wired, ids: (1, 2), generation: Some((7, at)),
        permit: DiagnosticGainPermit { revision, motors: (164, 164) } };
    let mut queue = InstancePulses::default();
    let old = queue.request_inner("route", at, Some(scope(1))).unwrap();
    assert_eq!(queue.take(at)["route"], old);
    let later = at + Duration::from_millis(349);
    assert!(queue.request_inner("route", later, Some(scope(3))).is_none());
    queue.record(old, true, later);
    assert!(queue.accepted_entry(old, later).is_none());
    assert_eq!(queue.feedback("route", later), Some(PulseFeedback::NotDelivered));
    let ready = at + Duration::from_millis(350);
    let new = queue.request_inner("route", ready, Some(scope(3))).unwrap();
    assert_ne!(new, old);
    queue.record(old, true, ready);
    assert_eq!(queue.take(ready)["route"], new);
    assert_eq!(queue.feedback("route", ready), Some(PulseFeedback::Requested));
}

#[cfg(test)]
#[test]
fn w53_diagnostic_gain_revision_changes_only_for_effective_motor_policy() {
    let base = super::ControllerSettings::default();
    let mut next = base.clone();
    next.calibration.left_deadzone = 0.3;
    next.set_device_calibration("twin", super::PadCalibration { gyro_sensitivity: 0.5,
        ..base.calibration });
    assert!(!diagnostic_calibration_policy_changed(&base, &next));
    next.set_device_calibration("twin", super::PadCalibration { rumble_enabled: false,
        ..base.calibration });
    assert!(diagnostic_calibration_policy_changed(&base, &next));
    assert!(diagnostic_calibration_policy_changed(&next, &base));
    let mut disabled = next.clone();
    disabled.calibration.rumble_enabled = false;
    assert!(diagnostic_calibration_policy_changed(&next, &disabled));
    let mut disabled_removed = disabled.clone();
    disabled_removed.device_calibrations.clear();
    assert!(!diagnostic_calibration_policy_changed(&disabled, &disabled_removed));
    assert!(diagnostic_calibration_policy_changed(&disabled_removed, &base));
}

#[cfg(test)]
#[test]
fn w53_diagnostic_gain_permit_distinguishes_low_off_and_policy_aba() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let revision = AtomicU64::new(1);
    let cfg = RumbleConfig { intensity_pct: 1, ui_haptics: HapticUiStrength::Off,
        ..RumbleConfig::default() };
    let take = |enabled, rumble| {
        let stamp = revision.load(Ordering::Acquire);
        DiagnosticGainPermit::capture(stamp, stamp, enabled, rumble)
    };
    let low = take(true, cfg).unwrap();
    assert_eq!(low.motors, (164, 164));
    assert_eq!(take(true, RumbleConfig { ui_haptics: HapticUiStrength::High, ..cfg }), Some(low));
    assert!(take(false, cfg).is_none());
    assert!(take(true, RumbleConfig { enabled: false, ..cfg }).is_none());
    assert!(take(true, RumbleConfig { intensity_pct: 0, ..cfg }).is_none());
    advance_gain_revision(&revision);
    assert!(take(false, cfg).is_none());
    advance_gain_revision(&revision);
    let restored = take(true, cfg).unwrap();
    assert_ne!(low, restored);
    assert_eq!(low.motors, restored.motors);
    assert!(DiagnosticGainPermit::capture(1, 3, true, cfg).is_none());
    revision.store(u64::MAX - 1, Ordering::Release);
    advance_gain_revision(&revision);
    advance_gain_revision(&revision);
    assert_eq!(revision.load(Ordering::Acquire), u64::MAX);
    assert!(take(true, cfg).is_none());
}

#[cfg(test)]
#[test]
fn w52_diagnostic_authorization_is_not_inferred_from_interface_haptics() {
    let mut rumble = RumbleConfig { ui_haptics: HapticUiStrength::High, ..RumbleConfig::default() };
    assert!(diagnostic_gain_allowed(true, rumble));
    assert!(!diagnostic_gain_allowed(false, rumble));
    rumble.enabled = false;
    assert!(!diagnostic_gain_allowed(true, rumble));
    rumble.enabled = true;
    rumble.intensity_pct = 0;
    assert!(!diagnostic_gain_allowed(true, rumble));
}

#[cfg(test)]
#[test]
fn w10_k6_vibration_claim_is_exact_and_inflight_is_not_replaced() {
    use std::time::{Duration, Instant};
    let now = Instant::now();
    let mut tracker = InstancePulses::default();
    assert!(tracker.request("pad-original", now));
    let old = tracker.take(now)["pad-original"];
    let later = now + Duration::from_millis(600);
    assert!(!tracker.request("pad-original", later));
    assert!(tracker.request("pad-twin", later));
    assert!(tracker.active_for("pad-original", old, later));
    assert!(!tracker.active_for("pad-twin", old, later));
    tracker.cancel("pad-original");
    assert!(!tracker.active_for("pad-original", old, later));
    assert!(tracker.request("pad-original", later));
    tracker.record(old, true, later);
    assert_eq!(tracker.feedback("pad-original", later), Some(PulseFeedback::Requested));
}

#[cfg(test)]
#[test]
fn w08_k6_identify_routes_by_connection_and_ignores_cancelled_late_receipt() {
    use PulseFeedback::{DriverAccepted, NotDelivered, Requested};
    let now = std::time::Instant::now();
    let mut queue = InstancePulses::default();
    assert!(queue.request("sdl-dual-1", now));
    assert!(queue.request("sdl-dual-2", now));
    assert!(!queue.request("sdl-dual-2", now));
    let batch = queue.take(now);
    assert_eq!(batch.len(), 2);
    assert!(queue.take(now).is_empty());
    let mut recorded = Vec::new();
    queue.cancel("sdl-dual-1");
    for (id, stamp) in batch {
        if queue.active(stamp, now) {
            recorded.push(id.clone()); // recorder driver, never SDL/evdev
            queue.record(stamp, true, now);
        } else {
            queue.record(stamp, true, now); // simulate a late completion
        }
    }
    assert_eq!(recorded, vec!["sdl-dual-2"]);
    assert_eq!(queue.feedback("sdl-dual-1", now), Some(NotDelivered));
    assert_eq!(queue.feedback("sdl-dual-2", now), Some(DriverAccepted));
    assert!(queue.request("sdl-dual-3", now)); // same model, new instance
    assert_eq!(queue.feedback("sdl-dual-3", now), Some(Requested));
}

#[cfg(test)]
#[test]
fn w52_backwards_reader_time_never_admits_or_restamps_old_pulses() {
    use PulseFeedback::{DriverAccepted, NotDelivered, Requested};
    let earlier = Instant::now();
    let t = earlier + Duration::from_millis(5);
    let mut queue = InstancePulses::default();
    let stamp = queue.request_inner("reused-id", t, None).unwrap();
    assert!(!queue.active_for("reused-id", stamp, earlier));
    assert!(queue.source(stamp, earlier).is_none());
    queue.record(stamp, true, earlier);
    assert_eq!(queue.feedback("reused-id", earlier), None);
    assert!(queue.take(earlier).is_empty());
    assert_eq!(queue.feedback("reused-id", t), Some(NotDelivered));
    assert!(queue.take(t).is_empty());

    let new = queue.request_inner("reused-id", earlier, None).unwrap();
    assert_ne!(stamp, new);
    assert_eq!(queue.take(earlier)["reused-id"], new);
    queue.record(stamp, true, t);
    assert_eq!(queue.feedback("reused-id", t), Some(Requested));
    queue.record(new, true, t);
    assert_eq!(queue.feedback("reused-id", t), Some(DriverAccepted));
    assert_eq!(queue.feedback("reused-id", earlier + Duration::from_secs(8)), None);
}

// ------------------------------------------------------------------ Thumbstick LED Preset

/// Pure configuration model for controller thumbstick/ring LEDs.
///
/// Strictly data-only: this type never writes to sysfs or HID LEDs automatically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ThumbstickLedPreset {
    #[default]
    Off,
    StaticRgb {
        r: u8,
        g: u8,
        b: u8,
        /// Brightness percentage clamped to `0..=100`.
        brightness_pct: u8,
    },
    BatteryIndicator,
    FollowTheme,
}

impl ThumbstickLedPreset {
    pub const fn clamped(self) -> Self {
        match self {
            Self::StaticRgb {
                r,
                g,
                b,
                brightness_pct,
            } => Self::StaticRgb {
                r,
                g,
                b,
                brightness_pct: clamp_pct(brightness_pct),
            },
            other => other,
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::StaticRgb { .. } => "Static RGB",
            Self::BatteryIndicator => "Battery Indicator",
            Self::FollowTheme => "Follow Theme",
        }
    }

    pub const fn label_zh_cn(self) -> &'static str {
        match self {
            Self::Off => "关闭",
            Self::StaticRgb { .. } => "静态 RGB",
            Self::BatteryIndicator => "电量指示",
            Self::FollowTheme => "跟随主题",
        }
    }

    pub const fn label(self, zh_cn: bool) -> &'static str {
        if zh_cn {
            self.label_zh_cn()
        } else {
            self.label_en()
        }
    }
}

// ------------------------------------------------------------------ Dual-Stage Analog Triggers

/// Steam Input dual-stage analog trigger response mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerResponseMode {
    /// Independent threshold checks for soft and full pull.
    #[default]
    SimpleThreshold,
    /// Dynamic peak/trough hysteresis enabling rapid release and re-trigger
    /// without returning all the way below the initial threshold.
    HairTrigger,
    /// Soft pull and full pull are mutually exclusive: a fast pull straight to
    /// full pull suppresses soft pull, and entering the soft zone first locks
    /// out full pull until released below the soft threshold.
    HipFireExclusive,
    /// Fast pull straight to full pull skips soft pull, while a deliberate soft
    /// pull can still upgrade immediately into full pull without releasing.
    HipFireAggressive,
}

impl TriggerResponseMode {
    pub const ALL: [Self; 4] = [
        Self::SimpleThreshold,
        Self::HairTrigger,
        Self::HipFireExclusive,
        Self::HipFireAggressive,
    ];

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::SimpleThreshold => "Simple Threshold",
            Self::HairTrigger => "Hair Trigger",
            Self::HipFireExclusive => "Hip Fire (Exclusive)",
            Self::HipFireAggressive => "Hip Fire (Aggressive)",
        }
    }

    pub const fn label_zh_cn(self) -> &'static str {
        match self {
            Self::SimpleThreshold => "简单阈值",
            Self::HairTrigger => "一触即发",
            Self::HipFireExclusive => "腰射独占",
            Self::HipFireAggressive => "腰射激进",
        }
    }

    pub const fn label(self, zh_cn: bool) -> &'static str {
        if zh_cn {
            self.label_zh_cn()
        } else {
            self.label_en()
        }
    }
}

/// Configuration for a Steam Input dual-stage analog trigger (LT or RT).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DualStageTriggerConfig {
    /// Soft-pull activation threshold in `0.05..=0.90`.
    pub soft_pull_threshold: f32,
    /// Full-pull activation threshold in `0.50..=1.00`.
    pub full_pull_threshold: f32,
    /// Hysteresis travel delta used by [`TriggerResponseMode::HairTrigger`].
    pub hair_trigger_release_delta: f32,
    pub mode: TriggerResponseMode,
}

impl Default for DualStageTriggerConfig {
    fn default() -> Self {
        Self {
            soft_pull_threshold: 0.25,
            full_pull_threshold: 0.90,
            hair_trigger_release_delta: 0.08,
            mode: TriggerResponseMode::SimpleThreshold,
        }
    }
}

impl DualStageTriggerConfig {
    pub fn clamped(self) -> Self {
        let full = finite_clamp(self.full_pull_threshold, FULL_PULL_MIN, FULL_PULL_MAX, 0.90);
        let soft = finite_clamp(self.soft_pull_threshold, SOFT_PULL_MIN, SOFT_PULL_MAX, 0.25)
            .min(full);
        let delta = finite_clamp(
            self.hair_trigger_release_delta,
            HAIR_TRIGGER_DELTA_MIN,
            HAIR_TRIGGER_DELTA_MAX,
            0.08,
        );
        Self {
            soft_pull_threshold: soft,
            full_pull_threshold: full,
            hair_trigger_release_delta: delta,
            mode: self.mode,
        }
    }
}

/// Digital dual-stage output produced by [`DualStageTriggerState::evaluate`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TriggerOutput {
    pub soft_active: bool,
    pub full_active: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum HipFireLock {
    #[default]
    None,
    SoftOnly,
    FullSkippedSoft,
}

/// Deterministic state machine for evaluating a dual-stage analog trigger.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DualStageTriggerState {
    config: DualStageTriggerConfig,
    soft_active: bool,
    full_active: bool,
    soft_peak: f32,
    soft_trough: f32,
    soft_armed_hair: bool,
    full_peak: f32,
    full_trough: f32,
    full_armed_hair: bool,
    hip_lock: HipFireLock,
}

impl Default for DualStageTriggerState {
    fn default() -> Self {
        Self::new(DualStageTriggerConfig::default())
    }
}

/// Two percentage points of normalized physical travel. Use a lower threshold
/// only while held so small ADC oscillations do not create fresh digital edges.
pub(super) const TRIGGER_STAGE_RELEASE_BAND: f32 = 0.02;

impl DualStageTriggerState {
    fn threshold_down(value: f32, threshold: f32, was_down: bool) -> bool {
        if was_down {
            value > (threshold - TRIGGER_STAGE_RELEASE_BAND).max(0.0)
        } else {
            value >= threshold
        }
    }
    pub fn new(config: DualStageTriggerConfig) -> Self {
        Self {
            config: config.clamped(),
            soft_active: false,
            full_active: false,
            soft_peak: 0.0,
            soft_trough: 0.0,
            soft_armed_hair: false,
            full_peak: 0.0,
            full_trough: 0.0,
            full_armed_hair: false,
            hip_lock: HipFireLock::None,
        }
    }

    pub const fn config(&self) -> DualStageTriggerConfig {
        self.config
    }

    pub fn set_config(&mut self, config: DualStageTriggerConfig) {
        self.config = config.clamped();
        self.reset();
    }

    pub fn reset(&mut self) {
        self.soft_active = false;
        self.full_active = false;
        self.soft_peak = 0.0;
        self.soft_trough = 0.0;
        self.soft_armed_hair = false;
        self.full_peak = 0.0;
        self.full_trough = 0.0;
        self.full_armed_hair = false;
        self.hip_lock = HipFireLock::None;
    }

    /// Evaluate the next normalized analog trigger sample (`0.0..=1.0`).
    /// Non-finite samples (`NaN`, `±Inf`) are treated safely as `0.0`.
    pub fn evaluate(&mut self, analog: f32) -> TriggerOutput {
        let a = if analog.is_finite() {
            analog.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let cfg = self.config.clamped();

        match cfg.mode {
            TriggerResponseMode::SimpleThreshold => {
                self.soft_active = Self::threshold_down(a, cfg.soft_pull_threshold, self.soft_active);
                self.full_active = Self::threshold_down(a, cfg.full_pull_threshold, self.full_active);
            }
            TriggerResponseMode::HairTrigger => {
                self.eval_hair_trigger(a, cfg);
            }
            TriggerResponseMode::HipFireExclusive => {
                self.eval_hip_fire(a, cfg, true);
            }
            TriggerResponseMode::HipFireAggressive => {
                self.eval_hip_fire(a, cfg, false);
            }
        }

        TriggerOutput {
            soft_active: self.soft_active,
            full_active: self.full_active,
        }
    }

    fn eval_hair_trigger(&mut self, a: f32, cfg: DualStageTriggerConfig) {
        let delta = cfg.hair_trigger_release_delta;

        // Soft stage with peak-release / trough-retrigger hysteresis.
        if self.soft_active {
            if a > self.soft_peak {
                self.soft_peak = a;
            }
            if a <= 0.0 || a <= (self.soft_peak - delta).max(0.0) {
                self.soft_active = false;
                self.soft_trough = a;
                self.soft_armed_hair = a >= cfg.soft_pull_threshold;
            }
        } else {
            if a < self.soft_trough {
                self.soft_trough = a;
            }
            if a < cfg.soft_pull_threshold {
                self.soft_armed_hair = false;
            }
            let engage = if self.soft_armed_hair {
                a >= (self.soft_trough + delta).min(1.0)
            } else {
                a >= cfg.soft_pull_threshold
            };
            if engage {
                self.soft_active = true;
                self.soft_peak = a;
                self.soft_armed_hair = false;
            }
        }

        // Full stage has its own release valley. A release above the full
        // threshold must not be treated as a new pull at the same travel.
        if self.full_active {
            if a > self.full_peak {
                self.full_peak = a;
            }
            if a <= 0.0 || a <= (self.full_peak - delta).max(0.0) {
                self.full_active = false;
                self.full_trough = a;
                self.full_armed_hair = a >= cfg.full_pull_threshold;
            }
        } else {
            if a < self.full_trough {
                self.full_trough = a;
            }
            if a < cfg.full_pull_threshold {
                self.full_armed_hair = false;
            }
            let engage = a >= cfg.full_pull_threshold && (!self.full_armed_hair
                || a >= (self.full_trough + delta).min(1.0));
            if engage {
                self.full_active = true;
                self.full_peak = a;
                self.full_armed_hair = false;
            }
        }
    }

    fn eval_hip_fire(&mut self, a: f32, cfg: DualStageTriggerConfig, exclusive: bool) {
        // A tiny dip below the soft press point is not the end of the
        // gesture: retain the original direct-full versus soft-first choice.
        if !Self::threshold_down(
            a, cfg.soft_pull_threshold, self.hip_lock != HipFireLock::None,
        ) {
            self.hip_lock = HipFireLock::None;
            self.soft_active = false;
            self.full_active = false;
            return;
        }

        match self.hip_lock {
            HipFireLock::None => {
                if a >= cfg.full_pull_threshold {
                    // Direct jump from below soft threshold straight to full pull:
                    // skip soft pull until the trigger leaves the soft release band.
                    self.hip_lock = HipFireLock::FullSkippedSoft;
                    self.soft_active = false;
                    self.full_active = true;
                } else {
                    // Entered the soft zone first.
                    self.hip_lock = HipFireLock::SoftOnly;
                    self.soft_active = true;
                    self.full_active = false;
                }
            }
            HipFireLock::FullSkippedSoft => {
                self.soft_active = false;
                self.full_active = Self::threshold_down(a, cfg.full_pull_threshold, self.full_active);
            }
            HipFireLock::SoftOnly => {
                self.soft_active = true;
                self.full_active = if exclusive {
                    false
                } else {
                    Self::threshold_down(a, cfg.full_pull_threshold, self.full_active)
                };
            }
        }
    }
}

// ------------------------------------------------------------------ Joystick Response Curves

/// Steam Input joystick radial response curve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StickResponseCurve {
    #[default]
    Linear,
    Relaxed,
    Aggressive,
    Wide,
    ExtraWide,
}

impl StickResponseCurve {
    pub const ALL: [Self; 5] = [
        Self::Linear,
        Self::Relaxed,
        Self::Aggressive,
        Self::Wide,
        Self::ExtraWide,
    ];

    /// Exponent `p > 0` for `t^p` on `t in 0.0..=1.0`, guaranteeing strict
    /// monotonicity and exact endpoints `0.0 -> 0.0`, `1.0 -> 1.0`.
    pub const fn exponent(self) -> f32 {
        match self {
            Self::Linear => 1.0,
            Self::Relaxed => 1.5,
            Self::Aggressive => 0.65,
            Self::Wide => 2.2,
            Self::ExtraWide => 3.0,
        }
    }

    /// Evaluate the normalized radial curve for `t` in `0.0..=1.0`.
    pub fn evaluate(self, t: f32) -> f32 {
        if !t.is_finite() || t <= 0.0 {
            return 0.0;
        }
        let clamped = t.clamp(0.0, 1.0);
        match self {
            Self::Linear => clamped,
            _ => clamped.powf(self.exponent()).clamp(0.0, 1.0),
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Linear => "Linear",
            Self::Relaxed => "Relaxed",
            Self::Aggressive => "Aggressive",
            Self::Wide => "Wide",
            Self::ExtraWide => "Extra Wide",
        }
    }

    pub const fn label_zh_cn(self) -> &'static str {
        match self {
            Self::Linear => "线性",
            Self::Relaxed => "舒缓",
            Self::Aggressive => "激进",
            Self::Wide => "宽域",
            Self::ExtraWide => "超宽域",
        }
    }

    pub const fn label(self, zh_cn: bool) -> &'static str {
        if zh_cn {
            self.label_zh_cn()
        } else {
            self.label_en()
        }
    }
}

/// Steam Input joystick deadzone, anti-deadzone, and response curve configuration.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StickCurveConfig {
    /// Radial inner deadzone in `0.0..=0.50`.
    pub inner_deadzone: f32,
    /// Radial outer deadzone in `0.50..=1.00`.
    pub outer_deadzone: f32,
    /// Radial anti-deadzone output floor in `0.0..=0.50`.
    pub anti_deadzone: f32,
    pub curve: StickResponseCurve,
}

impl Default for StickCurveConfig {
    fn default() -> Self {
        Self {
            inner_deadzone: 0.12,
            outer_deadzone: 0.95,
            anti_deadzone: 0.0,
            curve: StickResponseCurve::Linear,
        }
    }
}

impl StickCurveConfig {
    pub fn clamped(self) -> Self {
        let inner = finite_clamp(self.inner_deadzone, 0.0, STICK_INNER_DEADZONE_MAX, 0.12);
        let min_outer = (inner + STICK_DEADZONE_MIN_SPAN).max(STICK_OUTER_DEADZONE_MIN);
        let outer = finite_clamp(self.outer_deadzone, min_outer, 1.0, 0.95);
        let anti = finite_clamp(self.anti_deadzone, 0.0, STICK_ANTI_DEADZONE_MAX, 0.0);
        Self {
            inner_deadzone: inner,
            outer_deadzone: outer,
            anti_deadzone: anti,
            curve: self.curve,
        }
    }
}

/// Apply radial deadzone, response curve, and anti-deadzone to a raw stick vector `(x, y)`.
///
/// - Preserves input direction `(x / |v|, y / |v|)`.
/// - Clamps output radial magnitude to `0.0..=1.0`.
/// - Handles `NaN` / `±Inf` / overflow safely by returning `(0.0, 0.0)`.
/// - Guarantees monotonic radial output across all 5 [`StickResponseCurve`] variants.
pub fn apply_stick_curve(x: f32, y: f32, cfg: &StickCurveConfig) -> (f32, f32) {
    if !x.is_finite() || !y.is_finite() {
        return (0.0, 0.0);
    }
    let mag = x.hypot(y);
    if !mag.is_finite() || mag <= 0.0 {
        return (0.0, 0.0);
    }

    let c = cfg.clamped();
    if mag <= c.inner_deadzone {
        return (0.0, 0.0);
    }

    let clamped_mag = mag.min(c.outer_deadzone);
    let span = (c.outer_deadzone - c.inner_deadzone).max(f32::EPSILON);
    let normalized = ((clamped_mag - c.inner_deadzone) / span).clamp(0.0, 1.0);
    let curved = c.curve.evaluate(normalized);
    let out_mag = (c.anti_deadzone + (1.0 - c.anti_deadzone) * curved).clamp(0.0, 1.0);

    let ux = x / mag;
    let uy = y / mag;
    let ox = ux * out_mag;
    let oy = uy * out_mag;
    if !ox.is_finite() || !oy.is_finite() {
        return (0.0, 0.0);
    }
    // Guard against 1-ULP overshoot above unit radius and normalize -0.0.
    let out_len = ox.hypot(oy);
    if !out_len.is_finite() {
        return (0.0, 0.0);
    }
    let (fx, fy) = if out_len > 1.0 {
        (ox / out_len, oy / out_len)
    } else {
        (ox, oy)
    };
    (
        if fx == 0.0 { 0.0 } else { fx },
        if fy == 0.0 { 0.0 } else { fy },
    )
}

// ------------------------------------------------------------------ Ergonomics Profile

/// Complete controller ergonomics profile combining rumble, UI haptics,
/// left/right joystick curves, left/right dual-stage triggers, and LED preset.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ControllerErgonomicsProfile {
    pub rumble: RumbleConfig,
    pub left_stick: StickCurveConfig,
    pub right_stick: StickCurveConfig,
    pub left_trigger: DualStageTriggerConfig,
    pub right_trigger: DualStageTriggerConfig,
    pub thumbstick_led: ThumbstickLedPreset,
}

impl ControllerErgonomicsProfile {
    pub fn clamped(&self) -> Self {
        Self {
            rumble: self.rumble.clamped(),
            left_stick: self.left_stick.clamped(),
            right_stick: self.right_stick.clamped(),
            left_trigger: self.left_trigger.clamped(),
            right_trigger: self.right_trigger.clamped(),
            thumbstick_led: self.thumbstick_led.clamped(),
        }
    }

    /// Serialize this profile to a pretty JSON string after clamping all fields.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(&self.clamped())
    }

    /// Deserialize a profile from JSON and clamp all numeric fields to safe ranges.
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        let parsed: Self = serde_json::from_str(json)?;
        Ok(parsed.clamped())
    }

    pub const fn section_title(zh_cn: bool) -> &'static str {
        if zh_cn {
            "控制器触觉与校准"
        } else {
            "Controller Haptics & Calibration"
        }
    }

    pub const fn rumble_label(zh_cn: bool) -> &'static str {
        if zh_cn { "震动反馈" } else { "Game Rumble" }
    }

    pub const fn ui_haptics_label(zh_cn: bool) -> &'static str {
        if zh_cn {
            "界面触觉反馈"
        } else {
            "UI Haptics"
        }
    }

    pub const fn left_stick_label(zh_cn: bool) -> &'static str {
        if zh_cn {
            "左摇杆响应曲线"
        } else {
            "Left Stick Response Curve"
        }
    }

    pub const fn right_stick_label(zh_cn: bool) -> &'static str {
        if zh_cn {
            "右摇杆响应曲线"
        } else {
            "Right Stick Response Curve"
        }
    }

    pub const fn left_trigger_label(zh_cn: bool) -> &'static str {
        if zh_cn {
            "左扳机两段式响应"
        } else {
            "Left Dual-Stage Trigger"
        }
    }

    pub const fn right_trigger_label(zh_cn: bool) -> &'static str {
        if zh_cn {
            "右扳机两段式响应"
        } else {
            "Right Dual-Stage Trigger"
        }
    }

    pub const fn thumbstick_led_label(zh_cn: bool) -> &'static str {
        if zh_cn {
            "摇杆灯效预设"
        } else {
            "Thumbstick LED Preset"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rumble_haptics_and_led_clamping() {
        let cfg = RumbleConfig {
            enabled: true,
            intensity_pct: 180,
            ui_haptics: HapticUiStrength::High,
        }
        .clamped();
        assert_eq!(cfg.intensity_pct, 100);
        assert!((cfg.effective_rumble_scale() - 1.0).abs() < 1e-6);
        assert_eq!(cfg.scale_motor(u16::MAX), u16::MAX);

        let half = RumbleConfig {
            enabled: true,
            intensity_pct: 50,
            ui_haptics: HapticUiStrength::Low,
        };
        assert_eq!(half.scale_motor(20_000), 10_000);
        assert!((half.effective_ui_haptic_scale() - 0.35).abs() < 1e-6);

        let off = RumbleConfig {
            enabled: false,
            intensity_pct: 100,
            ui_haptics: HapticUiStrength::Off,
        };
        assert_eq!(off.effective_rumble_scale(), 0.0);
        assert_eq!(off.scale_motor(u16::MAX), 0);
        assert_eq!(off.effective_ui_haptic_scale(), 0.0);

        let mut prev_gain = -1.0f32;
        for strength in HapticUiStrength::ALL {
            assert!(strength.gain() > prev_gain);
            prev_gain = strength.gain();
        }

        let led = ThumbstickLedPreset::StaticRgb {
            r: 12,
            g: 200,
            b: 255,
            brightness_pct: 220,
        }
        .clamped();
        assert_eq!(
            led,
            ThumbstickLedPreset::StaticRgb {
                r: 12,
                g: 200,
                b: 255,
                brightness_pct: 100,
            }
        );
    }

    #[test]
    fn dual_stage_simple_threshold_and_nan_safety() {
        let cfg = DualStageTriggerConfig {
            soft_pull_threshold: 0.25,
            full_pull_threshold: 0.85,
            hair_trigger_release_delta: 0.08,
            mode: TriggerResponseMode::SimpleThreshold,
        };
        let mut st = DualStageTriggerState::new(cfg);

        assert_eq!(
            st.evaluate(0.0),
            TriggerOutput {
                soft_active: false,
                full_active: false
            }
        );
        assert_eq!(
            st.evaluate(0.24),
            TriggerOutput {
                soft_active: false,
                full_active: false
            }
        );
        assert_eq!(
            st.evaluate(0.25),
            TriggerOutput {
                soft_active: true,
                full_active: false
            }
        );
        assert_eq!(
            st.evaluate(0.85),
            TriggerOutput {
                soft_active: true,
                full_active: true
            }
        );
        assert_eq!(
            st.evaluate(0.60),
            TriggerOutput {
                soft_active: true,
                full_active: false
            }
        );
        assert_eq!(
            st.evaluate(f32::NAN),
            TriggerOutput {
                soft_active: false,
                full_active: false
            }
        );
        assert_eq!(
            st.evaluate(f32::INFINITY),
            TriggerOutput {
                soft_active: false,
                full_active: false
            }
        );
    }

    #[test]
    fn dual_stage_hair_trigger_hysteresis() {
        let cfg = DualStageTriggerConfig {
            soft_pull_threshold: 0.25,
            full_pull_threshold: 0.90,
            hair_trigger_release_delta: 0.10,
            mode: TriggerResponseMode::HairTrigger,
        };
        let mut st = DualStageTriggerState::new(cfg);

        // Below initial soft threshold -> inactive.
        assert_eq!(
            st.evaluate(0.20),
            TriggerOutput {
                soft_active: false,
                full_active: false
            }
        );
        // Cross soft threshold -> active; climb to 0.70.
        assert_eq!(
            st.evaluate(0.30),
            TriggerOutput {
                soft_active: true,
                full_active: false
            }
        );
        assert_eq!(
            st.evaluate(0.70),
            TriggerOutput {
                soft_active: true,
                full_active: false
            }
        );
        // Pull back 0.05 (< 0.10 delta) -> hysteresis keeps soft active.
        assert_eq!(
            st.evaluate(0.65),
            TriggerOutput {
                soft_active: true,
                full_active: false
            }
        );
        // Pull back 0.11 (>= 0.10 delta from peak 0.70) -> releases while still > 0.25!
        assert_eq!(
            st.evaluate(0.59),
            TriggerOutput {
                soft_active: false,
                full_active: false
            }
        );
        // Small forward jitter (+0.04 < 0.10) stays released.
        assert_eq!(
            st.evaluate(0.63),
            TriggerOutput {
                soft_active: false,
                full_active: false
            }
        );
        // Pull forward by +0.11 from trough 0.59 -> rapid hair-trigger re-engage.
        assert_eq!(
            st.evaluate(0.70),
            TriggerOutput {
                soft_active: true,
                full_active: false
            }
        );
        // Reach full pull.
        assert_eq!(
            st.evaluate(0.95),
            TriggerOutput {
                soft_active: true,
                full_active: true
            }
        );
        // Pull back 0.05 from 0.95 -> both stay active.
        assert_eq!(
            st.evaluate(0.90),
            TriggerOutput {
                soft_active: true,
                full_active: true
            }
        );
        // Pull back 0.11 from 0.95 -> both release.
        assert_eq!(
            st.evaluate(0.84),
            TriggerOutput {
                soft_active: false,
                full_active: false
            }
        );
        // Return all the way to rest -> disarms hair re-trigger below soft threshold.
        assert_eq!(
            st.evaluate(0.0),
            TriggerOutput {
                soft_active: false,
                full_active: false
            }
        );
        assert_eq!(
            st.evaluate(0.15),
            TriggerOutput {
                soft_active: false,
                full_active: false
            }
        );
    }

    #[test]
    fn dual_stage_hip_fire_exclusive_and_aggressive() {
        let exclusive_cfg = DualStageTriggerConfig {
            soft_pull_threshold: 0.25,
            full_pull_threshold: 0.85,
            hair_trigger_release_delta: 0.08,
            mode: TriggerResponseMode::HipFireExclusive,
        };
        let mut ex = DualStageTriggerState::new(exclusive_cfg);

        // Fast jump directly to full pull skips soft pull.
        assert_eq!(
            ex.evaluate(0.92),
            TriggerOutput {
                soft_active: false,
                full_active: true
            }
        );
        // Releasing into the soft zone keeps soft suppressed until below soft threshold.
        assert_eq!(
            ex.evaluate(0.50),
            TriggerOutput {
                soft_active: false,
                full_active: false
            }
        );
        // Release fully to reset lock.
        assert_eq!(
            ex.evaluate(0.10),
            TriggerOutput {
                soft_active: false,
                full_active: false
            }
        );
        // Enter soft zone first -> locks out full pull in exclusive mode.
        assert_eq!(
            ex.evaluate(0.40),
            TriggerOutput {
                soft_active: true,
                full_active: false
            }
        );
        assert_eq!(
            ex.evaluate(0.98),
            TriggerOutput {
                soft_active: true,
                full_active: false
            }
        );

        let aggressive_cfg = DualStageTriggerConfig {
            mode: TriggerResponseMode::HipFireAggressive,
            ..exclusive_cfg
        };
        let mut agg = DualStageTriggerState::new(aggressive_cfg);

        // Fast jump skips soft pull.
        assert_eq!(
            agg.evaluate(0.95),
            TriggerOutput {
                soft_active: false,
                full_active: true
            }
        );
        agg.evaluate(0.0);
        // Soft pull can upgrade immediately to full pull in aggressive mode.
        assert_eq!(
            agg.evaluate(0.45),
            TriggerOutput {
                soft_active: true,
                full_active: false
            }
        );
        assert_eq!(
            agg.evaluate(0.95),
            TriggerOutput {
                soft_active: true,
                full_active: true
            }
        );
    }

    #[test]
    fn all_five_stick_curves_monotonicity_direction_and_ordering() {
        let angles = [0.0_f32, 0.785_398_2, 2.356_194_5, 4.712_389];
        for curve in StickResponseCurve::ALL {
            let cfg = StickCurveConfig {
                inner_deadzone: 0.10,
                outer_deadzone: 0.95,
                anti_deadzone: 0.0,
                curve,
            };
            for &angle in &angles {
                let (dx, dy) = (angle.cos(), angle.sin());
                let mut prev_mag = 0.0_f32;
                for step in 0..=100 {
                    let r = step as f32 / 100.0;
                    let (ox, oy) = apply_stick_curve(dx * r, dy * r, &cfg);
                    let mag = ox.hypot(oy);
                    assert!(mag.is_finite(), "non-finite output for {curve:?} at r={r}");
                    assert!(
                        (0.0..=1.0 + 1e-6).contains(&mag),
                        "magnitude {mag} out of bounds for {curve:?}"
                    );
                    assert!(
                        mag + 1e-6 >= prev_mag,
                        "non-monotonic output for {curve:?}: prev={prev_mag}, cur={mag} at r={r}"
                    );
                    if mag > 1e-4 {
                        let dot = (ox / mag) * dx + (oy / mag) * dy;
                        assert!(
                            dot > 0.999_9,
                            "direction drifted for {curve:?}: dot={dot}"
                        );
                    }
                    prev_mag = mag;
                }
                assert!((prev_mag - 1.0).abs() < 1e-5, "{curve:?} should reach 1.0 at full deflection");
            }
        }

        // Ordering at midpoint t = 0.5: ExtraWide < Wide < Relaxed < Linear < Aggressive.
        let ew = StickResponseCurve::ExtraWide.evaluate(0.5);
        let w = StickResponseCurve::Wide.evaluate(0.5);
        let rel = StickResponseCurve::Relaxed.evaluate(0.5);
        let lin = StickResponseCurve::Linear.evaluate(0.5);
        let agg = StickResponseCurve::Aggressive.evaluate(0.5);
        assert!(ew < w && w < rel && rel < lin && lin < agg);
    }

    #[test]
    fn stick_curve_nan_inf_and_diagonal_clamp_safety() {
        let cfg = StickCurveConfig::default();
        for &(x, y) in &[
            (f32::NAN, 0.5),
            (0.5, f32::NAN),
            (f32::INFINITY, 0.0),
            (0.0, f32::NEG_INFINITY),
            (f32::MAX, f32::MAX),
            (0.0, 0.0),
        ] {
            let (ox, oy) = apply_stick_curve(x, y, &cfg);
            assert_eq!((ox, oy), (0.0, 0.0));
        }

        // Diagonal corner (1.0, 1.0) clamps to unit circle while preserving 45-deg direction.
        let (ox, oy) = apply_stick_curve(1.0, 1.0, &cfg);
        assert!((ox.hypot(oy) - 1.0).abs() < 1e-5);
        assert!((ox - oy).abs() < 1e-5);
        assert!(ox > 0.0 && oy > 0.0);

        // NaN/Inf config fields clamp to safe finite values.
        let bad = StickCurveConfig {
            inner_deadzone: f32::NAN,
            outer_deadzone: f32::INFINITY,
            anti_deadzone: f32::NEG_INFINITY,
            curve: StickResponseCurve::Wide,
        }
        .clamped();
        assert!(bad.inner_deadzone.is_finite());
        assert!(bad.outer_deadzone > bad.inner_deadzone);
        assert!(bad.anti_deadzone.is_finite());
    }

    #[test]
    fn stick_anti_deadzone_floor() {
        let cfg = StickCurveConfig {
            inner_deadzone: 0.10,
            outer_deadzone: 0.95,
            anti_deadzone: 0.25,
            curve: StickResponseCurve::Relaxed,
        };

        // Inside deadzone -> zero.
        assert_eq!(apply_stick_curve(0.09, 0.0, &cfg), (0.0, 0.0));

        // Immediately outside deadzone -> jumps cleanly to at least anti_deadzone floor.
        let (ox, oy) = apply_stick_curve(0.105, 0.0, &cfg);
        assert_eq!(oy, 0.0);
        assert!(ox >= 0.25, "expected >= anti_deadzone 0.25, got {ox}");
        assert!(ox < 0.30, "expected slightly above 0.25, got {ox}");

        // Saturates cleanly to 1.0 at outer_deadzone.
        let (fx, fy) = apply_stick_curve(0.95, 0.0, &cfg);
        assert_eq!(fy, 0.0);
        assert!((fx - 1.0).abs() < 1e-6);
    }

    #[test]
    fn profile_serde_json_round_trip_and_labels() {
        let profile = ControllerErgonomicsProfile {
            rumble: RumbleConfig {
                enabled: true,
                intensity_pct: 75,
                ui_haptics: HapticUiStrength::Low,
            },
            left_stick: StickCurveConfig {
                inner_deadzone: 0.15,
                outer_deadzone: 0.92,
                anti_deadzone: 0.10,
                curve: StickResponseCurve::Wide,
            },
            right_stick: StickCurveConfig {
                inner_deadzone: 0.08,
                outer_deadzone: 0.98,
                anti_deadzone: 0.05,
                curve: StickResponseCurve::ExtraWide,
            },
            left_trigger: DualStageTriggerConfig {
                soft_pull_threshold: 0.20,
                full_pull_threshold: 0.85,
                hair_trigger_release_delta: 0.06,
                mode: TriggerResponseMode::HairTrigger,
            },
            right_trigger: DualStageTriggerConfig {
                soft_pull_threshold: 0.30,
                full_pull_threshold: 0.90,
                hair_trigger_release_delta: 0.10,
                mode: TriggerResponseMode::HipFireExclusive,
            },
            thumbstick_led: ThumbstickLedPreset::StaticRgb {
                r: 255,
                g: 64,
                b: 128,
                brightness_pct: 80,
            },
        };

        let json = profile.to_json().expect("serialize profile");
        let restored = ControllerErgonomicsProfile::from_json(&json).expect("deserialize profile");
        assert_eq!(restored, profile);

        // Empty JSON object falls back cleanly to defaults.
        let defaults = ControllerErgonomicsProfile::from_json("{}").expect("default json");
        assert_eq!(defaults, ControllerErgonomicsProfile::default());

        // Labels exist and differ between en and zh-CN.
        for s in HapticUiStrength::ALL {
            assert!(!s.label(false).is_empty());
            assert!(!s.label(true).is_empty());
            assert_ne!(s.label(false), s.label(true));
        }
        for m in TriggerResponseMode::ALL {
            assert!(!m.label(false).is_empty());
            assert!(!m.label(true).is_empty());
            assert_ne!(m.label(false), m.label(true));
        }
        for c in StickResponseCurve::ALL {
            assert!(!c.label(false).is_empty());
            assert!(!c.label(true).is_empty());
            assert_ne!(c.label(false), c.label(true));
        }
        for led in [
            ThumbstickLedPreset::Off,
            ThumbstickLedPreset::StaticRgb {
                r: 0,
                g: 0,
                b: 0,
                brightness_pct: 50,
            },
            ThumbstickLedPreset::BatteryIndicator,
            ThumbstickLedPreset::FollowTheme,
        ] {
            assert!(!led.label(false).is_empty());
            assert!(!led.label(true).is_empty());
            assert_ne!(led.label(false), led.label(true));
        }
        assert_ne!(
            ControllerErgonomicsProfile::section_title(false),
            ControllerErgonomicsProfile::section_title(true)
        );
        assert_ne!(
            ControllerErgonomicsProfile::rumble_label(false),
            ControllerErgonomicsProfile::rumble_label(true)
        );
        assert_ne!(
            ControllerErgonomicsProfile::ui_haptics_label(false),
            ControllerErgonomicsProfile::ui_haptics_label(true)
        );
        assert_ne!(
            ControllerErgonomicsProfile::left_stick_label(false),
            ControllerErgonomicsProfile::left_stick_label(true)
        );
        assert_ne!(
            ControllerErgonomicsProfile::right_stick_label(false),
            ControllerErgonomicsProfile::right_stick_label(true)
        );
        assert_ne!(
            ControllerErgonomicsProfile::left_trigger_label(false),
            ControllerErgonomicsProfile::left_trigger_label(true)
        );
        assert_ne!(
            ControllerErgonomicsProfile::right_trigger_label(false),
            ControllerErgonomicsProfile::right_trigger_label(true)
        );
        assert_ne!(
            ControllerErgonomicsProfile::thumbstick_led_label(false),
            ControllerErgonomicsProfile::thumbstick_led_label(true)
        );
    }

    #[test]
    fn w52_hair_full_release_above_threshold_requires_new_movement() {
        let cfg = DualStageTriggerConfig {
            mode: TriggerResponseMode::HairTrigger, ..Default::default()
        };
        let mut left = DualStageTriggerState::new(cfg);
        let mut right = DualStageTriggerState::new(cfg);
        assert!(left.evaluate(1.0).full_active);
        assert!(right.evaluate(1.0).full_active);
        for a in [0.91, 0.91, 0.91, 0.905, 0.905, 0.94] {
            assert!(!left.evaluate(a).full_active);
            assert!(right.evaluate(1.0).full_active);
        }
        assert!(left.evaluate(1.0).full_active);
        assert!(!left.evaluate(0.91).full_active);
        assert!(!left.evaluate(0.89).full_active);
        assert!(left.evaluate(0.91).full_active);
        assert!(!right.evaluate(0.91).full_active);
        right.reset();
        assert!(right.evaluate(0.91).full_active);
        left.evaluate(1.0);
        assert!(!left.evaluate(0.91).full_active);
        left.set_config(cfg);
        assert!(left.evaluate(0.91).full_active);
    }

    #[test]
    fn hair_trigger_reengages_at_full_deflection_near_top() {
        let cfg = DualStageTriggerConfig {
            soft_pull_threshold: 0.25,
            full_pull_threshold: 0.90,
            hair_trigger_release_delta: 0.10,
            mode: TriggerResponseMode::HairTrigger,
        };
        let mut st = DualStageTriggerState::new(cfg);

        // Pull straight to 1.0 -> soft & full active.
        assert_eq!(
            st.evaluate(1.0),
            TriggerOutput {
                soft_active: true,
                full_active: true
            }
        );
        // Release by exactly delta to 0.90 -> soft releases with trough = 0.90.
        assert_eq!(
            st.evaluate(0.90),
            TriggerOutput {
                soft_active: false,
                full_active: false
            }
        );
        // Pulling back to 1.0 must reliably re-engage soft even with f32 rounding.
        assert_eq!(
            st.evaluate(1.0),
            TriggerOutput {
                soft_active: true,
                full_active: true
            }
        );
    }

    #[test]
    fn dual_stage_config_clamps_inverted_and_non_finite_thresholds() {
        let inverted = DualStageTriggerConfig {
            soft_pull_threshold: 0.95,
            full_pull_threshold: 0.50,
            hair_trigger_release_delta: f32::NAN,
            mode: TriggerResponseMode::SimpleThreshold,
        }
        .clamped();
        assert!(inverted.soft_pull_threshold <= inverted.full_pull_threshold);
        assert_eq!(inverted.full_pull_threshold, FULL_PULL_MIN);
        assert_eq!(inverted.soft_pull_threshold, FULL_PULL_MIN);
        assert!(inverted.hair_trigger_release_delta.is_finite());

        let non_finite = DualStageTriggerConfig {
            soft_pull_threshold: f32::NEG_INFINITY,
            full_pull_threshold: f32::INFINITY,
            hair_trigger_release_delta: -5.0,
            mode: TriggerResponseMode::HipFireExclusive,
        }
        .clamped();
        assert!(non_finite.soft_pull_threshold.is_finite());
        assert!(non_finite.full_pull_threshold.is_finite());
        assert_eq!(non_finite.hair_trigger_release_delta, HAIR_TRIGGER_DELTA_MIN);
    }

    #[test]
    fn stick_curve_normalizes_negative_zero_and_extreme_deadzone_configs() {
        let cfg = StickCurveConfig {
            inner_deadzone: 0.99,
            outer_deadzone: 0.01,
            anti_deadzone: -0.0,
            curve: StickResponseCurve::Linear,
        }
        .clamped();
        assert_eq!(cfg.inner_deadzone, STICK_INNER_DEADZONE_MAX);
        assert!(cfg.outer_deadzone >= cfg.inner_deadzone + STICK_DEADZONE_MIN_SPAN);
        assert!(cfg.anti_deadzone.is_sign_positive());

        let (ox, oy) = apply_stick_curve(0.8, -0.0, &StickCurveConfig::default());
        assert!(ox > 0.0);
        assert_eq!(oy, 0.0);
        assert!(oy.is_sign_positive());
    }

    #[cfg(not(windows))]
    #[test]
    fn missing_acks_expire_without_claiming_motor_movement() {
        use super::PulseFeedback::*;
        use std::time::Duration;
        assert_eq!(Requested.observed(Duration::ZERO), Some(Requested));
        assert_eq!(Requested.observed(Duration::from_secs(2)), Some(NotDelivered));
        assert_eq!(DriverAccepted.observed(Duration::from_secs(2)), Some(DriverAccepted));
        assert_eq!(DriverAccepted.observed(Duration::from_secs(8)), None);
    }

    #[test]
    fn diagnostic_pulse_is_bounded_and_uses_both_configured_motor_scales() {
        let cfg = RumbleConfig { intensity_pct: 50, ..Default::default() };
        assert_eq!(cfg.test_motors(true), (0x2000, 0x2000));
        assert_eq!(cfg.test_motors(false), (0, 0));
        assert_eq!(RumbleConfig { enabled: false, ..cfg }.test_motors(true), (0, 0));
        assert_eq!(RumbleConfig { intensity_pct: 255, ..cfg }.test_motors(true), (0x4000, 0x4000));
        assert!(RumbleConfig::TEST_PULSE_MS <= 150);
    }

    #[test]
    fn target_replacement_preserves_all_paddles_and_rumble_gain_without_binding_external_twins() {
        use crate::pads::{LauncherPadFrame, LauncherPadSample};
        use crate::pads::reorder::{
            ControllerSlotManager, DiscoveredDevice, InputSourceKind, Paddle, PaddleAction,
            PaddleConfig, PaddleMapping, PhysicalDeviceKey, TransportKind, neutral_sample,
        };
        let mut bindings = PaddleConfig::default();
        let per_game = PaddleMapping::new(PaddleAction::L3, PaddleAction::Rb, PaddleAction::X, PaddleAction::B);
        bindings.set_app_override(42, per_game).unwrap();
        let mut profile = ControllerErgonomicsProfile::default();
        profile.rumble = RumbleConfig { enabled: true, intensity_pct: 37, ui_haptics: HapticUiStrength::Low };
        let saved = (bindings.to_json().unwrap(), profile.to_json().unwrap());
        let faces = [
            (0x28de, 0x1205, "sdl-1-1#ip=odin-0", "deck-uhid", InputSourceKind::Sdl3),
            (0x054c, 0x0ce6, "linux-event3-7#ip=odin-0", "ds5", InputSourceKind::Evdev),
            // Standalone Xbox without a verified composite is not the same physical key.
            (0x045e, 0x028e, "sdl-3-8#hw=6162", "xb360", InputSourceKind::Sdl3),
        ];
        let mut manager = ControllerSlotManager::default();
        for (i, (vendor_id, product_id, id, name, source)) in faces.into_iter().enumerate() {
            let stream_id = i as u32 + 1;
            let physical_key = PhysicalDeviceKey::from_hardware(vendor_id, product_id, Some(id), name);
            let device = DiscoveredDevice {
                stream_id, physical_key, name: name.into(), vendor_id, product_id,
                transport: TransportKind::Unknown, source, device_path: Some(id.into()),
            };
            let change = manager.reconcile(&[device]);
            assert_eq!(change.slots[0].stream_id, stream_id);
            assert_eq!(change.connected_keys.len(), usize::from(i != 1));
            if i != 0 { assert_eq!(change.disconnect_releases, [neutral_sample(stream_id - 1)]); }
            let mut frame = LauncherPadFrame { connected: 1, pads: vec![neutral_sample(stream_id)] };
            manager.filter_frame(&mut frame);
            let restored = PaddleConfig::from_json(&saved.0).unwrap();
            let rumble = ControllerErgonomicsProfile::from_json(&saved.1).unwrap().rumble;
            let map = restored.effective_mapping(42).unwrap();
            for (i, paddle) in Paddle::ALL.into_iter().enumerate() {
                let pressed = std::array::from_fn(|j| j == i);
                frame.pads[0] = LauncherPadSample { id: stream_id, ..Default::default() };
                map.apply_to_sample(&mut frame.pads[0], pressed);
                manager.filter_frame(&mut frame);
                assert_eq!(frame.pads[0].buttons, per_game.get(paddle).xinput_bit());
            }
            assert!(restored.effective_mapping(0).is_none());
            assert_eq!(rumble, profile.rumble);
            assert_eq!(rumble.test_motors(true), (6062, 6062));
            assert_eq!(rumble.test_motors(false), (0, 0));
            assert_eq!(rumble.scale_motor(150), 56);
        }
    }

    #[test]
    fn rumble_motor_scaling_boundary_values() {
        let zero_pct = RumbleConfig {
            enabled: true,
            intensity_pct: 0,
            ui_haptics: HapticUiStrength::Off,
        };
        assert_eq!(zero_pct.scale_motor(u16::MAX), 0);
        assert_eq!(zero_pct.scale_motor(0), 0);

        let full = RumbleConfig {
            enabled: true,
            intensity_pct: 255,
            ui_haptics: HapticUiStrength::High,
        };
        assert_eq!(full.scale_motor(0), 0);
        assert_eq!(full.scale_motor(1), 1);
        assert_eq!(full.scale_motor(u16::MAX), u16::MAX);
    }
}

#[cfg(test)]
#[test]
fn w53_sleep_reconnect_and_gain_restore_dont_replay_or_wake_idle_input() {
    use std::sync::atomic::{AtomicU64, Ordering};

    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let hot = Duration::from_millis(250);
    let revision = AtomicU64::new(1);
    let cfg = RumbleConfig { intensity_pct: 30, ..Default::default() };
    let permit_for = |config| {
        let stamp = revision.load(Ordering::Acquire);
        DiagnosticGainPermit::capture(stamp, stamp, true, config)
    };
    let scope = |generation, born, permit| DiagnosticPulseScope {
        name: "Same model".into(),
        backend: "SDL3",
        transport: super::ConnectionKind::Wired,
        ids: (1, 2),
        generation: Some((generation, born)),
        permit,
    };
    let old_gain = permit_for(cfg).unwrap();
    let mut queue = InstancePulses::default();
    let old = queue.request_inner("reader-a", at(0), Some(scope(7, at(0), old_gain))).unwrap();
    assert_eq!(queue.take(at(0)).get("reader-a"), Some(&old));
    let waiting = queue.request_inner("reader-b", at(1), Some(scope(8, at(1), old_gain))).unwrap();
    // Legacy Identify is deliberately not canceled at sleep; its original
    // age still expires without reader progress. Do not alter that contract.
    let identify = queue.request_inner("legacy", at(1), None).unwrap();

    let mut old_idle = super::idle::Activity::default();
    old_idle.observe(at(2), true);
    assert!(old_idle.is_recent(at(3), hot));
    old_idle.reset();
    queue.cancel_scoped_for_sleep();
    advance_gain_revision(&revision);
    assert!(permit_for(RumbleConfig { intensity_pct: 0, ..cfg }).is_none());
    advance_gain_revision(&revision);
    let restored = permit_for(cfg).unwrap();
    assert_eq!(restored.motors, old_gain.motors);
    assert_ne!(restored, old_gain);

    assert!(queue.active_for("legacy", identify, at(2000)));
    assert!(!queue.active_for("legacy", identify, at(2001)));
    assert!(queue.take(at(2001)).is_empty());
    queue.record(old, true, at(2001));
    queue.record(waiting, true, at(2001));
    queue.record(identify, true, at(2001));
    for id in ["reader-a", "reader-b", "legacy"] {
        assert_eq!(queue.feedback(id, at(2001)), Some(PulseFeedback::NotDelivered));
    }
    assert!(!old_idle.is_recent(at(2001), hot));

    let mut replacement_idle = super::idle::Activity::default();
    replacement_idle.observe(at(2001), false);
    let next = queue.request_inner("reader-c", at(2002), Some(scope(9, at(2001), restored))).unwrap();
    assert!(next > old && next > waiting);
    assert_eq!(queue.take(at(2002)), [("reader-c".to_owned(), next)].into_iter().collect());
    assert!(queue.source_with_motors(old, at(2002), restored.motors).is_none());
    queue.record(next, true, at(2002)); // Synthetic driver acknowledgment, not a physical input.
    assert_eq!(queue.accepted_entry(next, at(2002)).map(|(id, _)| id), Some("reader-c"));
    replacement_idle.observe(at(2002), false);
    assert_eq!(replacement_idle.last_input(), None);
    assert!(!replacement_idle.is_recent(at(2002), hot));
    replacement_idle.observe(at(2003), true); // An actual input edge in the synthetic reader.
    assert!(replacement_idle.is_recent(at(2003), hot));
    assert!(!replacement_idle.is_recent(at(2253), hot));
}

#[cfg(test)]
#[test]
fn m49s_fast_sleep_reopened_identical_route_keeps_old_worker_and_new_idle_edge_separate() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let id = "reused-input-id";
    let motors = (0x4000, 0x2000);
    let scope = |born| DiagnosticPulseScope {
        name: "Twin".into(), backend: "SDL3", transport: super::ConnectionKind::Wired,
        ids: (1, 2), generation: Some((7, born)),
        permit: DiagnosticGainPermit { revision: 1, motors },
    };
    let mut queue = InstancePulses::default();
    let old = queue.request_inner(id, start, Some(scope(start))).unwrap();
    let old_ticket = DiagnosticPulseTicket { id: id.into(), stamp: old, requested_at: start };
    assert_eq!(queue.take(start)[id], old);

    // The actual queue and original per-open motor ledger are separate. A
    // synthetic worker has accepted the old effect, and still owns its cleanup.
    let mut original = AcceptedMotor::default();
    let original_cursor = original.cursor();
    let MotorWrite::Accepted(Some(original_serial)) = original.write_pending_evdev(
        original_cursor, MotorSource::Diagnostic(old), motors, 150, at(1), || Some(at(1)),
    ) else { panic!("original worker acceptance"); };
    queue.record(old, true, at(1));
    assert!(queue.accepted_entry(old, at(1)).is_some());
    assert!(original.owns_evdev(original_serial, at(1)));

    let mut activity = super::idle::Activity::default();
    activity.observe(at(2), true);
    let hot = Duration::from_millis(250);
    assert!(activity.is_recent(at(3), hot));
    activity.reset();
    queue.cancel_scoped_for_sleep();
    original.revoke_evdev(|stamp| queue.accepted_entry(stamp, at(3)).is_some());
    assert!(!original.owns_evdev(original_serial, at(3)));
    original.retire();

    // Rapid resume: same level on reacquisition is not a new physical edge.
    activity.observe(at(4), true);
    assert_eq!(activity.last_input(), None);
    assert!(!activity.is_recent(at(4), hot));

    let born = at(4);
    // Same route identifier, same VID/PID and wrapped/reused generation
    // number, but a different per-open birth. The old ticket is retired and
    // the 350 ms physical cooldown is measured from the actual old admission.
    assert!(queue.request_inner(id, at(349), Some(scope(born))).is_none());
    queue.record(old, true, at(349));
    assert!(queue.accepted_entry(old, at(349)).is_none());
    assert!(!queue.cancel_ticket(&old_ticket));
    assert_eq!(queue.feedback(id, at(349)), Some(PulseFeedback::NotDelivered));
    assert!(queue.take(at(349)).is_empty());

    let ready = at(350);
    let fresh = queue.request_inner(id, ready, Some(scope(born))).unwrap();
    let fresh_ticket = DiagnosticPulseTicket { id: id.into(), stamp: fresh, requested_at: ready };
    assert!(fresh > old);
    assert_eq!(queue.take(ready)[id], fresh);
    assert!(!queue.cancel_ticket(&old_ticket));
    queue.record(old, true, ready);
    assert!(queue.ticket_entry(&fresh_ticket).unwrap().pending(ready));

    // Both opened workers may have the same serial/cursor numbers. Only the
    // originating object may erase its old effect, or process its late upload.
    let mut reopened = AcceptedMotor::default();
    let cursor = reopened.cursor();
    assert_eq!(cursor, original_cursor);
    let MotorWrite::Accepted(Some(serial)) = reopened.write_pending_evdev(
        cursor, MotorSource::Diagnostic(fresh), motors, 150, ready, || Some(ready),
    ) else { panic!("fresh worker acceptance"); };
    assert_eq!(serial, original_serial);
    queue.record(fresh, true, ready);
    original.finish_evdev(original_serial);
    assert_eq!(original.write_pending_evdev(
        original_cursor, MotorSource::Diagnostic(old), motors, 150, ready,
        || panic!("retired worker must never play after the new open"),
    ), MotorWrite::Blocked);
    queue.record(old, false, ready);
    assert!(queue.accepted_entry(old, ready).is_none());
    assert_eq!(queue.accepted_entry(fresh, ready).map(|(route, _)| route), Some(id));
    assert_eq!(reopened.evdev_motors(serial, ready), Some(motors));

    activity.observe(ready, true);
    assert_eq!(activity.last_input(), None, "receipt does not create an input edge");
    activity.observe(at(351), false);
    activity.observe(at(352), true);
    assert!(activity.is_recent(at(352), hot));
    assert!(!activity.is_recent(at(602), hot));
}

#[cfg(test)]
#[test]
fn m49s_reconnect_same_generation_number_new_birth_retires_claim_before_cooldown() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let scope = |born| DiagnosticPulseScope {
        name: "Twin".into(), backend: "SDL3", transport: super::ConnectionKind::Wired,
        ids: (1, 2), generation: Some((7, born)),
        permit: DiagnosticGainPermit { revision: 1, motors: (0x4000, 0x2000) },
    };
    let mut queue = InstancePulses::default();
    let old = queue.request_inner("same", start, Some(scope(start))).unwrap();
    assert_eq!(queue.take(start)["same"], old);
    let born = at(5);
    // No global sleep cancellation here: the exact replacement scope must
    // retire the claimed receipt even before its same-ID cooldown permits a
    // new diagnostic. Neither gain nor the generation number changed.
    assert!(queue.request_inner("same", at(349), Some(scope(born))).is_none());
    queue.record(old, true, at(349));
    assert!(queue.accepted_entry(old, at(349)).is_none());
    assert_eq!(queue.feedback("same", at(349)), Some(PulseFeedback::NotDelivered));
    let fresh = queue.request_inner("same", at(350), Some(scope(born))).unwrap();
    assert_eq!(queue.take(at(350))["same"], fresh);
    queue.record(old, true, at(350));
    assert_eq!(queue.feedback("same", at(350)), Some(PulseFeedback::Requested));
    queue.record(fresh, true, at(351));
    assert!(queue.accepted_entry(fresh, at(351)).is_some());
    assert!(queue.take(at(351)).is_empty());
}

#[cfg(test)]
#[test]
fn m54s_overlapping_haptics_keep_device_and_sleep_boundaries() {
    use crate::vpad::LinkRecovery;
    use std::{cell::RefCell, sync::Mutex};
    use super::{HapticIntent, HapticOrigin, HapticQueue, HapticSide, TouchpadHaptic};

    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let route = |id: &str| Some(id.to_owned());
    let keyboard_revision = super::OSK_HAPTIC_REVISION.load(std::sync::atomic::Ordering::Acquire);
    let ui = HapticIntent {
        side: HapticSide::Left, kind: TouchpadHaptic::PressClick, origin: HapticOrigin::GlobalUi,
    };
    let key = HapticIntent {
        side: HapticSide::Right, kind: TouchpadHaptic::KeyCross,
        origin: HapticOrigin::Keyboard(HapticUiStrength::Low, keyboard_revision),
    };
    let mailbox = Mutex::new(HapticQueue::default());
    let (mut first, mut second) = (AcceptedMotor::default(), AcceptedMotor::default());
    let (mut game_a, mut game_b) = (LinkRecovery::default(), LinkRecovery::default());
    game_a.game_scope(42, Some((1, 7)));
    game_b.game_scope(43, Some((1, 7)));
    let log = RefCell::new(Vec::new());
    let record = |tag, ms, motors, len| log.borrow_mut().push((tag, ms, motors, len));
    let scale = |pct| move |(a, b)| {
        super::scale_rumble_motors(RumbleConfig { intensity_pct: pct, ..Default::default() }, true, a, b)
    };
    let raw = (1000, 2000);
    let (ta, ma, true) = game_a.observe_game(Some((raw, true)), (0, 0, 0), scale(50)).unwrap() else { panic!() };
    let sa = MotorSource::Game { origin: 1, ticket: ta };
    let (tb, mb, true) = game_b.observe_game(Some((raw, true)), (0, 0, 0), scale(50)).unwrap() else { panic!() };
    let sb = MotorSource::Game { origin: 2, ticket: tb };
    for (motor, source, signal, tag, motors) in [
        (&mut first, sa, game_a.owner_signal(), "A-game", ma),
        (&mut second, sb, game_b.owner_signal(), "B-game", mb),
    ] {
        assert!(motor.write(source, MotorTransport::Sdl, motors, 120, at(0), || {
            record(tag, 0, motors, 120);
            Some(at(0))
        }).accepted());
        motor.bind_game(source, signal.unwrap());
    }
    // Independent controller B's game effect is allowed to overlap A's UI motor.
    let cursor_a = first.cursor();
    let play = |motor: &mut AcceptedMotor, tag, ms, intent: HapticIntent| {
        let generation = mailbox.lock().unwrap().generation;
        let playback = intent.prepare(HapticUiStrength::High, keyboard_revision, generation).unwrap();
        let (l, r, len) = playback.motors;
        assert!(playback.submit_in(&mailbox, || motor.write(MotorSource::Other,
            MotorTransport::Sdl, (l, r), len, at(ms), || {
                record(tag, ms, (l, r), len);
                Some(at(ms))
            }).accepted()));
        playback
    };
    mailbox.lock().unwrap().bind(route("A"));
    let old_ui = play(&mut first, "A-ui", 1, ui);
    let old_key = play(&mut first, "A-key", 2, key);
    assert!(game_a.prepare_game_poll((0, 0, 0), true));
    assert!(second.can_refresh_game(sb, at(2)));
    assert_eq!(first.write_pending_evdev(cursor_a, sa, ma, 120, at(3),
        || panic!("old A driver upload must not replace accepted UI")), MotorWrite::Blocked);
    first.reconcile_game(at(3), |_, _| None, |_, _| panic!("game A stop cannot replace A keyboard"));

    // Switch the current input to B, then change Off/On without a reader poll.
    {
        let mut q = mailbox.lock().unwrap();
        q.bind(route("B"));
        let stale_b = ui.prepare(HapticUiStrength::High, keyboard_revision, q.generation).unwrap();
        assert!(key.prepare(HapticUiStrength::Off, keyboard_revision, q.generation).is_none());
        q.retire_all(); // same mailbox primitive used by global Off and sleep
        drop(q);
        for stale in [old_ui, old_key, stale_b] {
            assert!(!stale.submit_in(&mailbox, || panic!("retired route or gain reached the driver")));
        }
    }
    assert!(game_b.prepare_game_poll((1, 0, 0), false));
    assert!(game_b.observe_game(Some((raw, true)), (1, 0, 0), scale(0)).is_none());
    second.reconcile_game(at(4), |_, k| game_b.game_motors(k), |m, d| {
        record("B-zero-rejected", 4, m, d);
        false
    });
    assert!(game_b.prepare_game_poll((1, 0, 0), true));
    assert!(game_b.observe_game(Some((raw, false)), (1, 0, 0), scale(75)).is_none());
    let (fresh, motors, true) = game_b.observe_game(Some((raw, true)), (1, 0, 0), scale(75)).unwrap() else { panic!() };
    let fresh = MotorSource::Game { origin: 2, ticket: fresh };
    assert_ne!(fresh, sb);
    assert!(second.write(fresh, MotorTransport::Sdl, motors, 120, at(5), || {
        record("B-fresh", 5, motors, 120);
        Some(at(5))
    }).accepted());
    second.bind_game(fresh, game_b.owner_signal().unwrap());
    second.reconcile_game(at(21), |_, k| game_b.game_motors(k), |_, _| panic!("old zero retry touched new game"));

    let asleep = ui.prepare(HapticUiStrength::High, keyboard_revision, mailbox.lock().unwrap().generation).unwrap();
    mailbox.lock().unwrap().retire_all();
    assert!(game_b.stop_rumble());
    second.reconcile_game(at(22), |_, k| game_b.game_motors(k), |m, d| {
        record("B-suspend", 22, m, d);
        true
    });
    second.reconcile_game(at(125), |_, _| Some(raw), |_, _| panic!("deadline emitted a second zero"));
    assert!(game_b.observe_game(Some((raw, false)), (1, 0, 0), scale(75)).is_none());
    assert!(!asleep.submit_in(&mailbox, || panic!("pre-suspend claim survived on same B")));
    let _ = play(&mut second, "B-post-wake", 126, ui);
    second.release_sdl(at(154), |_| false, || panic!("natural UI deadline is not an explicit stop"));
    assert!(second.lease.is_none());

    assert_eq!(log.into_inner(), [
        ("A-game", 0, (500, 1000), 120), ("B-game", 0, (500, 1000), 120),
        ("A-ui", 1, (0x8500, 0), 28), ("A-key", 2, (0, 4301), 14),
        ("B-zero-rejected", 4, (0, 0), 0), ("B-fresh", 5, (750, 1500), 120),
        ("B-suspend", 22, (0, 0), 0), ("B-post-wake", 126, (0x8500, 0), 28),
    ]);
}
