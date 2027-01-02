//! Steam Game Mode gyroscope / motion-control configuration, zero-drift bias
//! calibration, and deterministic IMU-to-input processing.
//!
//! This module is intentionally pure and platform-independent so it can be
//! driven by SDL3, evdev, or synthetic test frames and degrades gracefully
//! with [`GyroError::NoImuSensor`] / [`GyroOutput::NoImuSensor`] on controllers
//! that do not expose an IMU (such as virtual Xbox 360 / XInput gamepads).

use std::fmt;

/// Linux INPUT_PROP_ACCELEROMETER rotation resolution is units per degree/second.
#[cfg(any(not(windows), test))]
pub(super) fn evdev_rate(value: i32, resolution: i32) -> Option<f32> {
    (resolution > 0).then(|| value as f32 / resolution as f32)
}

/// SDL reports angular speed in rad/s. A successful accelerometer call alone
/// is not a gyro sample: never train a zero bias from a missing/invalid axis.
pub(super) fn sdl_motion_frame(
    has_accel: bool, accel: [f32; 3], has_gyro: bool, gyro_rad_s: [f32; 3],
) -> Option<([f32; 3], [f32; 3])> {
    (has_gyro && gyro_rad_s.iter().all(|v| v.is_finite() && v.to_degrees().is_finite()))
        .then(|| (if has_accel && accel.iter().all(|v| v.is_finite()) { accel } else { [0.0; 3] }, gyro_rad_s))
}

/// Minimum allowed gyro sensitivity multiplier.
pub const MIN_SENSITIVITY: f32 = 0.1;
/// Maximum allowed gyro sensitivity multiplier.
pub const MAX_SENSITIVITY: f32 = 5.0;
/// Default gyro sensitivity multiplier.
pub const DEFAULT_SENSITIVITY: f32 = 1.0;

/// Minimum allowed angular-rate deadzone in degrees per second.
pub const MIN_DEADZONE_DEG_S: f32 = 0.0;
/// Maximum allowed angular-rate deadzone in degrees per second.
pub const MAX_DEADZONE_DEG_S: f32 = 45.0;
/// Default angular-rate deadzone in degrees per second.
pub const DEFAULT_DEADZONE_DEG_S: f32 = 1.5;

/// Default analog trigger pull threshold (`0.0..=1.0`) for trigger-gated gyro.
pub const DEFAULT_TRIGGER_THRESHOLD: f32 = 0.25;
/// Default angular rate (`deg/s`) producing full stick deflection (`±1.0`) at sensitivity `1.0`.
pub const DEFAULT_STICK_FULL_SCALE_DEG_S: f32 = 90.0;
/// Default mouse counts emitted per degree of rotation at sensitivity `1.0`.
pub const DEFAULT_MOUSE_COUNTS_PER_DEG: f32 = 1.0;
/// Default angular-rate threshold (`deg/s`) for D-pad activation after deadzone.
pub const DEFAULT_DPAD_THRESHOLD_DEG_S: f32 = 15.0;

/// Maximum `dt_secs` accepted by [`GyroProcessor::step`] to prevent large jumps on frame stalls.
pub const MAX_DT_SECS: f32 = 0.25;
/// Maximum absolute mouse delta magnitude per step.
pub const MAX_MOUSE_DELTA: f32 = 10_000.0;

/// Default number of stationary samples required to complete zero-drift calibration.
pub const DEFAULT_CALIBRATION_SAMPLES: usize = 120;
/// Default angular-rate threshold (`deg/s`) above which a calibration frame is rejected as a motion spike.
pub const DEFAULT_MOTION_SPIKE_THRESHOLD_DEG_S: f32 = 15.0;

/// Maximum three-axis span of an accepted calibration window, independent of
/// the user's output deadzone. Bound the total excursion by the default deadzone
/// so a changing rate cannot train a mean that produces stationary drift.
const MAX_CALIBRATION_WINDOW_SPAN_DEG_S: f64 = DEFAULT_DEADZONE_DEG_S as f64;
/// A stable turn has zero span, but it is not a zero-rate estimate. Use the
/// same fixed near-rest envelope as the native Odin gravity-checked path,
/// independent of output sensitivity, the user deadzone, or the spike filter.
pub(super) const MAX_ZERO_RATE_DEG_S: f32 = DEFAULT_DEADZONE_DEG_S;

/// Steam Deck Game Mode gyro output behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum GyroBehavior {
    #[default]
    Off,
    AsRightStick,
    AsLeftStick,
    AsMouse,
    AsDpad,
}

impl GyroBehavior {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::AsRightStick => "As Joystick (Right)",
            Self::AsLeftStick => "As Joystick (Left)",
            Self::AsMouse => "As Mouse",
            Self::AsDpad => "Directional Pad",
        }
    }

    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// Steam Deck Game Mode gyro activation gating mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum GyroActivation {
    #[default]
    AlwaysOn,
    LeftTriggerPull,
    RightTriggerPull,
    StickTouch,
    BackPaddle,
    ButtonHold,
    /// The assigned physical button must be observed released, not merely
    /// absent from an unavailable or stale sample.
    ButtonNotHeld,
}

impl GyroActivation {
    pub const fn requires_button(self) -> bool {
        matches!(self, Self::ButtonHold | Self::ButtonNotHeld)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::AlwaysOn => "Always On",
            Self::LeftTriggerPull => "Left Trigger Full/Soft Pull",
            Self::RightTriggerPull => "Right Trigger Full/Soft Pull",
            Self::StickTouch => "Thumbstick Touch",
            Self::BackPaddle => "Back Grip Paddle",
            Self::ButtonHold => "Button Hold",
            Self::ButtonNotHeld => "Released",
        }
    }
}

/// The single standard buttons observable in the unremapped physical sample.
/// Guide, synthetic rear buttons, combos and reserved bits are deliberately absent.
pub fn activation_buttons() -> &'static [(&'static str, u16)] {
    &[
        ("A", 0x1000), ("B", 0x2000), ("X", 0x4000), ("Y", 0x8000),
        ("L1", 0x0100), ("R1", 0x0200), ("L3", 0x0040), ("R3", 0x0080),
        ("View", 0x0020), ("Menu", 0x0010),
        ("D-Pad Up", 0x0001), ("D-Pad Down", 0x0002),
        ("D-Pad Left", 0x0004), ("D-Pad Right", 0x0008),
    ]
}

fn valid_activation_button(mask: u16) -> bool {
    activation_buttons().iter().any(|&(_, physical)| physical == mask)
}

/// Physical orientation frame mapping device IMU axes `[x, y, z]` (pitch, yaw,
/// roll in `deg/s`, right-handed SDL3 convention) into 2D aim axes `(aim_x, aim_y)`
/// where `+aim_x` is right and `+aim_y` is up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub enum GyroOrientation {
    /// Portrait-oriented handheld (body X/Y rotated 90 degrees relative to landscape).
    HandheldPortrait,
    /// Standard horizontal handheld (Steam Deck / ROG Ally / Odin in landscape).
    #[default]
    HandheldLandscape,
    /// Separate controller held flat on a desk or lap (roll steers horizontally).
    ControllerFlat,
}

impl GyroOrientation {
    pub const fn label(self) -> &'static str {
        match self {
            Self::HandheldPortrait => "Handheld (Portrait)",
            Self::HandheldLandscape => "Handheld (Landscape)",
            Self::ControllerFlat => "Controller (Flat)",
        }
    }

    /// Project corrected body-frame angular velocity `[x, y, z]` (`deg/s`)
    /// into screen-aligned `(aim_x, aim_y)` (`+aim_x` right, `+aim_y` up).
    pub fn project(self, rate_deg_s: [f32; 3]) -> (f32, f32) {
        let [x, y, z] = rate_deg_s;
        match self {
            Self::HandheldLandscape => (sanitize_finite(-y), sanitize_finite(x)),
            Self::HandheldPortrait => (sanitize_finite(x), sanitize_finite(y)),
            Self::ControllerFlat => (sanitize_finite(-z), sanitize_finite(x)),
        }
    }
}

/// Per-axis inversion toggles for gyro output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct AxisInversion {
    pub invert_x: bool,
    pub invert_y: bool,
}

impl AxisInversion {
    pub fn apply(self, x: f32, y: f32) -> (f32, f32) {
        let ox = if self.invert_x { -x } else { x };
        let oy = if self.invert_y { -y } else { y };
        (sanitize_finite(ox), sanitize_finite(oy))
    }
}

/// Complete Steam Game Mode gyroscope configuration.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct GyroConfig {
    pub behavior: GyroBehavior,
    pub activation: GyroActivation,
    /// A single unremapped physical button bit; zero means unbound.
    pub activation_button_mask: u16,
    pub orientation: GyroOrientation,
    pub inversion: AxisInversion,
    /// Sensitivity multiplier clamped to `0.1..=5.0`.
    pub sensitivity: f32,
    /// Radial angular-rate deadzone in `deg/s` (`0.0..=45.0`).
    pub deadzone_deg_s: f32,
    /// Analog trigger pull threshold (`0.05..=0.95`) for trigger-gated modes.
    pub trigger_threshold: f32,
    /// Angular rate (`deg/s`) producing full stick deflection at sensitivity `1.0`.
    pub stick_full_scale_deg_s: f32,
    /// Mouse counts emitted per degree of rotation at sensitivity `1.0`.
    pub mouse_counts_per_deg: f32,
    /// Angular rate threshold (`deg/s`) for `GyroBehavior::AsDpad`.
    pub dpad_threshold_deg_s: f32,
}

impl Default for GyroConfig {
    fn default() -> Self {
        Self {
            behavior: GyroBehavior::Off,
            activation: GyroActivation::AlwaysOn,
            activation_button_mask: 0,
            orientation: GyroOrientation::HandheldLandscape,
            inversion: AxisInversion::default(),
            sensitivity: DEFAULT_SENSITIVITY,
            deadzone_deg_s: DEFAULT_DEADZONE_DEG_S,
            trigger_threshold: DEFAULT_TRIGGER_THRESHOLD,
            stick_full_scale_deg_s: DEFAULT_STICK_FULL_SCALE_DEG_S,
            mouse_counts_per_deg: DEFAULT_MOUSE_COUNTS_PER_DEG,
            dpad_threshold_deg_s: DEFAULT_DPAD_THRESHOLD_DEG_S,
        }
    }
}

impl GyroConfig {
    pub(super) fn activation_active(self, trigger: GyroTriggerState) -> bool {
        (!self.activation.requires_button() || valid_activation_button(self.activation_button_mask))
            && (self.activation != GyroActivation::ButtonNotHeld
                || trigger.observed_button_mask == self.activation_button_mask)
            && trigger.is_active(self.activation, self.trigger_threshold)
    }

    /// Return a copy with all numeric fields sanitized against NaN/Inf and
    /// clamped into their documented valid ranges.
    pub fn clamped(self) -> Self {
        Self {
            behavior: self.behavior,
            activation: self.activation,
            activation_button_mask: if valid_activation_button(self.activation_button_mask) {
                self.activation_button_mask
            } else { 0 },
            orientation: self.orientation,
            inversion: self.inversion,
            sensitivity: sanitize_or_default(
                self.sensitivity,
                DEFAULT_SENSITIVITY,
                MIN_SENSITIVITY,
                MAX_SENSITIVITY,
            ),
            deadzone_deg_s: sanitize_or_default(
                self.deadzone_deg_s,
                DEFAULT_DEADZONE_DEG_S,
                MIN_DEADZONE_DEG_S,
                MAX_DEADZONE_DEG_S,
            ),
            trigger_threshold: sanitize_or_default(
                self.trigger_threshold,
                DEFAULT_TRIGGER_THRESHOLD,
                0.05,
                0.95,
            ),
            stick_full_scale_deg_s: sanitize_or_default(
                self.stick_full_scale_deg_s,
                DEFAULT_STICK_FULL_SCALE_DEG_S,
                10.0,
                720.0,
            ),
            mouse_counts_per_deg: sanitize_or_default(
                self.mouse_counts_per_deg,
                DEFAULT_MOUSE_COUNTS_PER_DEG,
                0.05,
                100.0,
            ),
            dpad_threshold_deg_s: sanitize_or_default(
                self.dpad_threshold_deg_s,
                DEFAULT_DPAD_THRESHOLD_DEG_S,
                1.0,
                180.0,
            ),
        }
    }
}

const MAX_CONFIG_BYTES: u64 = 16 * 1024;

pub(super) fn load_config(path: &std::path::Path) -> GyroConfig {
    use std::io::Read;
    let read = || -> Option<GyroConfig> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        if !meta.is_file() || meta.len() > MAX_CONFIG_BYTES { return None; }
        let file = std::fs::File::open(path).ok()?;
        if !file.metadata().ok()?.is_file() { return None; }
        let mut bytes = Vec::new();
        file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 > MAX_CONFIG_BYTES { return None; }
        serde_json::from_slice::<GyroConfig>(&bytes).ok().map(GyroConfig::clamped)
    };
    read().unwrap_or_default()
}

pub(super) fn save_config(path: &std::path::Path, config: GyroConfig) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind, Write};
    let parent = path.parent().ok_or_else(|| Error::from(ErrorKind::InvalidInput))?;
    std::fs::create_dir_all(parent)?;
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && !meta.is_file()
    {
        return Err(Error::from(ErrorKind::InvalidInput));
    }
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    let bytes = serde_json::to_vec_pretty(&config.clamped()).map_err(Error::other)?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map(|_| ()).map_err(|err| err.error)
}

/// Current activation-input state sampled alongside an IMU frame.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GyroTriggerState {
    /// Left analog trigger in `[0.0, 1.0]`.
    pub left_trigger: f32,
    /// Right analog trigger in `[0.0, 1.0]`.
    pub right_trigger: f32,
    /// Capacitive thumbstick or trackpad touch active.
    pub stick_touch: bool,
    /// Assigned back grip paddle pressed.
    pub back_paddle: bool,
    /// Assigned activation button held.
    pub button_hold: bool,
    /// Exact physical bit sampled for the configured activation. Zero is no
    /// observation; a default or another button is never a release proof.
    pub observed_button_mask: u16,
}

impl GyroTriggerState {
    /// Build a [`GyroTriggerState`] from a [`super::LiveInput`] snapshot.
    pub fn from_live_input(
        live: &super::LiveInput,
        stick_touch: bool,
        activation_button_mask: u16,
    ) -> Self {
        let observed_button_mask = if valid_activation_button(activation_button_mask) {
            activation_button_mask
        } else { 0 };
        Self {
            left_trigger: sanitize_clamp(live.lt, 0.0, 1.0),
            right_trigger: sanitize_clamp(live.rt, 0.0, 1.0),
            stick_touch,
            back_paddle: live.paddles.iter().any(|&p| p),
            button_hold: observed_button_mask != 0
                && (live.raw_buttons & observed_button_mask) == observed_button_mask,
            observed_button_mask,
        }
    }

    /// Evaluate whether the configured [`GyroActivation`] gate is currently satisfied.
    pub fn is_active(self, mode: GyroActivation, trigger_threshold: f32) -> bool {
        let thresh = sanitize_or_default(trigger_threshold, DEFAULT_TRIGGER_THRESHOLD, 0.05, 0.95);
        match mode {
            GyroActivation::AlwaysOn => true,
            GyroActivation::LeftTriggerPull => {
                sanitize_clamp(self.left_trigger, 0.0, 1.0) >= thresh
            }
            GyroActivation::RightTriggerPull => {
                sanitize_clamp(self.right_trigger, 0.0, 1.0) >= thresh
            }
            GyroActivation::StickTouch => self.stick_touch,
            GyroActivation::BackPaddle => self.back_paddle,
            GyroActivation::ButtonHold => self.button_hold,
            GyroActivation::ButtonNotHeld =>
                valid_activation_button(self.observed_button_mask) && !self.button_hold,
        }
    }
}

/// Errors reported by gyro sensor availability checks and calibration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GyroError {
    /// Active controller (e.g. virtual Xbox 360 / XInput pad) exposes no IMU sensor.
    NoImuSensor,
    /// Calibration sample submitted while no calibration session is active.
    CalibrationNotStarted,
    /// Non-finite (NaN or infinite) IMU sample encountered during calibration.
    NonFiniteSample,
}

impl fmt::Display for GyroError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoImuSensor => f.write_str("active controller does not expose an IMU sensor"),
            Self::CalibrationNotStarted => f.write_str("gyro calibration has not been started"),
            Self::NonFiniteSample => f.write_str("gyro IMU sample contained NaN or infinite values"),
        }
    }
}

impl std::error::Error for GyroError {}

/// Check whether a controller reports an IMU sensor, returning
/// [`GyroError::NoImuSensor`] for controllers without gyro hardware.
pub fn check_controller_imu(controller: &super::DetectedController) -> Result<(), GyroError> {
    if controller.has_gyro {
        Ok(())
    } else {
        Err(GyroError::NoImuSensor)
    }
}

/// Stationary zero-rate bias offset (`deg/s`) subtracted from raw IMU frames.
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct GyroBias {
    /// Stationary zero-rate offset in `deg/s` for `[x, y, z]`.
    pub offset_deg_s: [f32; 3],
    /// `true` once a calibration session has completed and committed this bias.
    pub calibrated: bool,
}

impl GyroBias {
    pub fn sanitized(self) -> Self {
        Self {
            offset_deg_s: [
                sanitize_finite(self.offset_deg_s[0]),
                sanitize_finite(self.offset_deg_s[1]),
                sanitize_finite(self.offset_deg_s[2]),
            ],
            calibrated: self.calibrated,
        }
    }

    /// Subtract this bias from a raw IMU sample (`deg/s`), sanitizing NaN/Inf.
    ///
    /// Non-finite raw axis values map directly to `0.0` rather than injecting `-bias`.
    pub fn apply(self, raw_deg_s: [f32; 3]) -> [f32; 3] {
        let bias = self.sanitized().offset_deg_s;
        [
            if raw_deg_s[0].is_finite() {
                sanitize_finite(raw_deg_s[0] - bias[0])
            } else {
                0.0
            },
            if raw_deg_s[1].is_finite() {
                sanitize_finite(raw_deg_s[1] - bias[1])
            } else {
                0.0
            },
            if raw_deg_s[2].is_finite() {
                sanitize_finite(raw_deg_s[2] - bias[2])
            } else {
                0.0
            },
        ]
    }
}

/// Lifecycle state of [`GyroCalibrator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalibrationState {
    Idle,
    Sampling {
        collected: usize,
        target: usize,
        rejected_spikes: usize,
    },
    Completed,
    Cancelled,
    Unavailable,
}

/// Result of submitting one IMU frame to [`GyroCalibrator::push_sample`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CalibrationSampleOutcome {
    /// Candidate sample accepted; continue collecting until the full window is verified.
    Accepted { collected: usize, target: usize },
    /// Frame rejected as a motion spike, or a full unstable window discarded.
    RejectedSpike { rejected_spikes: usize },
    /// Target stationary sample count and stability requirements met; new bias committed.
    Completed(GyroBias),
}

/// Zero-drift gyroscope bias calibrator.
///
/// Samples stationary IMU frames, rejects motion spikes, reports
/// [`GyroError::NoImuSensor`] gracefully when no IMU is present, and supports
/// [`GyroCalibrator::cancel`] without modifying any previously committed bias.
#[derive(Debug, Clone, PartialEq)]
pub struct GyroCalibrator {
    committed_bias: GyroBias,
    has_imu: bool,
    target_samples: usize,
    spike_threshold_deg_s: f32,
    state: CalibrationState,
    sum: [f64; 3],
    min_rate: [f64; 3],
    max_rate: [f64; 3],
    collected: usize,
    rejected_spikes: usize,
}

impl GyroCalibrator {
    /// Create a calibrator with default sample count and spike threshold.
    pub fn new(has_imu: bool) -> Self {
        Self::with_params(
            has_imu,
            DEFAULT_CALIBRATION_SAMPLES,
            DEFAULT_MOTION_SPIKE_THRESHOLD_DEG_S,
        )
    }

    /// Create a calibrator with explicit sample count and motion-spike threshold (`deg/s`).
    pub fn with_params(has_imu: bool, target_samples: usize, spike_threshold_deg_s: f32) -> Self {
        let target = target_samples.max(1);
        let spike = sanitize_or_default(
            spike_threshold_deg_s,
            DEFAULT_MOTION_SPIKE_THRESHOLD_DEG_S,
            0.5,
            180.0,
        );
        Self {
            committed_bias: GyroBias::default(),
            has_imu,
            target_samples: target,
            spike_threshold_deg_s: spike,
            state: if has_imu {
                CalibrationState::Idle
            } else {
                CalibrationState::Unavailable
            },
            sum: [0.0; 3],
            min_rate: [0.0; 3],
            max_rate: [0.0; 3],
            collected: 0,
            rejected_spikes: 0,
        }
    }

    /// Create a calibrator seeded with a previously saved [`GyroBias`].
    pub fn with_prior_bias(has_imu: bool, prior: GyroBias) -> Self {
        let mut cal = Self::new(has_imu);
        cal.committed_bias = prior.sanitized();
        cal
    }

    pub const fn has_imu(&self) -> bool {
        self.has_imu
    }

    /// Losing the IMU retires the entire source scope. An ordinary explicit
    /// cancellation on the same IMU still preserves its committed bias.
    pub fn set_has_imu(&mut self, has_imu: bool) {
        if !has_imu || !self.has_imu {
            // A saved value may be inspected offline, never installed on a
            // newly available source just because the availability bit rose.
            self.committed_bias = GyroBias::default();
        }
        self.has_imu = has_imu;
        if !has_imu {
            self.reset_working_buffer();
            self.state = CalibrationState::Unavailable;
        } else if self.state == CalibrationState::Unavailable {
            self.state = CalibrationState::Idle;
        }
    }

    pub const fn state(&self) -> CalibrationState {
        self.state
    }

    /// Currently committed zero-drift bias (unchanged while sampling or after cancel).
    pub const fn bias(&self) -> GyroBias {
        self.committed_bias
    }

    /// Calibration progress in `[0.0, 1.0]`.
    pub fn progress(&self) -> f32 {
        match self.state {
            CalibrationState::Completed => 1.0,
            CalibrationState::Sampling { collected, target, .. } => {
                (collected as f32 / target.max(1) as f32).clamp(0.0, 1.0)
            }
            CalibrationState::Idle | CalibrationState::Cancelled | CalibrationState::Unavailable => {
                0.0
            }
        }
    }

    /// Begin a new stationary calibration session.
    ///
    /// Returns [`GyroError::NoImuSensor`] if the active controller has no IMU.
    /// Does not modify [`Self::bias`] until calibration completes.
    pub fn start(&mut self) -> Result<(), GyroError> {
        if !self.has_imu {
            self.reset_working_buffer();
            self.state = CalibrationState::Unavailable;
            return Err(GyroError::NoImuSensor);
        }
        self.reset_working_buffer();
        self.state = CalibrationState::Sampling {
            collected: 0,
            target: self.target_samples,
            rejected_spikes: 0,
        };
        Ok(())
    }

    /// Feed a raw IMU angular-velocity sample (`deg/s`) into an active calibration session.
    pub fn push_sample(&mut self, raw_deg_s: [f32; 3]) -> Result<CalibrationSampleOutcome, GyroError> {
        if !self.has_imu {
            self.reset_working_buffer();
            self.state = CalibrationState::Unavailable;
            return Err(GyroError::NoImuSensor);
        }
        if !matches!(self.state, CalibrationState::Sampling { .. }) {
            return Err(GyroError::CalibrationNotStarted);
        }
        if !raw_deg_s.iter().all(|v| v.is_finite()) {
            return Err(GyroError::NonFiniteSample);
        }

        let x = raw_deg_s[0] as f64;
        let y = raw_deg_s[1] as f64;
        let z = raw_deg_s[2] as f64;
        let mag = (x * x + y * y + z * z).sqrt();
        let threshold = self.spike_threshold_deg_s as f64;

        let deviation_spike = if self.collected > 0 {
            let n = self.collected as f64;
            let dx = x - self.sum[0] / n;
            let dy = y - self.sum[1] / n;
            let dz = z - self.sum[2] / n;
            (dx * dx + dy * dy + dz * dz).sqrt() > threshold
        } else {
            false
        };

        if mag > threshold || deviation_spike {
            self.rejected_spikes = self.rejected_spikes.saturating_add(1);
            self.state = CalibrationState::Sampling {
                collected: self.collected,
                target: self.target_samples,
                rejected_spikes: self.rejected_spikes,
            };
            return Ok(CalibrationSampleOutcome::RejectedSpike {
                rejected_spikes: self.rejected_spikes,
            });
        }

        let rate = [x, y, z];
        for (axis, value) in rate.into_iter().enumerate() {
            self.sum[axis] += value;
            if self.collected == 0 {
                self.min_rate[axis] = value;
                self.max_rate[axis] = value;
            } else {
                self.min_rate[axis] = self.min_rate[axis].min(value);
                self.max_rate[axis] = self.max_rate[axis].max(value);
            }
        }
        self.collected += 1;

        if self.collected >= self.target_samples {
            // The running-mean spike guard alone admits slow sweeps and mixed
            // stationary/moving segments. The bounding-box diagonal is a
            // conservative upper bound on every pairwise rate excursion, using
            // constant memory. Test it before publishing ANY new bias.
            let span_sq: f64 = (0..3)
                .map(|axis| {
                    let span = self.max_rate[axis] - self.min_rate[axis];
                    span * span
                })
                .sum();
            let max_span = MAX_CALIBRATION_WINDOW_SPAN_DEG_S.min(threshold);
            let n = self.collected as f64;
            let mean = self.sum.map(|sum| sum / n);
            let mean_sq = mean.into_iter().map(|axis| axis * axis).sum::<f64>();
            if span_sq > max_span * max_span || mean_sq > f64::from(MAX_ZERO_RATE_DEG_S).powi(2) {
                self.reset_sample_window();
                self.rejected_spikes = self.rejected_spikes.saturating_add(1);
                self.state = CalibrationState::Sampling {
                    collected: 0,
                    target: self.target_samples,
                    rejected_spikes: self.rejected_spikes,
                };
                return Ok(CalibrationSampleOutcome::RejectedSpike {
                    rejected_spikes: self.rejected_spikes,
                });
            }
            // Inside that narrow envelope a gyro alone still cannot separate
            // constant motion from bias. Keep the user's still-pad instruction.
            let bias = GyroBias {
                offset_deg_s: mean.map(|axis| axis as f32),
                calibrated: true,
            };
            self.committed_bias = bias;
            self.state = CalibrationState::Completed;
            Ok(CalibrationSampleOutcome::Completed(bias))
        } else {
            self.state = CalibrationState::Sampling {
                collected: self.collected,
                target: self.target_samples,
                rejected_spikes: self.rejected_spikes,
            };
            Ok(CalibrationSampleOutcome::Accepted {
                collected: self.collected,
                target: self.target_samples,
            })
        }
    }

    /// Cancel an in-progress calibration without altering the previously committed bias.
    pub fn cancel(&mut self) -> GyroBias {
        self.reset_working_buffer();
        self.state = if self.has_imu {
            CalibrationState::Cancelled
        } else {
            CalibrationState::Unavailable
        };
        self.committed_bias
    }

    fn reset_sample_window(&mut self) {
        self.sum = [0.0; 3];
        self.min_rate = [0.0; 3];
        self.max_rate = [0.0; 3];
        self.collected = 0;
    }

    fn reset_working_buffer(&mut self) {
        self.reset_sample_window();
        self.rejected_spikes = 0;
    }
}

/// Digital D-pad output produced by [`GyroBehavior::AsDpad`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GyroDpad {
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
}

impl GyroDpad {
    /// Convert to standard XInput D-pad button bitmask
    /// (`0x0001` up, `0x0002` down, `0x0004` left, `0x0008` right).
    pub const fn to_xinput_bits(self) -> u16 {
        let mut bits = 0u16;
        if self.up {
            bits |= 0x0001;
        }
        if self.down {
            bits |= 0x0002;
        }
        if self.left {
            bits |= 0x0004;
        }
        if self.right {
            bits |= 0x0008;
        }
        bits
    }
}

/// Deterministic output emitted by [`GyroProcessor::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GyroOutput {
    /// Gyro behavior is `Off` or the configured activation gate is not currently active.
    Inactive,
    /// Active controller exposes no IMU sensor (e.g. virtual Xbox 360).
    NoImuSensor,
    /// Normalized right-stick deflection `(x, y)` each in `[-1.0, 1.0]`.
    RightStick { x: f32, y: f32 },
    /// Normalized left-stick deflection `(x, y)` each in `[-1.0, 1.0]`.
    LeftStick { x: f32, y: f32 },
    /// Finite relative mouse delta `(dx, dy)` (`+dx` right, `-dy` up in screen coordinates).
    MouseDelta { dx: f32, dy: f32 },
    /// Digital D-pad state derived from angular velocity.
    Dpad(GyroDpad),
}

/// Deterministic gyroscope-to-input processor.
#[derive(Debug, Clone, PartialEq)]
pub struct GyroProcessor {
    config: GyroConfig,
    bias: GyroBias,
    has_imu: bool,
}

impl GyroProcessor {
    pub fn new(config: GyroConfig, has_imu: bool) -> Self {
        Self {
            config: config.clamped(),
            bias: GyroBias::default(),
            has_imu,
        }
    }

    pub fn with_bias(config: GyroConfig, bias: GyroBias, has_imu: bool) -> Self {
        Self {
            config: config.clamped(),
            bias: bias.sanitized(),
            has_imu,
        }
    }

    pub const fn config(&self) -> GyroConfig {
        self.config
    }

    pub fn set_config(&mut self, config: GyroConfig) {
        self.config = config.clamped();
    }

    pub const fn bias(&self) -> GyroBias {
        self.bias
    }

    pub fn set_bias(&mut self, bias: GyroBias) {
        self.bias = bias.sanitized();
    }

    pub const fn has_imu(&self) -> bool {
        self.has_imu
    }

    pub fn set_has_imu(&mut self, has_imu: bool) {
        if !has_imu || !self.has_imu { self.bias = GyroBias::default(); }
        self.has_imu = has_imu;
    }

    /// Report whether the active controller exposes an IMU sensor.
    pub fn sensor_status(&self) -> Result<(), GyroError> {
        if self.has_imu {
            Ok(())
        } else {
            Err(GyroError::NoImuSensor)
        }
    }

    /// Process one raw IMU angular-velocity frame (`deg/s`) deterministically.
    ///
    /// - Degrades gracefully to [`GyroOutput::NoImuSensor`] when `has_imu` is `false`.
    /// - Returns [`GyroOutput::Inactive`] when behavior is `Off` or `trigger_state`
    ///   does not satisfy the configured [`GyroActivation`].
    /// - Clamps all NaN/Inf inputs and outputs so stick values stay within
    ///   `[-1.0, 1.0]` and mouse deltas remain finite.
    pub fn step(
        &self,
        raw_deg_s: [f32; 3],
        trigger_state: GyroTriggerState,
        dt_secs: f32,
    ) -> GyroOutput {
        if !self.has_imu {
            return GyroOutput::NoImuSensor;
        }
        if !self.config.behavior.is_enabled() {
            return GyroOutput::Inactive;
        }
        if !self.config.activation_active(trigger_state) {
            return GyroOutput::Inactive;
        }

        let (rate_x, rate_y) = self.projected_rates(raw_deg_s);

        match self.config.behavior {
            GyroBehavior::Off => GyroOutput::Inactive,
            GyroBehavior::AsRightStick => {
                let (x, y) = normalize_stick(rate_x, rate_y, self.config.stick_full_scale_deg_s);
                GyroOutput::RightStick { x, y }
            }
            GyroBehavior::AsLeftStick => {
                let (x, y) = normalize_stick(rate_x, rate_y, self.config.stick_full_scale_deg_s);
                GyroOutput::LeftStick { x, y }
            }
            GyroBehavior::AsMouse => {
                let [dx, dy] = self.mouse_delta(rate_x, rate_y, f64::from(dt_secs));
                GyroOutput::MouseDelta { dx: dx as f32, dy: dy as f32 }
            }
            GyroBehavior::AsDpad => {
                let thresh = self.config.dpad_threshold_deg_s;
                GyroOutput::Dpad(GyroDpad {
                    up: rate_y >= thresh,
                    down: rate_y <= -thresh,
                    left: rate_x <= -thresh,
                    right: rate_x >= thresh,
                })
            }
        }
    }

    fn projected_rates(&self, raw_deg_s: [f32; 3]) -> (f32, f32) {
        let corrected = self.bias.apply(raw_deg_s);
        let (aim_x, aim_y) = self.config.orientation.project(corrected);
        let (dz_x, dz_y) = apply_radial_deadzone(aim_x, aim_y, self.config.deadzone_deg_s);
        let (inv_x, inv_y) = self.config.inversion.apply(dz_x, dz_y);
        (sanitize_finite(inv_x * self.config.sensitivity),
         sanitize_finite(inv_y * self.config.sensitivity))
    }

    /// Limit counts per elapsed time, not per delivered report. The existing
    /// maximum single-step displacement over MAX_DT_SECS defines the rate
    /// ceiling: small intervals must not have a larger combined allowance.
    fn mouse_delta(&self, rate_x: f32, rate_y: f32, dt_secs: f64) -> [f64; 2] {
        if !dt_secs.is_finite() || dt_secs <= 0.0 {
            return [0.0; 2];
        }
        let dt = dt_secs.min(f64::from(MAX_DT_SECS));
        self.mouse_counts_per_second(rate_x, rate_y).map(|rate| rate * dt)
    }

    fn mouse_counts_per_second(&self, rate_x: f32, rate_y: f32) -> [f64; 2] {
        let max_rate = f64::from(MAX_MOUSE_DELTA) / f64::from(MAX_DT_SECS);
        let gain = f64::from(self.config.mouse_counts_per_deg);
        [rate_x, -rate_y].map(|rate| {
            let counts_per_sec = f64::from(rate) * gain;
            counts_per_sec.clamp(-max_rate, max_rate)
        })
    }
}

/// Timestamp from one identified input source. SDL events and monotonic evdev
/// reports deliberately have different clock domains.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MotionClock {
    Sdl,
    SdlDevice,
    Evdev(u64),
    /// Host readiness, scoped to a verified Deck generation. Never a hardware stamp.
    OdinHost(u64),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct TimedRate {
    pub clock: MotionClock,
    pub ns: u64,
    pub degrees_per_second: [f32; 3],
}

/// Per-fd evdev frame assembler. EV_ABS only transmits changed axes; a SYN_REPORT
/// commits the working set, never an ioctl value sampled after that report.
#[cfg(any(not(windows), test))]
#[derive(Default)]
pub(super) struct EvdevReports {
    axes: Option<[(i32, i32); 6]>, // (value, resolution), accelerometer then gyro
    through_syn: bool,
    seed_ns: u64,
    last_ns: Option<u64>,
}

#[cfg(any(not(windows), test))]
#[derive(Clone, Copy, Debug)]
pub(super) struct EvdevFrame {
    pub ns: u64,
    pub accel: [f32; 3],
    pub rate: [f32; 3],
}

#[cfg(any(not(windows), test))]
impl EvdevReports {
    pub fn discard(&mut self) {
        self.axes = None;
        self.last_ns = None;
        // SYN_DROPPED must still be followed by the next SYN_REPORT.
    }

    pub fn needs_seed(&self) -> bool {
        self.axes.is_none() && !self.through_syn
    }

    /// Called only after the old queue is drained. The fence is sampled AFTER
    /// all six ioctls; changes queued during the reads are replayed, but cannot
    /// produce motion for an older timestamp.
    pub fn seed(&mut self, axes: [(i32, i32); 6], fence: u64) -> bool {
        if !self.needs_seed() || fence == 0 || axes[3..].iter().any(|&(_, res)| res <= 0) {
            return false;
        }
        self.axes = Some(axes);
        self.seed_ns = fence;
        self.last_ns = None;
        true
    }

    /// Err invalidates earlier samples in this delivery as well as held output.
    /// A partial packet at the end of a read stays here until its own SYN.
    pub fn event(
        &mut self, kind: u16, code: u16, value: i32, stamp: Option<u64>, now_ns: u64,
    ) -> Result<Option<EvdevFrame>, ()> {
        if (kind, code) == (0, 3) {
            self.discard();
            self.through_syn = true;
            return Err(());
        }
        if self.through_syn {
            if (kind, code) == (0, 0) { self.through_syn = false; }
            return Ok(None);
        }
        let Some(axes) = self.axes.as_mut() else { return Ok(None); };
        if kind == 3 {
            if let Some(axis) = axes.get_mut(usize::from(code)) { axis.0 = value; }
            return Ok(None);
        }
        if (kind, code) != (0, 0) { return Ok(None); }
        if self.last_ns.is_none() && stamp.is_some_and(|ns| ns != 0 && ns <= self.seed_ns) {
            return Ok(None);
        }
        let limit = super::GYRO_REPORT_MAX_AGE;
        let valid = stamp.filter(|ns| *ns != 0 && now_ns.checked_sub(*ns)
            .is_some_and(|age| std::time::Duration::from_nanos(age) < limit)
            && self.last_ns.is_none_or(|last| ns.checked_sub(last)
                .is_some_and(|dt| dt > 0 && std::time::Duration::from_nanos(dt) < limit)));
        let Some(ns) = valid else {
            self.discard();
            return Err(());
        };
        self.last_ns = Some(ns);
        let axis = |i: usize| evdev_rate(axes[i].0, axes[i].1);
        let accel = match [axis(0), axis(1), axis(2)] {
            [Some(x), Some(y), Some(z)] => [x, y, z].map(|v| v * 9.80665),
            _ => [0.0; 3],
        };
        // seed() requires a positive resolution on all three gyro axes.
        let rate = [3, 4, 5].map(|i| axes[i].0 as f32 / axes[i].1 as f32);
        Ok(Some(EvdevFrame { ns, accel, rate }))
    }
}

/// Timed SDL observations for one reader instance. The held absolute value
/// expires by reader time, while the per-clock high water mark survives a loss
/// so a replayed report cannot renew that value or reopen a calibration grant.
#[cfg(any(target_os = "linux", target_os = "windows", test))]
#[derive(Default)]
pub(super) struct FreshSdlRates {
    high_water: [u64; 2],
    // Equal timestamps are benign only when the actual sample agrees.
    last_rate: [Option<[f32; 3]>; 2],
    // The SDL reader passes the same receipt time for a whole drained queue.
    // Remember its per-clock starting watermark, not just adjacent intervals.
    delivery_start: [Option<(std::time::Instant, u64)>; 2],
    live: Option<(std::time::Instant, TimedRate)>,
    discontinuity: bool,
    clock_change: bool,
}

#[cfg(any(target_os = "linux", target_os = "windows", test))]
impl FreshSdlRates {
    pub fn accept(&mut self, sample: TimedRate, now: std::time::Instant) -> bool {
        let lane = match sample.clock {
            MotionClock::Sdl => 0,
            MotionClock::SdlDevice => 1,
            MotionClock::Evdev(_) | MotionClock::OdinHost(_) => return false,
        };
        if sample.ns == 0 {
            // Neither the device nor the SDL event stamped this sample.
            // It cannot be classified as a harmless older report from the
            // other clock: retire held output without advancing either lane.
            self.discontinuity = true;
            self.discard();
            return false;
        }
        let prior = self.high_water[lane];
        if sample.ns <= prior {
            // Exact replay cannot refresh age. A duplicate timestamp with
            // different rates is contradictory even if the reader has since
            // selected another clock: do not keep projecting that delivery.
            // A strict reversal of the current clock also retires the held
            // reading, but a historical packet on an inactive clock does not.
            let conflicting_duplicate = prior != 0 && sample.ns == prior
                && self.last_rate[lane] != Some(sample.degrees_per_second);
            let reversed_current = sample.ns < prior
                && self.live.is_some_and(|(_, current)| current.clock == sample.clock);
            if conflicting_duplicate || reversed_current {
                self.discontinuity = true;
                self.discard();
            }
            return false;
        }
        self.high_water[lane] = sample.ns;
        self.last_rate[lane] = Some(sample.degrees_per_second);
        let first_ns = match self.delivery_start[lane] {
            Some((received, first)) if received == now => first,
            // Include the preceding accepted watermark: this is also where
            // the downstream relative integrator can start.
            _ => if prior == 0 { sample.ns } else { prior },
        };
        self.delivery_start[lane] = Some((now, first_ns));
        if std::time::Duration::from_nanos(sample.ns - first_ns) >= super::GYRO_REPORT_MAX_AGE {
            // Individually short intervals can still represent a long queued
            // backlog. Existing callers retire the output scope on this flag
            // before using the freshly drained batch. The newest report may
            // be a new anchor, never a replay of the whole old motion span.
            self.discontinuity = true;
        }
        if !sample.degrees_per_second.iter().all(|v| v.is_finite()) {
            self.discontinuity = true;
            self.discard();
            return false;
        }
        self.clock_change |= self.live.is_some_and(|(_, previous)| previous.clock != sample.clock);
        self.live = Some((now, sample));
        true
    }

    pub fn current_report(&self, now: std::time::Instant) -> Option<(TimedRate, std::time::Instant)> {
        self.live.and_then(|(received_at, report)| {
            now.checked_duration_since(received_at).filter(|age| *age < super::GYRO_REPORT_MAX_AGE)?;
            Some((report, received_at))
        })
    }

    pub fn current(&self, now: std::time::Instant) -> Option<[f32; 3]> {
        self.current_report(now).map(|(report, _)| report.degrees_per_second)
    }

    pub fn take_clock_change(&mut self) -> bool {
        std::mem::take(&mut self.clock_change)
    }

    pub fn discard(&mut self) {
        self.live = None;
    }

    pub fn take_discontinuity(&mut self) -> bool {
        std::mem::take(&mut self.discontinuity)
    }

    /// Reports whether a previously live input just expired.
    pub fn expire(&mut self, now: std::time::Instant) -> bool {
        if self.live.is_some() && self.current(now).is_none() {
            self.discard();
            true
        } else {
            false
        }
    }
}

/// A physical activation edge is sampled after device events have been drained.
/// The batch containing that edge may therefore predate the press itself.
#[derive(Default, Clone, Copy)]
enum LiveActivation {
    #[default]
    WaitingGate,
    /// A new foreground/session/clock scope is being established. The
    /// report present on that boundary cannot itself activate the new scope.
    ScopeBoundary,
    WaitingFresh,
    Active,
}

/// One processor and relative remainder per live connection, never per model
/// or slot. No input samples are persisted here.
#[derive(Default)]
pub(super) struct AimStream {
    context: Option<model::AppId>,
    processor: Option<GyroProcessor>,
    stamp: Option<(MotionClock, u64)>,
    // The current clock's high water survives motion resets, unlike the
    // integration anchor: a stale report cannot seed a fresh activation.
    high_water: Option<(MotionClock, u64)>,
    // Fraction of a pointer count, carried in nanocounts (1 count = 1e9).
    remainder: [f64; 2],
    live_activation: LiveActivation,
}

impl AimStream {
    pub fn configure(&mut self, game: model::AppId, config: Option<GyroConfig>, bias: GyroBias) -> bool {
        let next = config.map(|config| GyroProcessor::with_bias(config, bias, true));
        let changed = self.context != Some(game) || self.processor != next;
        if changed {
            self.retire_live();
            self.context = Some(game);
            self.processor = next;
        }
        changed
    }

    pub fn reset_motion(&mut self) {
        self.stamp = None;
        self.remainder = [0.0; 2];
    }

    /// Called on an actual source/foreground scope retirement, distinct from
    /// clearing the relative accumulator during ordinary stick updates.
    pub fn retire_scope(&mut self) {
        self.reset_motion();
        self.live_activation = LiveActivation::ScopeBoundary;
    }

    /// Lose activation authority as well as the relative integration anchor.
    /// A pending relative write only resets integration; a new owner, input
    /// source, calibration boundary or expired report must retire both.
    pub fn retire_live(&mut self) {
        self.reset_motion();
        self.live_activation = LiveActivation::WaitingGate;
    }

    /// Admit both real output modes only under the current scope and a live
    /// physical activation. Do not project a held report on a re-press or
    /// integrate the batch that was queued before a newly observed press.
    /// Once active, a current held absolute reading may remain live until the
    /// reader's existing timed-report expiry; no fake motion is manufactured.
    pub fn admit_live(&mut self, owned: bool, fresh: bool, trigger: GyroTriggerState) -> bool {
        let config = self.processor.as_ref().map(GyroProcessor::config);
        let Some(config) = config.filter(|cfg| owned && cfg.behavior.is_enabled() && cfg.activation_active(trigger)) else {
            self.retire_live();
            return false;
        };
        match self.live_activation {
            LiveActivation::WaitingGate => {
                self.reset_motion();
                if config.activation == GyroActivation::AlwaysOn && fresh {
                    self.live_activation = LiveActivation::Active;
                    true
                } else {
                    self.live_activation = LiveActivation::WaitingFresh;
                    false
                }
            }
            LiveActivation::ScopeBoundary => {
                self.live_activation = LiveActivation::WaitingFresh;
                false
            }
            LiveActivation::WaitingFresh if fresh => {
                self.live_activation = LiveActivation::Active;
                true
            }
            LiveActivation::WaitingFresh => false,
            LiveActivation::Active => true,
        }
    }

    /// A scope acquisition is an observation, not an output sample. Both
    /// AlwaysOn and held activation modes must wait for a later fresh timed
    /// report after a new foreground/source/calibration or physical gate edge.
    /// Once the exact scope is active, the reader may keep a still-fresh
    /// absolute reading; no relative motion is replayed.
    pub fn admit_scoped_live(
        &mut self, owned: bool, current_scope: bool, fresh: bool, trigger: GyroTriggerState,
    ) -> bool {
        let eligible = owned && self.processor.as_ref().is_some_and(|processor| {
            let config = processor.config();
            config.behavior.is_enabled() && config.activation_active(trigger)
        });
        if !eligible {
            self.retire_live();
            return false;
        }
        if !current_scope || matches!(self.live_activation, LiveActivation::WaitingGate) {
            self.reset_motion();
            self.live_activation = LiveActivation::WaitingFresh;
            return false;
        }
        self.admit_live(true, fresh, trigger)
    }

    /// Stick/D-pad are absolute projections of the current calibrated reading.
    /// Never convert an untimed SDL getter into a fictitious mouse sample.
    pub fn gamepad(&self, rate: Option<[f32; 3]>, trigger: GyroTriggerState) -> Option<GyroOutput> {
        let processor = self.processor.as_ref()?;
        if processor.config().behavior == GyroBehavior::AsMouse { return None; }
        let rate = rate.filter(|rate| rate.iter().all(|v| v.is_finite()))?;
        Some(processor.step(rate, trigger, 0.0))
    }

    pub fn begin_relative(&mut self, owned: bool, trigger: GyroTriggerState) -> bool {
        if owned && self.processor.as_ref().is_some_and(|processor| {
            let cfg = processor.config();
            cfg.behavior == GyroBehavior::AsMouse
                && cfg.activation_active(trigger)
        }) {
            true
        } else {
            self.reset_motion();
            false
        }
    }

    pub fn relative_batch(
        &mut self,
        samples: impl Iterator<Item = TimedRate>,
        trigger: GyroTriggerState,
    ) -> crate::vpad::RelativeMotion {
        let mut relative = crate::vpad::RelativeMotion::default();
        for sample in samples {
            let (output, discontinuity) = self.relative_step(sample, trigger);
            if discontinuity {
                // A delivery can contain both sides of a stall. Do not
                // forward counts accumulated before the new anchor.
                relative = Default::default();
            }
            relative.accumulate(output);
        }
        relative
    }

    #[cfg(test)]
    fn relative(&mut self, sample: TimedRate, trigger: GyroTriggerState) -> crate::vpad::RelativeMotion {
        self.relative_step(sample, trigger).0
    }

    fn relative_step(
        &mut self,
        sample: TimedRate,
        trigger: GyroTriggerState,
    ) -> (crate::vpad::RelativeMotion, bool) {
        let zero = crate::vpad::RelativeMotion::default();
        if !self.begin_relative(true, trigger) {
            return (zero, true);
        }
        if sample.ns == 0 {
            self.reset_motion();
            return (zero, true);
        }
        // Preserve ordinary duplicate tolerance, but a strict reversal is a
        // discontinuity. Drop its fraction and require another forward anchor
        // without ever rewinding the clock's high water.
        let mut clock_changed = false;
        if let Some((clock, ns)) = self.high_water {
            if clock == sample.clock {
                if sample.ns == ns { return (zero, false); }
                if sample.ns < ns {
                    self.reset_motion();
                    return (zero, true);
                }
            } else {
                self.reset_motion();
                clock_changed = true;
            }
        }
        self.high_water = Some((sample.clock, sample.ns));
        if !sample.degrees_per_second.iter().all(|v| v.is_finite()) {
            self.reset_motion();
            return (zero, true);
        }
        let previous = self.stamp;
        self.stamp = Some((sample.clock, sample.ns));
        if clock_changed { return (zero, true); }
        let Some((clock, ns)) = previous else { return (zero, false); };
        if clock != sample.clock {
            self.remainder = [0.0; 2];
            return (zero, true);
        }
        let Some(delta_ns) = sample.ns.checked_sub(ns).filter(|&d| d != 0) else {
            self.reset_motion();
            return (zero, true);
        };
        let delta = std::time::Duration::from_nanos(delta_ns);
        // A fresh receipt is not proof that adjacent source timestamps are
        // contiguous: SDL can drain both events in the same poll.
        // Odin forwards unchanged control packets between real rate changes. Two
        // drains can complete close together even when the changed reports are
        // a whole host window apart. Never integrate that unobserved interval.
        let max_age = match sample.clock {
            MotionClock::OdinHost(_) => super::odin_gyro::HOST_REPORT_WINDOW,
            _ => super::GYRO_REPORT_MAX_AGE,
        };
        if delta >= max_age
            || delta > std::time::Duration::from_secs_f32(MAX_DT_SECS)
        {
            self.remainder = [0.0; 2];
            return (zero, true);
        }
        let processor = self.processor.as_ref().expect("active relative processor");
        let (rate_x, rate_y) = processor.projected_rates(sample.degrees_per_second);
        // Weight rates by the original integer nanoseconds. Dividing every
        // interval by 1e9 first can move an exact half-count across the
        // rounding boundary when the same elapsed time is partitioned anew.
        const NANOCOUNTS_PER_COUNT: f64 = 1_000_000_000.0;
        let mut counts = [0; 2];
        for ((remainder, count), rate) in self.remainder.iter_mut().zip(&mut counts)
            .zip(processor.mouse_counts_per_second(rate_x, rate_y))
        {
            if rate == 0.0 {
                continue;
            }
            let sum = *remainder + rate * delta_ns as f64;
            let rounded = (sum / NANOCOUNTS_PER_COUNT).round() as i32;
            // At a half-count, carry the opposite-signed fraction
            // without letting a stationary axis or a reversal emit it.
            *count = if rate > 0.0 { rounded.max(0) } else { rounded.min(0) };
            *remainder = sum - f64::from(*count) * NANOCOUNTS_PER_COUNT;
        }
        (crate::vpad::RelativeMotion { dx: counts[0], dy: counts[1] }, false)
    }
}

fn apply_radial_deadzone(x: f32, y: f32, deadzone: f32) -> (f32, f32) {
    let dz = if deadzone.is_finite() {
        deadzone.max(0.0)
    } else {
        0.0
    };
    let mag = x.hypot(y);
    if !mag.is_finite() || mag <= dz || mag == 0.0 {
        return (0.0, 0.0);
    }
    let scale = (mag - dz) / mag;
    (sanitize_finite(x * scale), sanitize_finite(y * scale))
}

fn normalize_stick(rate_x: f32, rate_y: f32, full_scale_deg_s: f32) -> (f32, f32) {
    if !full_scale_deg_s.is_finite() || full_scale_deg_s <= 0.0 {
        return (0.0, 0.0);
    }
    let mut x = sanitize_finite(rate_x / full_scale_deg_s);
    let mut y = sanitize_finite(rate_y / full_scale_deg_s);
    let mag = x.hypot(y);
    if !mag.is_finite() {
        return (0.0, 0.0);
    }
    if mag > 1.0 {
        x /= mag;
        y /= mag;
    }
    (sanitize_clamp(x, -1.0, 1.0), sanitize_clamp(y, -1.0, 1.0))
}

fn sanitize_finite(v: f32) -> f32 {
    if v.is_finite() {
        if v == 0.0 { 0.0 } else { v }
    } else {
        0.0
    }
}

fn sanitize_clamp(v: f32, min: f32, max: f32) -> f32 {
    if v.is_finite() {
        let clamped = v.clamp(min, max);
        if clamped == 0.0 { 0.0 } else { clamped }
    } else {
        0.0
    }
}

fn sanitize_or_default(v: f32, default: f32, min: f32, max: f32) -> f32 {
    if v.is_finite() {
        let clamped = v.clamp(min, max);
        if clamped == 0.0 { 0.0 } else { clamped }
    } else {
        default.clamp(min, max)
    }
}

#[cfg(test)]
mod tests {
    fn w35_seeded_evdev() -> EvdevReports {
        let mut reports = EvdevReports::default();
        assert!(reports.seed([(0, 0), (0, 0), (0, 0), (10, 10), (20, 10), (30, 10)], 1));
        reports
    }

    #[test]
    fn w35_evdev_batch_reversal_split_and_unchanged_axes_match_both_outputs() {
        let events = [
            (0, 0, 0, 10), (3, 4, -980, 59), (0, 0, 0, 60),
            (3, 4, 1020, 109), (0, 0, 0, 110),
        ];
        let collect = |chunk| {
            let mut decoder = w35_seeded_evdev();
            let mut frames = Vec::new();
            for read in events.chunks(chunk) {
                for &(kind, code, value, ms) in read {
                    let ns = ms * 1_000_000;
                    if let Some(frame) = decoder.event(kind, code, value, Some(ns), 111_000_000).unwrap() {
                        frames.push((frame.ns, frame.rate));
                    }
                }
            }
            frames
        };
        let frames = collect(events.len());
        assert_eq!(frames, vec![(10_000_000, [1., 2., 3.]), (60_000_000, [1., -98., 3.]),
            (110_000_000, [1., 102., 3.])]);
        for size in 1..events.len() { assert_eq!(collect(size), frames); }

        let bias = GyroBias { offset_deg_s: [1., 2., 3.], calibrated: true };
        let cfg = GyroConfig { behavior: GyroBehavior::AsMouse, activation: GyroActivation::ButtonHold,
            activation_button_mask: 0x1000, mouse_counts_per_deg: 1., stick_full_scale_deg_s: 200.,
            sensitivity: 1., deadzone_deg_s: 0., ..Default::default() };
        let held = GyroTriggerState { button_hold: true, ..Default::default() };
        let mut mouse = AimStream::default();
        let mut stick = AimStream::default();
        mouse.configure(42, Some(cfg), bias);
        stick.configure(42, Some(GyroConfig { behavior: GyroBehavior::AsRightStick, ..cfg }), bias);
        let mut deltas = Vec::new();
        let mut sticks = Vec::new();
        for (ns, rate) in frames {
            let s = motion(ns, MotionClock::Evdev(7), rate);
            assert!(mouse.gamepad(Some(rate), held).is_none());
            let delta = mouse.relative(s, held);
            deltas.push((delta.dx, delta.dy));
            assert!(stick.relative(s, held).is_empty());
            sticks.push(stick.gamepad(Some(rate), held).unwrap());
        }
        assert_eq!(deltas, vec![(0, 0), (5, 0), (-5, 0)]);
        assert_eq!(sticks, vec![GyroOutput::RightStick { x: 0., y: 0. },
            GyroOutput::RightStick { x: 0.5, y: 0. }, GyroOutput::RightStick { x: -0.5, y: 0. }]);
        assert!(!mouse.begin_relative(true, GyroTriggerState::default()));
        assert_eq!(stick.gamepad(Some([1., 102., 3.]), GyroTriggerState::default()), Some(GyroOutput::Inactive));
    }

    #[test]
    fn w35_evdev_dropped_report_requires_boundary_seed_and_new_kernel_stamp() {
        let mut d = w35_seeded_evdev();
        assert!(d.event(3, 4, 900, None, 10).unwrap().is_none());
        assert!(d.event(0, 3, 0, None, 10).is_err());
        assert!(!d.seed([(0, 10); 6], 15)); // overflow still waiting for SYN_REPORT
        assert!(d.event(3, 4, 100, None, 19).unwrap().is_none());
        assert!(d.event(0, 0, 0, Some(20), 20).unwrap().is_none()); // boundary is not input
        assert!(d.needs_seed());
        assert!(!d.seed([(0, 0); 6], 21)); // missing gyro resolution is not a zero reading
        assert!(d.seed([(0, 10); 6], 30));
        assert!(d.event(3, 3, 200, None, 32).unwrap().is_none());
        assert!(d.event(0, 0, 0, Some(29), 32).unwrap().is_none()); // never emit history across ioctl
        let new = d.event(0, 0, 0, Some(33), 34).unwrap().unwrap();
        assert_eq!((new.ns, new.rate), (33, [20., 0., 0.]));
        for (stamp, now) in [(Some(32), 35), (Some(33), 35), (None, 35), (Some(36), 35),
            (Some(34), 150_000_034), (Some(150_000_033), 150_000_033)] {
            let mut d = w35_seeded_evdev();
            assert!(d.event(0, 0, 0, Some(33), 34).unwrap().is_some());
            assert!(d.event(0, 0, 0, stamp, now).is_err());
            assert!(d.needs_seed());
            assert!(d.event(0, 0, 0, Some(now + 1), now + 1).unwrap().is_none());
        }
    }

    #[test]
    fn w35_evdev_timeout_exit_and_replug_cannot_replay_reports_or_fraction() {
        let mut d = w35_seeded_evdev();
        let mut aim = AimStream::default();
        let held = GyroTriggerState::default();
        aim.configure(42, Some(GyroConfig { mouse_counts_per_deg: 1., sensitivity: 1.,
            activation: GyroActivation::AlwaysOn, ..mouse_cfg() }), GyroBias::default());
        d.event(3, 4, -80, None, 10_000_000).unwrap();
        for ns in [10_000_000, 60_000_000] {
            let frame = d.event(0, 0, 0, Some(ns), ns).unwrap().unwrap();
            assert!(aim.relative(motion(ns, MotionClock::Evdev(7), frame.rate), held).is_empty());
        }
        assert!(d.event(0, 0, 0, Some(300_000_000), 300_000_000).is_err()); // no gap integration
        assert!(!aim.begin_relative(false, held)); // revoke the owning foreground endpoint
        d.discard();
        for ns in [310_000_000, 320_000_000] {
            assert!(d.event(3, 4, -5000, None, ns).unwrap().is_none());
            assert!(d.event(0, 0, 0, Some(ns), ns).unwrap().is_none());
        }
        let mut next = EvdevReports::default(); // reopened fd, new generation
        let axes = [(0, 0), (0, 0), (0, 0), (0, 10), (-80, 10), (0, 10)];
        assert!(next.seed(axes, 320_000_001));
        for ns in [330_000_000, 380_000_000] {
            let frame = next.event(0, 0, 0, Some(ns), ns).unwrap().unwrap();
            assert!(aim.relative(motion(frame.ns, MotionClock::Evdev(8), frame.rate), held).is_empty());
        }
    }

    #[test]
    fn w35_evdev_partial_packet_is_not_visible_until_its_syn() {
        let mut d = EvdevReports::default();
        assert!(d.seed([(0, 10); 6], 1));
        for (kind, code, value) in [(3, 0, 10), (3, 3, 25), (0, 2, 0), (3, 4, -15)] {
            assert!(d.event(kind, code, value, None, 8).unwrap().is_none());
        }
        assert!(d.event(3, 5, 5, None, 10).unwrap().is_none());
        let frame = d.event(0, 0, 0, Some(10), 11).unwrap().unwrap();
        assert_eq!((frame.ns, frame.accel, frame.rate), (10, [9.80665, 0., 0.], [2.5, -1.5, 0.5]));
        // No changed ABS codes is a legitimate distinct report with its own time.
        let held = d.event(0, 0, 0, Some(12), 13).unwrap().unwrap();
        assert_eq!((held.ns, held.accel, held.rate), (12, frame.accel, frame.rate));
    }

    #[test]
    fn w13_relative_fraction_yields_counts_once_and_resets_on_lost_scope(){
        let mut aim=AimStream::default();
        let cfg=GyroConfig{behavior:GyroBehavior::AsMouse,activation:GyroActivation::AlwaysOn,
            deadzone_deg_s:0.0,sensitivity:1.0,..Default::default()};
        aim.configure(42,Some(cfg),GyroBias{calibrated:true,offset_deg_s:[0.,-1.,0.]});
        let input=GyroTriggerState::default();
        let at=|ms|TimedRate{clock:MotionClock::SdlDevice,ns:ms*1_000_000,degrees_per_second:[0.,-9.,0.]};
        let mut total=crate::vpad::RelativeMotion::default();
        for ms in [10u64,60,110,160,210] {
            total.accumulate(aim.relative(at(ms),input));
        }
        assert!(total.dx!=0||total.dy!=0);
        assert!(aim.relative(at(210),input).is_empty());
        assert!(!aim.begin_relative(false,input));
        assert!(aim.relative(at(230),input).is_empty());
        let next=TimedRate{clock:MotionClock::Evdev(9),..at(240)};
        assert!(aim.relative(next,input).is_empty());
        let mut replacement=AimStream::default();
        replacement.configure(42,Some(cfg),GyroBias::default());
        assert!(replacement.relative(at(250),input).is_empty());
    }

    #[test]
    fn w41_relative_half_count_cannot_move_a_stationary_axis() {
        let cfg = GyroConfig {
            behavior: GyroBehavior::AsMouse,
            activation: GyroActivation::ButtonHold,
            activation_button_mask: 0x1000,
            mouse_counts_per_deg: 1.0,
            sensitivity: 1.0,
            deadzone_deg_s: 0.0,
            ..Default::default()
        };
        let bias = GyroBias { calibrated: true, offset_deg_s: [0.0, -1.0, 0.0] };
        let held = GyroTriggerState { button_hold: true, ..Default::default() };
        let released = GyroTriggerState::default();
        let at = |ms: u64, yaw: f32| motion(ms * 1_000_000, MotionClock::SdlDevice, [0.0, -1.0 - yaw, 0.0]);

        for direction in [-1, 1] {
            let mut aim = AimStream::default();
            aim.configure(42, Some(cfg), bias);
            assert!(!aim.admit_live(true, true, held)); // first observed press
            assert!(aim.admit_live(true, true, held)); // next report
            assert!(aim.relative(at(10, 0.0), held).is_empty());

            let half = 10.0 * direction as f32;
            let delta = aim.relative(at(60, half), held);
            assert_eq!((delta.dx, delta.dy), (direction, 0));
            for ms in [110, 160, 210] {
                assert!(aim.relative(at(ms, 0.0), held).is_empty());
            }
            assert!(aim.relative(at(260, half), held).is_empty()); // old fraction preserved
            assert_eq!(aim.relative(at(310, half), held).dx, direction);

            assert!(!aim.admit_live(true, false, released));
            assert!(!aim.admit_live(true, true, held)); // reject the re-press batch
            assert!(!aim.admit_live(true, false, held)); // held reports cannot re-open
            assert!(aim.admit_live(true, true, held));
            assert!(aim.relative(at(360, 0.0), held).is_empty()); // re-anchor
            let sub_half = 8.0 * direction as f32;
            assert!(aim.relative(at(410, sub_half), held).is_empty());
            assert_eq!(aim.relative(at(460, sub_half), held).dx, direction); // old fraction cleared
        }
    }

    use super::*;

    fn mouse_cfg() -> GyroConfig {
        GyroConfig { behavior: GyroBehavior::AsMouse, deadzone_deg_s: 0.,
            ..Default::default() }
    }

    fn motion(ns: u64, clock: MotionClock, degrees_per_second: [f32; 3]) -> TimedRate {
        TimedRate { ns, clock, degrees_per_second }
    }

    #[test]
    fn ui_w19_imu_sdl_cache_keeps_original_report_clock_ns_and_receive_age() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let mut lease = FreshSdlRates::default();
        let first = motion(80, MotionClock::SdlDevice, [1.0; 3]);
        assert!(lease.accept(first, start));
        let repeat = start + Duration::from_millis(33);
        assert!(!lease.accept(first, repeat));
        let (held, received) = lease.current_report(repeat).unwrap();
        assert_eq!((held.clock, held.ns, received), (MotionClock::SdlDevice, 80, start));
        assert!(lease.accept(motion(200, MotionClock::Sdl, [1.0; 3]), repeat));
        assert!(lease.take_clock_change());
        assert!(!lease.take_clock_change());
        let (independent, received) = lease.current_report(repeat).unwrap();
        assert_eq!((independent.clock, independent.ns, received), (MotionClock::Sdl, 200, repeat));
        assert!(lease.current_report(repeat + Duration::from_millis(150)).is_none());
    }

    #[test]
    fn w10_k6_sdl_stale_duplicate_cannot_keep_a_stick_active_or_cross_instances() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let later = |ms| start + Duration::from_millis(ms);
        let mut first = FreshSdlRates::default();
        let mut twin = FreshSdlRates::default();
        let sample = motion(41, MotionClock::SdlDevice, [4., 5., 6.]);
        assert!(first.accept(sample, start));
        assert_eq!(first.current(later(149)), Some(sample.degrees_per_second));
        assert!(!first.accept(sample, later(149)));
        assert!(first.expire(later(150)));
        assert_eq!(first.current(later(150)), None);
        assert!(!first.accept(sample, later(151)));
        assert_eq!(first.current(later(151)), None);
        assert!(twin.accept(sample, later(152))); // independent device, same sensor stamp
        assert_eq!(first.current(later(152)), None);
        assert!(first.accept(motion(42, MotionClock::SdlDevice, [0.; 3]), later(153)));
        assert_eq!(first.current(later(153)), Some([0.; 3]));
    }

    #[test]
    fn w10_k6_sdl_bad_reports_neutralize_and_reject_stale_after_route_loss() {
        let now = std::time::Instant::now();
        let mut lease = FreshSdlRates::default();
        assert!(lease.accept(motion(10, MotionClock::SdlDevice, [1.; 3]), now));
        assert!(lease.accept(motion(100, MotionClock::Sdl, [2.; 3]), now));
        assert!(!lease.accept(motion(10, MotionClock::SdlDevice, [3.; 3]), now));
        // W39 deliberately invalidates the held value on a strict reversal.
        assert!(lease.take_discontinuity());
        assert_eq!(lease.current(now), None);
        assert!(!lease.accept(motion(101, MotionClock::SdlDevice, [f32::NAN; 3]), now));
        assert!(lease.take_discontinuity());
        assert!(!lease.take_discontinuity());
        assert_eq!(lease.current(now), None);
        lease.discard();
        assert!(!lease.accept(motion(99, MotionClock::Sdl, [3.; 3]), now));
        assert_eq!(lease.current(now), None);
    }

    #[test]
    fn w51_sdl_duplicate_timestamp_requires_identical_rates_even_after_clock_switch() {
        use std::time::{Duration, Instant};
        let epoch = Instant::now();
        let first = motion(40_000_000, MotionClock::SdlDevice, [1., -8., 0.]);
        let second = motion(90_000_000, MotionClock::Sdl, [0., -30., 0.]);
        let mut rates = FreshSdlRates::default();
        assert!(rates.accept(first, epoch));
        assert!(rates.accept(second, epoch));
        assert!(rates.take_clock_change());
        // An honest replay on either clock must not retire or renew the
        // actual current report.
        let later = epoch + Duration::from_millis(8);
        assert!(!rates.accept(first, later));
        assert!(!rates.accept(second, later));
        assert!(!rates.take_discontinuity());
        assert_eq!(rates.current_report(later).unwrap().1, epoch);
        // Two different angular velocities cannot refer to the same sensor
        // report. Invalidate even when the contradictory report's clock is
        // no longer selected. The watermark survives so no replay reopens it.
        let conflict = TimedRate { degrees_per_second: [1., 800., 0.], ..first };
        assert!(!rates.accept(conflict, later));
        assert!(rates.take_discontinuity());
        assert!(rates.current(later).is_none());
        assert!(!rates.accept(first, later));
        assert!(!rates.accept(second, later));
        assert!(rates.current(later).is_none());
        let new = TimedRate { ns: second.ns + 8_000_000, ..second };
        assert!(rates.accept(new, later));
        assert_eq!(rates.current(later), Some(second.degrees_per_second));
        assert!(!rates.take_discontinuity());
        // A malformed same-clock repeated sample is not an innocent repeat.
        let malformed = TimedRate { degrees_per_second: [0., f32::NAN, 0.], ..new };
        assert!(!rates.accept(malformed, later));
        assert!(rates.take_discontinuity());
        assert!(rates.current(later).is_none());
    }

    #[test]
    fn w52_unstamped_sdl_fallback_retires_held_stick_and_mouse_fraction() {
        use std::time::{Duration, Instant};
        let epoch = Instant::now();
        let held = GyroTriggerState { button_hold: true, ..Default::default() };
        let rate = [0., -8., 0.];
        let sample = |ms: u64| motion(ms * 1_000_000, MotionClock::SdlDevice, rate);
        let at = |ms| epoch + Duration::from_millis(ms);

        for behavior in [GyroBehavior::AsRightStick, GyroBehavior::AsMouse] {
            let mut reports = FreshSdlRates::default();
            let mut aim = AimStream::default();
            let cfg = GyroConfig {
                behavior,
                activation: GyroActivation::ButtonHold,
                activation_button_mask: 0x1000,
                ..mouse_cfg()
            };
            aim.configure(42, Some(cfg), GyroBias::default());
            assert!(reports.accept(sample(1), at(0)));
            assert!(!aim.admit_scoped_live(true, false, true, held));
            assert!(reports.accept(sample(9), at(8)));
            assert!(aim.admit_scoped_live(true, true, true, held));
            assert!(reports.accept(sample(59), at(58)));
            if behavior == GyroBehavior::AsMouse {
                assert!(aim.relative_batch([sample(9), sample(59)].into_iter(), held).is_empty());
                assert!(aim.remainder[0] > 0.0); // 0.4 count before the bad event
            } else {
                assert!(matches!(aim.gamepad(reports.current(at(58)), held),
                    Some(GyroOutput::RightStick { x, .. }) if x > 0.0));
            }

            // The production reader uses the SDL event clock when the
            // device clock is absent. Here neither supplied a timestamp.
            assert!(!reports.accept(motion(0, MotionClock::Sdl, rate), at(59)));
            assert!(reports.current_report(at(59)).is_none());
            assert!(reports.take_discontinuity());
            aim.retire_live(); // same transition as the SDL producer
            assert_eq!(aim.remainder, [0.0; 2]);
            assert!(!reports.accept(sample(59), at(60))); // watermark survived
            assert!(!aim.admit_scoped_live(false, false, false, held));
            assert!(reports.accept(sample(69), at(68)));
            assert!(!aim.admit_scoped_live(true, false, true, held)); // new anchor only
            assert!(reports.accept(sample(79), at(78)));
            assert!(aim.admit_scoped_live(true, true, true, held));
            if behavior == GyroBehavior::AsMouse {
                assert!(aim.relative(sample(79), held).is_empty());
                assert!(aim.relative(sample(129), held).is_empty()); // no stale 0.4 carried
                assert_eq!(aim.relative(sample(179), held).dx, 1); // subcounts still accumulate
            } else {
                assert!(matches!(aim.gamepad(reports.current(at(78)), held),
                    Some(GyroOutput::RightStick { x, .. }) if x > 0.0));
            }
        }
    }

    #[test]
    fn w51_sdl_one_drained_backlog_retires_live_output_without_losing_next_real_motion() {
        use std::time::{Duration, Instant};
        let epoch = Instant::now();
        let held = GyroTriggerState { button_hold: true, ..Default::default() };
        let released = GyroTriggerState::default();
        for clock in [MotionClock::Sdl, MotionClock::SdlDevice] {
            for behavior in [GyroBehavior::AsRightStick, GyroBehavior::AsLeftStick,
                GyroBehavior::AsDpad, GyroBehavior::AsMouse] {
                let cfg = GyroConfig { behavior, activation: GyroActivation::ButtonHold,
                    activation_button_mask: 0x1000, ..mouse_cfg() };
                let mut cache = FreshSdlRates::default();
                let mut aim = AimStream::default();
                aim.configure(42, Some(cfg), GyroBias::default());
                let sample = |ms: u64| motion(ms * 1_000_000, clock, [0., -100., 0.]);
                // Actual scope admission: acquisition cannot use its drained
                // sample. Later live reports and the old healthy scope can.
                assert!(cache.accept(sample(1), epoch));
                assert!(!aim.admit_scoped_live(true, false, true, held));
                let next = epoch + Duration::from_millis(8);
                assert!(cache.accept(sample(9), next));
                assert!(!cache.take_discontinuity());
                assert!(aim.admit_scoped_live(true, true, true, held));
                if behavior == GyroBehavior::AsMouse {
                    assert!(aim.relative(sample(9), held).is_empty());
                } else {
                    assert!(aim.gamepad(cache.current(next), held).is_some());
                }
                // The SDL production pump gives every event in this poll the
                // same receipt Instant. No adjacent delta is >=150ms, but
                // their total relative to the existing 9ms anchor is 150ms.
                let drained = next + Duration::from_millis(8);
                for ms in [49, 99, 149, 159] {
                    assert!(cache.accept(sample(ms), drained));
                }
                assert!(cache.take_discontinuity());
                // The producer retires the scope before admitting or
                // integrating the drained batch. A fresh newest sample is
                // not permission to replay all the preceding old movement.
                aim.retire_live();
                assert!(!aim.admit_scoped_live(true, false, true, held));
                assert!(cache.current(drained).is_some());
                assert!(!aim.admit_scoped_live(true, true, false, held));
                assert_eq!(aim.remainder, [0.0; 2]);
                assert!(!aim.admit_scoped_live(true, true, false, released));
                let next = drained + Duration::from_millis(8);
                assert!(cache.accept(sample(167), next));
                assert!(!cache.take_discontinuity());
                assert!(!aim.admit_scoped_live(true, true, true, held));
                let next = next + Duration::from_millis(8);
                assert!(cache.accept(sample(175), next));
                assert!(!cache.take_discontinuity());
                assert!(aim.admit_scoped_live(true, true, true, held));
                if behavior == GyroBehavior::AsMouse {
                    assert!(aim.relative(sample(175), held).is_empty());
                    assert_eq!(aim.relative(sample(185), held).dx, 1);
                } else {
                    let output = aim.gamepad(cache.current(next), held);
                    assert!(matches!(output,
                        Some(GyroOutput::RightStick { x, .. } | GyroOutput::LeftStick { x, .. }) if x > 0.0)
                        || matches!(output, Some(GyroOutput::Dpad(d)) if d.right && !d.left));
                }
            }
        }
        // Distinct healthy deliveries do not accumulate a permanent backlog
        // fence, including sustained motion far longer than the expiry limit.
        let mut cache = FreshSdlRates::default();
        for ms in (1..=401).step_by(8) {
            let at = epoch + Duration::from_millis(ms);
            assert!(cache.accept(motion(ms * 1_000_000, MotionClock::SdlDevice, [0.; 3]), at));
            assert!(!cache.take_discontinuity());
        }
    }

    #[test]
    fn w10_k6_timed_admission_integrates_equal_angles_at_60_and_120_hz() {
        use std::time::{Duration, Instant};
        let simulate = |hz| {
            let epoch = Instant::now();
            let mut lease = FreshSdlRates::default();
            let mut stream = AimStream::default();
            stream.configure(42, Some(mouse_cfg()), GyroBias::default());
            let input = GyroTriggerState::default();
            let mut total = crate::vpad::RelativeMotion::default();
            for i in 0..=hz {
                let ns = 1 + i * 1_000_000_000 / hz;
                let now = epoch + Duration::from_nanos(ns);
                let report = motion(ns, MotionClock::SdlDevice, [1.25, -19.75, 0.]);
                if lease.accept(report, now) {
                    total.accumulate(stream.relative(report, input));
                }
                assert!(!lease.accept(report, now)); // duplicate must never reach the output
            }
            total
        };
        assert_eq!(simulate(60), crate::vpad::RelativeMotion { dx: 20, dy: -1 });
        assert_eq!(simulate(120), simulate(60));
    }

    #[test]
    fn w09_k6_scope_bias_and_aim_controls_enter_the_real_processor() {
        let sample = [0., 0., 12.];
        let cfg = GyroConfig {
            behavior: GyroBehavior::AsRightStick,
            orientation: GyroOrientation::ControllerFlat,
            activation: GyroActivation::LeftTriggerPull,
            deadzone_deg_s: 10.,
            sensitivity: 1.,
            stick_full_scale_deg_s: 90.,
            ..Default::default()
        };
        let held = GyroTriggerState { left_trigger: 1., ..Default::default() };
        let mut aim = AimStream::default();
        aim.configure(42, Some(cfg), GyroBias::default());
        assert_eq!(aim.gamepad(Some(sample), GyroTriggerState::default()), Some(GyroOutput::Inactive));
        let x = |output| match output {
            Some(GyroOutput::RightStick { x, .. }) => x.abs(),
            value => panic!("expected a right stick sample, got {value:?}"),
        };
        let base = x(aim.gamepad(Some(sample), held));
        assert!(base > 0.);
        aim.configure(42, Some(GyroConfig { sensitivity: 2., ..cfg }), GyroBias::default());
        assert!((x(aim.gamepad(Some(sample), held)) - 2. * base).abs() < 1e-6);
        let bias = GyroBias { calibrated: true, offset_deg_s: [0., 0., 3.] };
        aim.configure(42, Some(cfg), bias);
        assert_eq!(x(aim.gamepad(Some(sample), held)), 0.);

        // Updating calibration on the actual relative pipeline fences all
        // accumulated counts, rather than replaying the previous bias's tail.
        aim.configure(42, Some(GyroConfig { behavior: GyroBehavior::AsMouse, ..cfg }), GyroBias::default());
        aim.stamp = Some((MotionClock::Sdl, 123));
        aim.remainder = [400_000_000.0, -400_000_000.0]; // ±0.4 pointer counts
        assert!(aim.configure(42, Some(GyroConfig { behavior: GyroBehavior::AsMouse, ..cfg }), bias));
        assert_eq!(aim.stamp, None);
        assert_eq!(aim.remainder, [0.; 2]);
    }

    #[test]
    fn w08_k6_same_velocity_has_same_integral_60_120_hz() {
        let exercise = |hz: u64| {
            let mut stream = AimStream::default();
            stream.configure(12, Some(mouse_cfg()), GyroBias::default());
            let input = GyroTriggerState::default();
            let mut recorded = Vec::new();
            for frame in 0..=hz {
                let sample = motion(1 + frame * 1_000_000_000 / hz, MotionClock::Sdl, [1.25, -19.75, 0.]);
                let out = stream.relative(sample, input);
                if !out.is_empty() { recorded.push(out); }
                assert!(stream.relative(sample, input).is_empty());
            }
            let mut total = crate::vpad::RelativeMotion::default();
            for event in recorded { total.accumulate(event); }
            total
        };
        assert_eq!(exercise(60), crate::vpad::RelativeMotion { dx: 20, dy: -1 });
        assert_eq!(exercise(120), exercise(60));
    }

    #[test]
    fn w08_k6_relative_resets_on_gap_source_game_suspend_and_unplug() {
        let mut stream = AimStream::default();
        let input = GyroTriggerState::default();
        let sample = |ms, clock| motion(ms * 1_000_000, clock, [0., -8., 0.]);
        stream.configure(3, Some(mouse_cfg()), GyroBias::default());
        assert!(stream.relative(sample(10_u64, MotionClock::Sdl), input).is_empty()); // anchor only
        assert!(stream.relative(sample(60, MotionClock::Sdl), input).is_empty()); // +0.4
        assert!(stream.relative(sample(520, MotionClock::Sdl), input).is_empty()); // old fraction discarded
        assert_eq!(stream.relative(sample(620, MotionClock::Sdl), input).dx, 1);
        assert!(stream.relative(sample(610, MotionClock::Sdl), input).is_empty());
        assert!(stream.relative(sample(630, MotionClock::Evdev(1)), input).is_empty());
        assert!(stream.relative(sample(680, MotionClock::Evdev(1)), input).is_empty());
        stream.configure(4, Some(mouse_cfg()), GyroBias::default());
        assert!(stream.relative(sample(730, MotionClock::Evdev(1)), input).is_empty());
        assert!(!stream.begin_relative(false, input));
        assert!(stream.relative(sample(800, MotionClock::Evdev(1)), input).is_empty());
        let mut replacement = AimStream::default();
        replacement.configure(4, Some(mouse_cfg()), GyroBias::default());
        assert!(replacement.relative(sample(820, MotionClock::Evdev(1)), input).is_empty());
    }

    #[test]
    fn w37_mouse_half_count_is_quiet_at_calibrated_neutral_and_preserves_subcounts() {
        let mut aim = AimStream::default();
        let neutral = [1., -2., 0.];
        aim.configure(42, Some(mouse_cfg()), GyroBias {
            offset_deg_s: neutral,
            calibrated: true,
        });
        let input = GyroTriggerState::default();
        let sample = |tick, rate| motion(1 + tick * 125_000_000_u64, MotionClock::Sdl, rate);
        assert!(aim.relative(sample(0, neutral), input).is_empty());
        assert_eq!(aim.relative(sample(1, [13., -14., 0.]), input),
            crate::vpad::RelativeMotion { dx: 2, dy: -2 });
        for tick in 2..=4 {
            assert!(aim.relative(sample(tick, neutral), input).is_empty());
        }
        let counts = aim.relative_batch((5..=9).map(|tick| sample(tick, [1., -4., 0.])), input);
        assert_eq!(counts, crate::vpad::RelativeMotion { dx: 1, dy: 0 });
    }

    #[test]
    fn m43h_same_half_count_is_independent_of_sample_cadence() {
        let cfg = GyroConfig { orientation: GyroOrientation::ControllerFlat,
            inversion: AxisInversion { invert_x: true, invert_y: false }, ..mouse_cfg() };
        let bias = GyroBias { calibrated: true, offset_deg_s: [1., -2., 0.5] };
        let trigger = GyroTriggerState::default();
        for sign in [-1, 1] {
            let rate = 2.5 * sign as f32;
            let raw = [1. + rate, -2., 0.5 + rate];
            for (elapsed, magnitude) in [(999_999_999_u64, 2), (1_000_000_000, 3),
                                           (1_000_000_001, 3)] {
                for (first, second) in [(30_u64, 30_u64), (60, 60), (120, 120), (30, 120), (120, 30)] {
                    let mut aim = AimStream::default();
                    aim.configure(42, Some(cfg), bias);
                    let start = 1_u64;
                    let split = elapsed / 2;
                    let times = (0..=first).map(|i| start + split * i / first)
                        .chain((1..=second).map(|i| start + split + (elapsed - split) * i / second));
                    let mut total = crate::vpad::RelativeMotion::default();
                    for ns in times {
                        let s = motion(ns, MotionClock::SdlDevice, raw);
                        total.accumulate(aim.relative_batch([s, s].into_iter(), trigger));
                    }
                    assert_eq!((total.dx, total.dy), (sign * magnitude, -sign * magnitude),
                        "half-count boundary: elapsed={elapsed}, cadence=({first},{second}), sign={sign}");
                }
            }
        }
    }

    #[test]
    fn m43h_gain_switch_and_gap_never_reuse_a_clock_or_fraction() {
        let cfg = GyroConfig { orientation: GyroOrientation::ControllerFlat,
            inversion: AxisInversion { invert_x: true, invert_y: false }, ..mouse_cfg() };
        let bias = GyroBias { calibrated: true, offset_deg_s: [1., -2., 0.5] };
        let mut aim = AimStream::default();
        let trigger = GyroTriggerState::default();
        let at = |ms: u64, speed: f32| motion(1 + ms * 1_000_000, MotionClock::SdlDevice,
            [1. + speed, -2., 0.5 + speed]);
        assert!(aim.configure(42, Some(cfg), bias));
        assert!(aim.relative(at(0, 4.), trigger).is_empty());
        assert!(aim.relative(at(100, 4.), trigger).is_empty()); // both axes hold 0.4
        let faster = GyroConfig { sensitivity: 2., ..cfg };
        assert!(aim.configure(42, Some(faster), bias));
        assert!(aim.relative(at(100, 4.), trigger).is_empty()); // cached, not an anchor
        assert!(aim.relative(at(110, 4.), trigger).is_empty());
        assert!(aim.relative(at(160, 4.), trigger).is_empty()); // no old fraction
        assert!(aim.relative(at(160, 4.), trigger).is_empty());
        let fresh = aim.relative(at(210, 4.), trigger);
        assert_eq!((fresh.dx, fresh.dy), (1, -1));
        // One delivery straddles expiry: retire any preceding integrated
        // counts, do not pay for the gap, and start counting anew.
        let gap = aim.relative_batch([at(260, 40.), at(410, 40.)].into_iter(), trigger);
        assert!(gap.is_empty());
        assert!(aim.relative(at(460, 0.), trigger).is_empty()); // calibrated rest
        assert!(aim.relative(at(510, 4.), trigger).is_empty());
        let next = aim.relative(at(560, 4.), trigger);
        assert_eq!((next.dx, next.dy), (1, -1));
        let active = aim.processor.as_ref().unwrap();
        assert_eq!(active.bias(), bias);
        assert_eq!(active.config(), faster);
    }

    #[test]
    fn w44_native_reports_integrate_equal_time_at_60_120_240_hz_even_at_limit() {
        let trigger = GyroTriggerState::default();
        let bias = GyroBias { calibrated: true, offset_deg_s: [1., -2., 0.] };
        for clock in [MotionClock::Evdev(7), MotionClock::SdlDevice] {
            for (cfg, rate, expected) in [
                (GyroConfig { deadzone_deg_s: 2., ..mouse_cfg() },
                    [1., -22., 0.], crate::vpad::RelativeMotion { dx: 18, dy: 0 }),
                (GyroConfig { sensitivity: MAX_SENSITIVITY, mouse_counts_per_deg: 100.,
                    ..mouse_cfg() }, [1801., -1802., 0.],
                    crate::vpad::RelativeMotion { dx: 40_000, dy: -40_000 }),
            ] {
                for hz in [60_u64, 120, 240] {
                    let mut aim = AimStream::default();
                    aim.configure(42, Some(cfg), bias);
                    assert!(aim.admit_live(true, true, trigger));
                    let mut total = crate::vpad::RelativeMotion::default();
                    let mut reports = EvdevReports::default();
                    assert!(reports.seed([(0, 10); 6], 1));
                    let mut sdl = FreshSdlRates::default();
                    let epoch = std::time::Instant::now();
                    let mut admit = |ns, rate: [f32; 3]| {
                        if matches!(clock, MotionClock::Evdev(_)) {
                            for (axis, value) in rate.into_iter().enumerate() {
                                assert!(reports.event(3, 3 + axis as u16, (value * 10.) as i32,
                                    None, ns).unwrap().is_none());
                            }
                            let frame = reports.event(0, 0, 0, Some(ns), ns).unwrap().unwrap();
                            motion(frame.ns, clock, frame.rate)
                        } else {
                            let sample = motion(ns, clock, rate);
                            assert!(sdl.accept(sample, epoch + std::time::Duration::from_nanos(ns)));
                            sample
                        }
                    };
                    for frame in 0..=hz {
                        let sample = admit(2 + frame * 1_000_000_000 / hz, rate);
                        total.accumulate(aim.relative(sample, trigger));
                        assert!(aim.relative(sample, trigger).is_empty()); // no duplicate counts
                    }
                    assert_eq!(total, expected, "clock={clock:?}, hz={hz}");
                    // Direction reverses for an equal interval, including at
                    // the safety ceiling; unchanged neutral never pays a fraction.
                    let opposite = std::array::from_fn(|i| 2.0 * bias.offset_deg_s[i] - rate[i]);
                    for frame in 1..=hz {
                        total.accumulate(aim.relative(
                            admit(1_000_000_002 + frame * 1_000_000_000 / hz, opposite), trigger));
                    }
                    assert!(total.is_empty(), "opposite equal motion drift at {hz}Hz");
                    for frame in 1..=hz {
                        assert!(aim.relative(
                            admit(2_000_000_002 + frame * 1_000_000_000 / hz,
                                bias.offset_deg_s), trigger).is_empty());
                    }
                }
            }
        }
    }

    #[test]
    fn w44_activation_timeout_recalibration_and_reconnect_discard_fraction_at_each_rate() {
        use std::time::{Duration, Instant};
        let cfg = GyroConfig { activation: GyroActivation::ButtonHold,
            activation_button_mask: 0x1000, ..mouse_cfg() };
        let held = GyroTriggerState { button_hold: true, ..Default::default() };
        let released = GyroTriggerState::default();
        let bias = GyroBias { calibrated: true, offset_deg_s: [0., -4., 0.] };
        let rate = [0., -16., 0.]; // 12 counts/s, subcount at all three intervals
        for hz in [60_u64, 120, 240] {
            let dt = 1_000_000_000 / hz;
            let epoch = Instant::now();
            let mut cache = FreshSdlRates::default();
            let mut aim = AimStream::default();
            aim.configure(42, Some(cfg), bias);
            assert!(!aim.admit_live(true, true, held));
            assert!(aim.admit_live(true, true, held));
            let sample = |ns| motion(ns, MotionClock::SdlDevice, rate);
            assert!(cache.accept(sample(1), epoch + Duration::from_nanos(1)));
            assert!(aim.relative(sample(1), held).is_empty());
            assert!(cache.accept(sample(1 + dt), epoch + Duration::from_nanos(1 + dt)));
            assert!(aim.relative(sample(1 + dt), held).is_empty());
            assert!(aim.remainder[0] > 0.0);
            assert!(!aim.admit_live(true, false, released));
            assert_eq!(aim.remainder, [0.0; 2]);
            assert!(!aim.admit_live(true, false, held));
            assert!(!cache.accept(sample(1 + dt), epoch + Duration::from_nanos(dt + 1)));
            assert!(!aim.admit_live(true, false, held)); // a cached report does not re-arm
            assert!(aim.admit_live(true, true, held));
            for i in 2..=3 {
                let ns = 1 + i * dt;
                assert!(cache.accept(sample(ns), epoch + Duration::from_nanos(ns)));
                assert!(aim.relative(sample(ns), held).is_empty());
            }
            assert!(aim.remainder[0] > 0.0);

            let after_timeout = 1 + 3 * dt + 150_000_000;
            assert!(cache.expire(epoch + Duration::from_nanos(after_timeout)));
            assert!(!aim.admit_live(false, false, held));
            assert_eq!(aim.remainder, [0.0; 2]);
            assert!(!aim.admit_live(true, true, held));
            assert!(aim.admit_live(true, true, held));
            assert!(cache.accept(sample(after_timeout), epoch + Duration::from_nanos(after_timeout)));
            assert!(cache.take_discontinuity());
            assert!(aim.relative(sample(after_timeout), held).is_empty());
            assert!(cache.accept(sample(after_timeout + dt), epoch + Duration::from_nanos(after_timeout + dt)));
            assert!(aim.relative(sample(after_timeout + dt), held).is_empty());
            assert!(aim.remainder[0] > 0.0);

            // A new calibration changes the bias, not the physical source or
            // gate. The old fractional movement is not part of the new bias.
            let new_bias = GyroBias { calibrated: true, offset_deg_s: rate };
            assert!(aim.configure(42, Some(cfg), new_bias));
            assert_eq!(aim.remainder, [0.0; 2]);
            assert!(!aim.admit_live(true, true, held));
            assert!(aim.admit_live(true, true, held));
            for i in 2..=3 {
                assert!(aim.relative(sample(after_timeout + i * dt), held).is_empty());
            }
            // Replug uses an independent reader, not the old calibration or
            // timestamp watermark. Its first report never emits a jump.
            let mut replacement = AimStream::default();
            replacement.configure(42, Some(cfg), GyroBias::default());
            assert!(!replacement.admit_live(true, true, held));
            assert!(replacement.admit_live(true, true, held));
            assert!(replacement.relative(motion(1, MotionClock::Evdev(8), rate), held).is_empty());
            assert_eq!(replacement.remainder, [0.0; 2]);
        }
    }

    #[test]
    fn w37_mode_switch_preserves_calibrated_neutral_without_replaying_mouse_fraction() {
        let mut aim = AimStream::default();
        let bias = GyroBias { offset_deg_s: [2., -3., 0.], calibrated: true };
        let move_rate = [2., -11., 0.];
        let input = GyroTriggerState::default();
        let cfg = mouse_cfg();
        let sample = |tick| motion(1 + tick * 50_000_000_u64, MotionClock::SdlDevice, move_rate);
        aim.configure(42, Some(cfg), bias);
        assert!(aim.relative(sample(0), input).is_empty());
        assert!(aim.relative(sample(1), input).is_empty()); // 0.4 count retained
        assert!(aim.configure(42, Some(GyroConfig { behavior: GyroBehavior::AsLeftStick, ..cfg }), bias));
        assert_eq!(aim.gamepad(Some(bias.offset_deg_s), input),
            Some(GyroOutput::LeftStick { x: 0., y: 0. }));
        assert!(matches!(aim.gamepad(Some(move_rate), input), Some(GyroOutput::LeftStick { x, .. }) if x > 0.));
        assert!(aim.relative(sample(2), input).is_empty());
        assert!(aim.configure(42, Some(cfg), bias));
        assert!(aim.gamepad(Some(move_rate), input).is_none());
        assert!(aim.relative(sample(3), input).is_empty());
        assert!(aim.relative(sample(4), input).is_empty());
        assert_eq!(aim.relative(sample(5), input).dx, 1);
    }

    #[test]
    fn w37_sdl_batch_drops_pre_gap_counts_and_anchors_at_freshness_limit() {
        for clock in [MotionClock::Sdl, MotionClock::SdlDevice] {
            for gap_ns in [150_000_000_u64, 200_000_000] {
                let mut aim = AimStream::default();
                aim.configure(42, Some(mouse_cfg()), GyroBias::default());
                let input = GyroTriggerState::default();
                let sample = |ns, speed: f32| motion(ns, clock, [0., -speed, 0.]);
                let restart = 51_000_000 + gap_ns;
                // Build a fraction in a previous pass, then build a whole
                // count before a gap in this delivery. Both must be dropped.
                assert!(aim.relative(sample(1_000_000, 8.), input).is_empty());
                assert!(aim.relative(sample(41_000_000, 8.), input).is_empty());
                let delta = aim.relative_batch([
                    sample(51_000_000, 100.),
                    sample(restart, 100.),
                    sample(restart + 40_000_000, 8.),
                ].into_iter(), input);
                assert!(delta.is_empty());
                assert_eq!(aim.relative(sample(restart + 80_000_000, 8.), input).dx, 1);
            }
        }
    }

    #[test]
    fn w08_k6_pointer_and_gamepad_outputs_do_not_duplicate_the_other_channel() {
        let mut first = AimStream::default();
        let mut twin = AimStream::default();
        let input = GyroTriggerState::default();
        let bias = GyroBias { calibrated: true, offset_deg_s: [0., -1., 0.] };
        first.configure(3, Some(mouse_cfg()), bias);
        twin.configure(3, Some(GyroConfig { behavior: GyroBehavior::AsRightStick,
            ..mouse_cfg() }), bias);
        let rate = [0., -16., 0.];
        let mut pointer_record = Vec::new();
        let mut pad_record = Vec::new();
        for timestamp in [10_000_000, 110_000_000] {
            let sensor = motion(timestamp, MotionClock::Sdl, rate);
            assert!(first.gamepad(Some(rate), input).is_none());
            let rel = first.relative(sensor, input);
            if !rel.is_empty() { pointer_record.push(rel); }
            assert!(twin.relative(sensor, input).is_empty());
            pad_record.extend(twin.gamepad(Some(rate), input));
        }
        assert_eq!(pointer_record, vec![crate::vpad::RelativeMotion { dx: 2, dy: 0 }]);
        assert!(pad_record.iter().all(|out| matches!(out, GyroOutput::RightStick { x, .. } if *x > 0.)));
        assert_eq!(pad_record.len(), 2);
    }


    // Use the same sanitized serde representation as save_config/load_config,
    // in memory: no user preference, device or live settings singleton.
    fn m46l_range_readback(config: GyroConfig) -> GyroConfig {
        let bytes = serde_json::to_vec_pretty(&config.clamped()).unwrap();
        serde_json::from_slice::<GyroConfig>(&bytes).unwrap().clamped()
    }

    #[test]
    fn m46l_gyro_legal_endpoints_preserve_independent_units_and_inversion() {
        for sensitivity in [MIN_SENSITIVITY, MAX_SENSITIVITY] {
            for deadzone_deg_s in [MIN_DEADZONE_DEG_S, MAX_DEADZONE_DEG_S] {
                for inversion in [AxisInversion { invert_x: true, invert_y: false },
                    AxisInversion { invert_x: false, invert_y: true }] {
                    let requested = GyroConfig { behavior: GyroBehavior::AsRightStick,
                        sensitivity, deadzone_deg_s, inversion, ..Default::default() };
                    let read = m46l_range_readback(requested);
                    assert_eq!(read, requested);
                    assert_eq!(GyroProcessor::new(read, true).config(), requested);
                    let encoded = serde_json::to_value(read).unwrap();
                    assert!(approx_eq(encoded["sensitivity"].as_f64().unwrap() as f32, sensitivity, 1e-6));
                    assert!(approx_eq(encoded["deadzone_deg_s"].as_f64().unwrap() as f32, deadzone_deg_s, 1e-6));
                    assert_eq!(encoded["inversion"]["invert_x"].as_bool(), Some(inversion.invert_x));
                    assert_eq!(encoded["inversion"]["invert_y"].as_bool(), Some(inversion.invert_y));
                }
            }
        }
    }

    #[test]
    fn m46l_gyro_invalid_numeric_readback_changes_only_its_own_field() {
        let inv = AxisInversion { invert_x: true, invert_y: false };
        let base = GyroConfig { behavior: GyroBehavior::AsMouse, sensitivity: MAX_SENSITIVITY,
            deadzone_deg_s: MIN_DEADZONE_DEG_S, inversion: inv, ..Default::default() };
        let mut processor = GyroProcessor::new(base, true);
        for (bad, expected) in [(f32::NAN, DEFAULT_SENSITIVITY), (f32::INFINITY, DEFAULT_SENSITIVITY),
            (f32::NEG_INFINITY, DEFAULT_SENSITIVITY), (-3.0, MIN_SENSITIVITY), (300.0, MAX_SENSITIVITY)] {
            let current = m46l_range_readback(GyroConfig { sensitivity: bad, ..base });
            assert_eq!(current, GyroConfig { sensitivity: expected, ..base });
            processor.set_config(current);
            assert_eq!(processor.config(), current);
        }
        for (bad, expected) in [(f32::NAN, DEFAULT_DEADZONE_DEG_S), (f32::INFINITY, DEFAULT_DEADZONE_DEG_S),
            (f32::NEG_INFINITY, DEFAULT_DEADZONE_DEG_S), (-3.0, MIN_DEADZONE_DEG_S), (300.0, MAX_DEADZONE_DEG_S)] {
            let current = m46l_range_readback(GyroConfig { deadzone_deg_s: bad, ..base });
            assert_eq!(current, GyroConfig { deadzone_deg_s: expected, ..base });
            processor.set_config(current);
            assert_eq!(processor.config(), current);
        }
        let signed_zero = m46l_range_readback(GyroConfig { deadzone_deg_s: -0.0, ..base });
        assert_eq!(signed_zero.deadzone_deg_s.to_bits(), 0.0f32.to_bits());
    }

    #[test]
    fn m46l_gyro_readback_drives_physical_deadzone_then_gain_and_axis_sign() {
        let trigger = GyroTriggerState::default();
        let high = m46l_range_readback(GyroConfig { behavior: GyroBehavior::AsRightStick,
            sensitivity: MAX_SENSITIVITY, deadzone_deg_s: MAX_DEADZONE_DEG_S,
            inversion: AxisInversion { invert_x: false, invert_y: true }, ..Default::default() });
        let mut processor = GyroProcessor::new(high, true);
        for exact in [0.0, 44.9, 45.0] {
            assert_eq!(processor.step([0.0, -exact, 0.0], trigger, 0.1),
                GyroOutput::RightStick { x:0.0,y:0.0 });
        }
        // 60 physical deg/s minus 45 deg/s, then 5x, normalized by 90 deg/s.
        let GyroOutput::RightStick{x,y} = processor.step([0.0,-60.0,0.0],trigger,0.1)
            else { panic!("right stick") };
        assert!(approx_eq(x,75.0/90.0,1e-5) && y == 0.0);
        let GyroOutput::RightStick{x,y} = processor.step([60.0,0.0,0.0],trigger,0.1)
            else { panic!("right stick") };
        assert!(x == 0.0 && approx_eq(y,-75.0/90.0,1e-5));
        let low = m46l_range_readback(GyroConfig { behavior: GyroBehavior::AsMouse,
            sensitivity: MIN_SENSITIVITY, deadzone_deg_s: MIN_DEADZONE_DEG_S,
            inversion: AxisInversion { invert_x: true, invert_y: false }, ..Default::default() });
        processor.set_config(low);
        let GyroOutput::MouseDelta{dx,dy} = processor.step([10.0,-20.0,0.0],trigger,0.1)
            else { panic!("mouse") };
        assert!(approx_eq(dx,-0.2,1e-5) && approx_eq(dy,-0.1,1e-5));
        assert_eq!(processor.config(),low);
    }

    #[test]
    fn m46l_gyro_isolated_saved_file_readback_keeps_exact_ranges() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic_gyro.json");
        let base = GyroConfig { behavior: GyroBehavior::AsRightStick,
            inversion: AxisInversion { invert_x: true, invert_y: false }, ..Default::default() };
        for config in [
            GyroConfig { sensitivity: MIN_SENSITIVITY, deadzone_deg_s: MAX_DEADZONE_DEG_S, ..base },
            GyroConfig { sensitivity: MAX_SENSITIVITY, deadzone_deg_s: MIN_DEADZONE_DEG_S,
                inversion: AxisInversion { invert_x: false, invert_y: true }, ..base },
            GyroConfig { sensitivity: f32::NAN, deadzone_deg_s: MAX_DEADZONE_DEG_S, ..base },
            GyroConfig { sensitivity: MAX_SENSITIVITY, deadzone_deg_s: f32::NEG_INFINITY, ..base },
        ] {
            save_config(&path, config).unwrap();
            let read = load_config(&path);
            assert_eq!(read, config.clamped());
            assert_eq!(GyroProcessor::new(read, true).config(), config.clamped());
            let disk: GyroConfig = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(disk, read);
        }
    }

    #[test]
    fn config_roundtrip_clamps_and_invalid_or_oversized_files_disable_output() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gyro_config.json");
        let cfg = GyroConfig { behavior: GyroBehavior::AsDpad, sensitivity: 7.0,
            activation: GyroActivation::LeftTriggerPull, ..GyroConfig::default() };
        save_config(&path, cfg).unwrap();
        assert_eq!(load_config(&path), cfg.clamped());
        save_config(&path, GyroConfig::default()).unwrap();
        assert_eq!(load_config(&path), GyroConfig::default());
        std::fs::write(&path, b"{").unwrap();
        assert_eq!(load_config(&path), GyroConfig::default());
        let mut oversized = serde_json::to_vec(&cfg).unwrap();
        oversized.resize(MAX_CONFIG_BYTES as usize + 1, b' ');
        std::fs::write(&path, oversized).unwrap();
        assert_eq!(load_config(&path), GyroConfig::default());
    }

    #[cfg(not(windows))]
    #[test]
    fn evdev_imu_uses_device_resolution_not_a_deck_or_ds5_constant() {
        for res in [16, 1024] {
            assert_eq!(evdev_rate(-90 * res, res), Some(-90.));
        }
        assert_eq!(evdev_rate(12, 0), None);
        assert_eq!(evdev_rate(12, -1), None);
    }

    #[test]
    fn accelerometer_only_and_invalid_gyro_cannot_calibrate() {
        let g = [0.0, std::f32::consts::FRAC_PI_2, 0.0];
        assert!(sdl_motion_frame(true, [1.; 3], false, [0.; 3]).is_none());
        assert!(sdl_motion_frame(true, [1.; 3], true, [f32::NAN; 3]).is_none());
        let (a, rate) = sdl_motion_frame(false, [1.; 3], true, g).unwrap();
        assert_eq!(a, [0.; 3]);
        assert!((rate[1].to_degrees() - 90.).abs() < 0.001);
    }

    fn approx_eq(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() <= eps
    }

    #[test]
    fn calibration_converges_and_rejects_motion_spikes() {
        let mut cal = GyroCalibrator::with_params(true, 4, 15.0);
        assert_eq!(cal.state(), CalibrationState::Idle);
        assert_eq!(cal.push_sample([0.0, 0.0, 0.0]), Err(GyroError::CalibrationNotStarted));

        cal.start().unwrap();
        assert_eq!(
            cal.push_sample([0.5, -1.0, 0.25]).unwrap(),
            CalibrationSampleOutcome::Accepted { collected: 1, target: 4 }
        );
        // Motion spike should be rejected without advancing collected count.
        assert_eq!(
            cal.push_sample([42.0, 0.0, 0.0]).unwrap(),
            CalibrationSampleOutcome::RejectedSpike { rejected_spikes: 1 }
        );
        // Non-finite sample should return NonFiniteSample error.
        assert_eq!(
            cal.push_sample([f32::NAN, 0.0, 0.0]),
            Err(GyroError::NonFiniteSample)
        );
        assert_eq!(
            cal.push_sample([0.9, -0.8, 0.05]).unwrap(),
            CalibrationSampleOutcome::Accepted { collected: 2, target: 4 }
        );
        assert_eq!(
            cal.push_sample([0.1, -1.2, 0.45]).unwrap(),
            CalibrationSampleOutcome::Accepted { collected: 3, target: 4 }
        );

        let completed = cal.push_sample([0.5, -1.0, 0.25]).unwrap();
        let bias = match completed {
            CalibrationSampleOutcome::Completed(b) => b,
            other => panic!("expected Completed, got {other:?}"),
        };
        assert!(bias.calibrated);
        assert!(approx_eq(bias.offset_deg_s[0], 0.5, 1e-4));
        assert!(approx_eq(bias.offset_deg_s[1], -1.0, 1e-4));
        assert!(approx_eq(bias.offset_deg_s[2], 0.25, 1e-4));
        assert_eq!(cal.state(), CalibrationState::Completed);
        assert_eq!(cal.progress(), 1.0);

        // Processor using committed bias should zero out stationary drift.
        let cfg = GyroConfig {
            behavior: GyroBehavior::AsRightStick,
            deadzone_deg_s: 0.0,
            ..GyroConfig::default()
        };
        let proc = GyroProcessor::with_bias(cfg, bias, true);
        assert_eq!(
            proc.step([0.5, -1.0, 0.25], GyroTriggerState::default(), 0.016),
            GyroOutput::RightStick { x: 0.0, y: 0.0 }
        );
    }

    #[test]
    fn m27a_native_calibration_timed_scope_deadzone_mouse_and_stick() {
        use crate::pads::{GYRO_REPORT_MAX_AGE, apply_gyro_calibration, gyro_calibration_snapshot};
        use crate::pads::inspection::{GyroEndpoint, GyroSource};
        use std::time::{Duration, Instant};
        let id = "synthetic-m27a-calibration-stream";
        let mut owner = GyroEndpoint::default();
        let empty = GyroBias::default();
        assert_eq!(owner.observe(Some(id), Some(GyroSource::Sdl3)), empty);
        let (scope, _) = gyro_calibration_snapshot(id).unwrap();
        let mut meter = GyroCalibrator::new(true);
        meter.start().unwrap();
        let mut rates = FreshSdlRates::default();
        let epoch = Instant::now();
        let mut ns = 1_u64;
        let mut publish = |raw| {
            ns += 10_000_000;
            let now = epoch + Duration::from_nanos(ns);
            assert!(rates.accept(motion(ns, MotionClock::SdlDevice, raw), now));
            rates.current_report(now).unwrap().0
        };

        // Low-variance rotation below the spike threshold, including a turn
        // distributed across axes. Neither window may become a zero offset.
        for moving in [[0., -8., 0.], [1.125, 1.125, 0.]] {
            for _ in 0..DEFAULT_CALIBRATION_SAMPLES {
                let report = publish(moving);
                assert!(!matches!(meter.push_sample(report.degrees_per_second).unwrap(),
                    CalibrationSampleOutcome::Completed(_)));
            }
            assert_eq!(meter.progress(), 0.);
            assert_eq!(gyro_calibration_snapshot(id).unwrap().1, empty);
        }
        let raw = [0.25, -0.5, 0.125];
        for n in 1..=DEFAULT_CALIBRATION_SAMPLES {
            let report = publish(raw);
            let outcome = meter.push_sample(report.degrees_per_second).unwrap();
            assert_eq!(matches!(outcome, CalibrationSampleOutcome::Completed(_)), n == DEFAULT_CALIBRATION_SAMPLES);
        }
        assert!(apply_gyro_calibration(&scope, meter.bias()));
        let bias = owner.observe(Some(id), Some(GyroSource::Sdl3));
        assert_eq!(bias, GyroBias { offset_deg_s: raw, calibrated: true });

        let cfg = GyroConfig { behavior: GyroBehavior::AsMouse, activation: GyroActivation::AlwaysOn,
            deadzone_deg_s: 0.5, ..Default::default() };
        let mut mouse = AimStream::default();
        let mut stick = AimStream::default();
        mouse.configure(42, Some(cfg), bias);
        let scfg = GyroConfig { behavior: GyroBehavior::AsRightStick, ..cfg };
        stick.configure(42, Some(scfg), bias);
        let gate = GyroTriggerState::default();
        for aim in [&mut mouse, &mut stick] {
            assert!(!aim.admit_scoped_live(true, false, true, gate));
        }
        let mut total = crate::vpad::RelativeMotion::default();
        // Both native consumers use the same actual timed stream, raw bias
        // and radial deadzone. Boundary is quiet; one subcount/s accumulates.
        for (y, expected_x, count) in [(raw[1], 0., 8), (raw[1] - 0.5, 0., 8),
            (raw[1] - 1.5, 1. / DEFAULT_STICK_FULL_SCALE_DEG_S, 100)] {
            for _ in 0..count {
                let sample = publish([raw[0], y, raw[2]]);
                assert!(mouse.admit_scoped_live(true, true, true, gate));
                assert!(stick.admit_scoped_live(true, true, true, gate));
                let delta = mouse.relative_batch(std::iter::once(sample), gate);
                if expected_x == 0. { assert!(delta.is_empty()); }
                total.accumulate(delta);
                let Some(GyroOutput::RightStick { x, y }) = stick.gamepad(Some(sample.degrees_per_second), gate)
                    else { panic!("missing native stick projection") };
                assert!((x - expected_x).abs() < 1e-6 && y == 0.);
            }
        }
        assert_eq!((total.dx, total.dy), (1, 0));
        let expired = epoch + Duration::from_nanos(ns) + GYRO_REPORT_MAX_AGE;
        assert!(rates.expire(expired));
        assert!(rates.current_report(expired).is_none());
        assert_eq!(owner.observe(Some(id), None), empty);
        assert!(gyro_calibration_snapshot(id).is_none());
        for aim in [&mut mouse, &mut stick] {
            assert!(!aim.admit_scoped_live(false, false, false, gate));
        }
        // Same visible endpoint, different sensor generation. An in-flight
        // candidate or receipt from the old sensor can't apply to either mode.
        let new_bias = owner.observe(Some(id), Some(GyroSource::Sdl3));
        assert_ne!(gyro_calibration_snapshot(id).unwrap().0, scope);
        assert!(!apply_gyro_calibration(&scope, bias));
        assert_eq!(new_bias, empty);
        assert!(mouse.configure(42, Some(cfg), new_bias));
        assert!(stick.configure(42, Some(scfg), new_bias));
        assert!(!mouse.admit_scoped_live(true, false, true, gate));
        assert!(!stick.admit_scoped_live(true, false, true, gate));
        let after = ns + GYRO_REPORT_MAX_AGE.as_nanos() as u64 + 10_000_000;
        let replacement = motion(after, MotionClock::SdlDevice, [0.; 3]);
        assert!(mouse.admit_scoped_live(true, true, true, gate));
        assert!(stick.admit_scoped_live(true, true, true, gate));
        assert!(mouse.relative_batch(std::iter::once(replacement), gate).is_empty());
        assert_eq!(stick.gamepad(Some(replacement.degrees_per_second), gate),
            Some(GyroOutput::RightStick { x: 0., y: 0. }));
        let mut fresh_counts = crate::vpad::RelativeMotion::default();
        for i in 1..=10 {
            let input = motion(after + i * 10_000_000, MotionClock::SdlDevice, [0., -10.5, 0.]);
            fresh_counts.accumulate(mouse.relative_batch(std::iter::once(input), gate));
            assert_eq!(stick.gamepad(Some(input.degrees_per_second), gate),
                Some(GyroOutput::RightStick { x: 10. / DEFAULT_STICK_FULL_SCALE_DEG_S, y: 0. }));
        }
        assert_eq!((fresh_counts.dx, fresh_counts.dy), (1, 0));
    }

    #[test]
    fn calibration_mixed_stationary_and_subthreshold_motion_restarts_without_bias() {
        let prior = GyroBias { offset_deg_s: [0.25, -0.5, 0.75], calibrated: true };
        let mut cal = GyroCalibrator::with_prior_bias(true, prior);
        cal.start().unwrap();
        // All 120 samples also satisfy the old running-mean spike test, which
        // would have committed a 6 deg/s bias despite the 1.5 deg/s deadzone.
        for i in 0..DEFAULT_CALIBRATION_SAMPLES {
            let rate = if i < 60 { [0.0; 3] } else { [12.0, 0.0, 0.0] };
            let got = cal.push_sample(rate).unwrap();
            if i + 1 < DEFAULT_CALIBRATION_SAMPLES {
                assert_eq!(got, CalibrationSampleOutcome::Accepted {
                    collected: i + 1, target: DEFAULT_CALIBRATION_SAMPLES,
                });
            } else {
                assert_eq!(got, CalibrationSampleOutcome::RejectedSpike { rejected_spikes: 1 });
            }
            assert_eq!(cal.bias(), prior);
        }
        assert_eq!(cal.state(), CalibrationState::Sampling {
            collected: 0, target: DEFAULT_CALIBRATION_SAMPLES, rejected_spikes: 1,
        });
        assert_eq!(cal.progress(), 0.0);

        // Fresh stable samples must start from zero, not the old mixed sum/extrema.
        let rate = [0.5, -1.0, 0.25];
        for _ in 1..DEFAULT_CALIBRATION_SAMPLES {
            assert!(matches!(cal.push_sample(rate).unwrap(), CalibrationSampleOutcome::Accepted { .. }));
            assert_eq!(cal.bias(), prior);
        }
        assert_eq!(cal.push_sample(rate).unwrap(), CalibrationSampleOutcome::Completed(
            GyroBias { offset_deg_s: rate, calibrated: true },
        ));
        assert_eq!(cal.progress(), 1.0);
        let proc = GyroProcessor::with_bias(GyroConfig {
            behavior: GyroBehavior::AsRightStick, ..GyroConfig::default()
        }, cal.bias(), true);
        assert_eq!(proc.step(rate, GyroTriggerState::default(), 0.016),
            GyroOutput::RightStick { x: 0.0, y: 0.0 });
    }

    #[test]
    fn calibration_gradual_or_multi_axis_motion_cannot_finish_and_cancel_preserves_prior() {
        let prior = GyroBias { offset_deg_s: [0.5, 0.25, -0.75], calibrated: true };
        let mut cal = GyroCalibrator::with_prior_bias(true, prior);
        cal.start().unwrap();
        for pass in 0..3 {
            for i in 0..DEFAULT_CALIBRATION_SAMPLES {
                let rate = match pass {
                    0 => [12.0 * i as f32 / 119.0, 0.0, 0.0], // gradual sweep
                    1 => if i % 2 == 0 { [0.0; 3] } else { [12.0, 0.0, 0.0] },
                    _ => if i % 2 == 0 { [0.0; 3] } else { [1.0; 3] },
                };
                let got = cal.push_sample(rate).unwrap();
                assert!(!matches!(got, CalibrationSampleOutcome::Completed(_)));
                assert_eq!(cal.bias(), prior);
            }
            assert_eq!(cal.state(), CalibrationState::Sampling {
                collected: 0, target: DEFAULT_CALIBRATION_SAMPLES, rejected_spikes: pass + 1,
            });
            assert_eq!(cal.progress(), 0.0);
        }
        assert!(matches!(cal.push_sample([0.25; 3]).unwrap(), CalibrationSampleOutcome::Accepted { collected: 1, .. }));
        assert_eq!(cal.cancel(), prior);
        assert_eq!(cal.bias(), prior);
        assert_eq!(cal.state(), CalibrationState::Cancelled);
        assert_eq!(cal.progress(), 0.0);
    }

    #[test]
    fn calibration_stationary_noisy_window_ignores_single_rejected_spike() {
        let mut cal = GyroCalibrator::new(true);
        cal.start().unwrap();
        let expected = [0.5, -1.0, 0.25];
        for i in 0..DEFAULT_CALIBRATION_SAMPLES {
            if i == 60 {
                assert_eq!(cal.push_sample([42.0, 0.0, 0.0]).unwrap(),
                    CalibrationSampleOutcome::RejectedSpike { rejected_spikes: 1 });
                assert_eq!(cal.state(), CalibrationState::Sampling {
                    collected: i, target: DEFAULT_CALIBRATION_SAMPLES, rejected_spikes: 1,
                });
            }
            let d = if i % 2 == 0 { 0.125 } else { -0.125 };
            let got = cal.push_sample([expected[0] + d, expected[1] - d, expected[2] + d]).unwrap();
            if i + 1 == DEFAULT_CALIBRATION_SAMPLES {
                assert_eq!(got, CalibrationSampleOutcome::Completed(
                    GyroBias { offset_deg_s: expected, calibrated: true },
                ));
            } else {
                assert!(matches!(got, CalibrationSampleOutcome::Accepted { .. }));
                assert_eq!(cal.bias(), GyroBias::default());
            }
        }
    }

    #[test]
    fn calibration_single_subthreshold_outlier_invalidates_full_window() {
        let prior = GyroBias { offset_deg_s: [0.5, 0.25, -0.75], calibrated: true };
        let mut cal = GyroCalibrator::with_prior_bias(true, prior);
        cal.start().unwrap();
        for i in 0..DEFAULT_CALIBRATION_SAMPLES {
            let rate = if i == 60 { [12.0, 0.0, 0.0] } else { [0.0; 3] };
            assert!(!matches!(cal.push_sample(rate).unwrap(), CalibrationSampleOutcome::Completed(_)));
        }
        assert_eq!(cal.state(), CalibrationState::Sampling {
            collected: 0, target: DEFAULT_CALIBRATION_SAMPLES, rejected_spikes: 1,
        });
        assert_eq!(cal.bias(), prior);
        assert_eq!(cal.progress(), 0.0);
    }

    #[test]
    fn calibration_cancel_preserves_prior_bias() {
        let prior = GyroBias {
            offset_deg_s: [0.75, -1.25, 0.25],
            calibrated: true,
        };
        let mut cal = GyroCalibrator::with_prior_bias(true, prior);
        cal.start().unwrap();
        cal.push_sample([5.0, 5.0, 5.0]).unwrap();
        cal.push_sample([5.0, 5.0, 5.0]).unwrap();

        let preserved = cal.cancel();
        assert_eq!(cal.state(), CalibrationState::Cancelled);
        assert_eq!(preserved, prior);
        assert_eq!(cal.bias(), prior);
        assert_eq!(cal.progress(), 0.0);
    }

    #[test]
    fn trigger_gating_all_activation_modes() {
        let base = GyroConfig {
            behavior: GyroBehavior::AsRightStick,
            deadzone_deg_s: 0.0,
            trigger_threshold: 0.3,
            ..GyroConfig::default()
        };
        let sample = [0.0, -45.0, 0.0]; // +45 deg/s yaw right in landscape -> x = 0.5

        // AlwaysOn
        let p = GyroProcessor::new(
            GyroConfig { activation: GyroActivation::AlwaysOn, ..base },
            true,
        );
        assert_eq!(
            p.step(sample, GyroTriggerState::default(), 0.016),
            GyroOutput::RightStick { x: 0.5, y: 0.0 }
        );

        // LeftTriggerPull
        let p = GyroProcessor::new(
            GyroConfig { activation: GyroActivation::LeftTriggerPull, ..base },
            true,
        );
        assert_eq!(
            p.step(sample, GyroTriggerState { left_trigger: 0.29, ..Default::default() }, 0.016),
            GyroOutput::Inactive
        );
        assert_eq!(
            p.step(sample, GyroTriggerState { left_trigger: 0.30, ..Default::default() }, 0.016),
            GyroOutput::RightStick { x: 0.5, y: 0.0 }
        );

        // RightTriggerPull
        let p = GyroProcessor::new(
            GyroConfig { activation: GyroActivation::RightTriggerPull, ..base },
            true,
        );
        assert_eq!(
            p.step(sample, GyroTriggerState { right_trigger: 0.1, ..Default::default() }, 0.016),
            GyroOutput::Inactive
        );
        assert_eq!(
            p.step(sample, GyroTriggerState { right_trigger: 0.8, ..Default::default() }, 0.016),
            GyroOutput::RightStick { x: 0.5, y: 0.0 }
        );

        // StickTouch
        let p = GyroProcessor::new(
            GyroConfig { activation: GyroActivation::StickTouch, ..base },
            true,
        );
        assert_eq!(p.step(sample, GyroTriggerState::default(), 0.016), GyroOutput::Inactive);
        assert_eq!(
            p.step(sample, GyroTriggerState { stick_touch: true, ..Default::default() }, 0.016),
            GyroOutput::RightStick { x: 0.5, y: 0.0 }
        );

        // BackPaddle
        let p = GyroProcessor::new(
            GyroConfig { activation: GyroActivation::BackPaddle, ..base },
            true,
        );
        assert_eq!(p.step(sample, GyroTriggerState::default(), 0.016), GyroOutput::Inactive);
        assert_eq!(
            p.step(sample, GyroTriggerState { back_paddle: true, ..Default::default() }, 0.016),
            GyroOutput::RightStick { x: 0.5, y: 0.0 }
        );

        // ButtonHold
        let p = GyroProcessor::new(
            GyroConfig { activation: GyroActivation::ButtonHold, activation_button_mask: 0x1000, ..base },
            true,
        );
        assert_eq!(p.step(sample, GyroTriggerState::default(), 0.016), GyroOutput::Inactive);
        assert_eq!(
            p.step(sample, GyroTriggerState { button_hold: true, ..Default::default() }, 0.016),
            GyroOutput::RightStick { x: 0.5, y: 0.0 }
        );
    }

    #[test]
    fn behavior_transforms_orientations_and_inversion() {
        let base = GyroConfig {
            deadzone_deg_s: 0.0,
            stick_full_scale_deg_s: 90.0,
            mouse_counts_per_deg: 2.0,
            dpad_threshold_deg_s: 20.0,
            ..GyroConfig::default()
        };

        // Off
        let p_off = GyroProcessor::new(GyroConfig { behavior: GyroBehavior::Off, ..base }, true);
        assert_eq!(
            p_off.step([45.0, -45.0, 0.0], GyroTriggerState::default(), 0.01),
            GyroOutput::Inactive
        );

        // AsLeftStick in HandheldLandscape: [pitch=45, yaw=-90, roll=0] -> aim (90, 45) -> radial clamp
        let p_left = GyroProcessor::new(
            GyroConfig { behavior: GyroBehavior::AsLeftStick, ..base },
            true,
        );
        match p_left.step([45.0, -90.0, 0.0], GyroTriggerState::default(), 0.01) {
            GyroOutput::LeftStick { x, y } => {
                assert!(x > 0.0 && x <= 1.0);
                assert!(y > 0.0 && y <= 1.0);
                assert!(approx_eq(x.hypot(y), 1.0, 1e-5));
            }
            other => panic!("expected LeftStick, got {other:?}"),
        }

        // AsMouse: [pitch=30, yaw=-60, roll=0] at dt=0.1, counts_per_deg=2.0 -> dx = 12.0, dy = -6.0
        let p_mouse = GyroProcessor::new(
            GyroConfig { behavior: GyroBehavior::AsMouse, ..base },
            true,
        );
        match p_mouse.step([30.0, -60.0, 0.0], GyroTriggerState::default(), 0.1) {
            GyroOutput::MouseDelta { dx, dy } => {
                assert!(approx_eq(dx, 12.0, 1e-4));
                assert!(approx_eq(dy, -6.0, 1e-4));
            }
            other => panic!("expected MouseDelta, got {other:?}"),
        }

        // AsDpad
        let p_dpad = GyroProcessor::new(
            GyroConfig { behavior: GyroBehavior::AsDpad, ..base },
            true,
        );
        let dpad_out = p_dpad.step([25.0, -30.0, 0.0], GyroTriggerState::default(), 0.01);
        assert_eq!(
            dpad_out,
            GyroOutput::Dpad(GyroDpad {
                up: true,
                down: false,
                left: false,
                right: true,
            })
        );
        if let GyroOutput::Dpad(d) = dpad_out {
            assert_eq!(d.to_xinput_bits(), 0x0001 | 0x0008);
        }

        // Orientation frames: HandheldPortrait & ControllerFlat
        let p_portrait = GyroProcessor::new(
            GyroConfig {
                behavior: GyroBehavior::AsRightStick,
                orientation: GyroOrientation::HandheldPortrait,
                ..base
            },
            true,
        );
        assert_eq!(
            p_portrait.step([45.0, 0.0, 0.0], GyroTriggerState::default(), 0.01),
            GyroOutput::RightStick { x: 0.5, y: 0.0 }
        );

        let p_flat = GyroProcessor::new(
            GyroConfig {
                behavior: GyroBehavior::AsRightStick,
                orientation: GyroOrientation::ControllerFlat,
                ..base
            },
            true,
        );
        assert_eq!(
            p_flat.step([0.0, 0.0, -45.0], GyroTriggerState::default(), 0.01),
            GyroOutput::RightStick { x: 0.5, y: 0.0 }
        );

        // Axis inversion
        let p_inv = GyroProcessor::new(
            GyroConfig {
                behavior: GyroBehavior::AsRightStick,
                inversion: AxisInversion { invert_x: true, invert_y: true },
                ..base
            },
            true,
        );
        assert_eq!(
            p_inv.step([45.0, -45.0, 0.0], GyroTriggerState::default(), 0.01),
            GyroOutput::RightStick { x: -0.5, y: -0.5 }
        );
    }

    #[test]
    fn sensitivity_clamping_and_deadzone() {
        let clamped_low = GyroConfig { sensitivity: 0.001, deadzone_deg_s: -5.0, ..Default::default() }.clamped();
        assert_eq!(clamped_low.sensitivity, MIN_SENSITIVITY);
        assert_eq!(clamped_low.deadzone_deg_s, MIN_DEADZONE_DEG_S);

        let clamped_high = GyroConfig { sensitivity: 99.0, deadzone_deg_s: 200.0, ..Default::default() }.clamped();
        assert_eq!(clamped_high.sensitivity, MAX_SENSITIVITY);
        assert_eq!(clamped_high.deadzone_deg_s, MAX_DEADZONE_DEG_S);

        let proc = GyroProcessor::new(
            GyroConfig {
                behavior: GyroBehavior::AsRightStick,
                sensitivity: 2.0,
                deadzone_deg_s: 5.0,
                stick_full_scale_deg_s: 100.0,
                ..Default::default()
            },
            true,
        );
        // Inside deadzone -> exact zero.
        assert_eq!(
            proc.step([3.0, -4.0, 0.0], GyroTriggerState::default(), 0.016),
            GyroOutput::RightStick { x: 0.0, y: 0.0 }
        );
        // Above deadzone: |aim_x| = 15, after deadzone = 10, * sens 2.0 = 20, / 100 = 0.2.
        match proc.step([0.0, -15.0, 0.0], GyroTriggerState::default(), 0.016) {
            GyroOutput::RightStick { x, y } => {
                assert!(approx_eq(x, 0.2, 1e-5));
                assert!(approx_eq(y, 0.0, 1e-5));
            }
            other => panic!("expected RightStick, got {other:?}"),
        }
    }

    #[test]
    fn nan_and_infinity_are_clamped_safely() {
        let cfg = GyroConfig {
            behavior: GyroBehavior::AsRightStick,
            sensitivity: f32::NAN,
            deadzone_deg_s: f32::INFINITY,
            stick_full_scale_deg_s: f32::NEG_INFINITY,
            ..Default::default()
        };
        let proc = GyroProcessor::new(cfg, true);
        assert_eq!(proc.config().sensitivity, DEFAULT_SENSITIVITY);
        assert_eq!(proc.config().deadzone_deg_s, DEFAULT_DEADZONE_DEG_S);

        match proc.step([f32::NAN, f32::INFINITY, f32::NEG_INFINITY], GyroTriggerState::default(), f32::NAN) {
            GyroOutput::RightStick { x, y } => {
                assert!(x.is_finite() && (-1.0..=1.0).contains(&x));
                assert!(y.is_finite() && (-1.0..=1.0).contains(&y));
                assert_eq!((x, y), (0.0, 0.0));
            }
            other => panic!("expected RightStick, got {other:?}"),
        }

        // Mouse mode with non-finite or negative dt_secs emits (0.0, 0.0).
        let proc_mouse = GyroProcessor::new(
            GyroConfig {
                behavior: GyroBehavior::AsMouse,
                deadzone_deg_s: 0.0,
                ..Default::default()
            },
            true,
        );
        assert_eq!(
            proc_mouse.step([10.0, -20.0, 0.0], GyroTriggerState::default(), f32::NAN),
            GyroOutput::MouseDelta { dx: 0.0, dy: 0.0 }
        );
        assert_eq!(
            proc_mouse.step([10.0, -20.0, 0.0], GyroTriggerState::default(), -0.5),
            GyroOutput::MouseDelta { dx: 0.0, dy: 0.0 }
        );
        assert_eq!(
            proc_mouse.step([10.0, -20.0, 0.0], GyroTriggerState::default(), f32::INFINITY),
            GyroOutput::MouseDelta { dx: 0.0, dy: 0.0 }
        );

        // NaN trigger does not falsely activate trigger-gated gyro.
        let proc_trig = GyroProcessor::new(
            GyroConfig {
                behavior: GyroBehavior::AsRightStick,
                activation: GyroActivation::LeftTriggerPull,
                ..Default::default()
            },
            true,
        );
        assert_eq!(
            proc_trig.step(
                [0.0, -45.0, 0.0],
                GyroTriggerState { left_trigger: f32::NAN, ..Default::default() },
                0.016,
            ),
            GyroOutput::Inactive
        );
    }

    #[test]
    fn no_imu_sensor_degrades_gracefully() {
        // Processor without IMU (e.g. virtual Xbox 360).
        let proc = GyroProcessor::new(
            GyroConfig {
                behavior: GyroBehavior::AsRightStick,
                ..Default::default()
            },
            false,
        );
        assert_eq!(proc.sensor_status(), Err(GyroError::NoImuSensor));
        assert_eq!(
            proc.step([10.0, -20.0, 5.0], GyroTriggerState::default(), 0.016),
            GyroOutput::NoImuSensor
        );

        // Calibrator without IMU preserves prior bias and reports NoImuSensor.
        let prior = GyroBias { offset_deg_s: [0.2, -0.3, 0.1], calibrated: true };
        let mut cal = GyroCalibrator::with_prior_bias(false, prior);
        assert_eq!(cal.state(), CalibrationState::Unavailable);
        assert_eq!(cal.start(), Err(GyroError::NoImuSensor));
        assert_eq!(cal.push_sample([0.0, 0.0, 0.0]), Err(GyroError::NoImuSensor));
        assert_eq!(cal.bias(), prior);
        cal.set_has_imu(true);
        assert_eq!(cal.bias(), GyroBias::default(), "offline estimate cannot adopt a new IMU");
    }

    #[test]
    fn w23_button_hold_is_one_unremapped_physical_bit_and_legacy_defaults_unbound() {
        let old: GyroConfig = serde_json::from_str(r#"{"activation":"ButtonHold"}"#).unwrap();
        assert_eq!(old.activation_button_mask, 0);
        for &(label, mask) in activation_buttons() {
            assert!(!label.is_empty());
            assert_eq!(mask.count_ones(), 1);
            let cfg = GyroConfig { activation: GyroActivation::ButtonHold,
                activation_button_mask: mask, ..Default::default() };
            assert_eq!(cfg.clamped().activation_button_mask, mask);
            assert_eq!(serde_json::from_str::<GyroConfig>(&serde_json::to_string(&cfg).unwrap()).unwrap(), cfg);
            let physical = super::super::LiveInput { raw_buttons: mask, buttons: 0, ..Default::default() };
            let remapped = super::super::LiveInput { raw_buttons: 0, buttons: mask, ..Default::default() };
            assert!(GyroTriggerState::from_live_input(&physical, false, mask).button_hold);
            assert!(!GyroTriggerState::from_live_input(&remapped, false, mask).button_hold);
        }
        let live = super::super::LiveInput { raw_buttons: u16::MAX, ..Default::default() };
        for mask in [0, 0x0400, 0x0800, 0x3000, 0x0003, u16::MAX] {
            assert_eq!(GyroConfig { activation_button_mask: mask, ..Default::default() }.clamped().activation_button_mask, 0);
            assert!(!GyroTriggerState::from_live_input(&live, false, mask).button_hold);
        }
    }

    #[test]
    fn w53_m28u_reverse_hold_requires_exact_observed_raw_button_and_waits_fresh() {
        let mask = 0x0200;
        let other = 0x0100;
        let released = GyroTriggerState::from_live_input(
            &super::super::LiveInput { raw_buttons: 0, buttons: mask, ..Default::default() }, false, mask);
        let held = GyroTriggerState::from_live_input(
            &super::super::LiveInput { raw_buttons: mask, buttons: 0, ..Default::default() }, false, mask);
        let wrong = GyroTriggerState::from_live_input(
            &super::super::LiveInput::default(), false, other);
        let unavailable = GyroTriggerState::default();
        assert_eq!(released.observed_button_mask, mask);
        assert!(held.button_hold && !released.button_hold);
        for behavior in [GyroBehavior::AsMouse, GyroBehavior::AsRightStick] {
            let cfg = GyroConfig { behavior, activation: GyroActivation::ButtonNotHeld,
                activation_button_mask: mask, deadzone_deg_s: 0., ..Default::default() };
            assert!(cfg.activation_active(released));
            for invalid in [held, wrong, unavailable] {
                assert!(!cfg.activation_active(invalid));
            }
            for mask in [0, 0x0300, 0x0800] {
                assert!(!GyroConfig { activation_button_mask: mask, ..cfg }.activation_active(released));
            }
            let mut aim = AimStream::default();
            assert!(aim.configure(42, Some(cfg), GyroBias::default()));
            assert!(!aim.admit_scoped_live(true,false,true,released));
            assert!(!aim.admit_scoped_live(true,true,false,released));
            assert!(aim.admit_scoped_live(true,true,true,released));
            assert!(!aim.admit_scoped_live(true,true,true,held));
            if behavior == GyroBehavior::AsRightStick {
                assert_eq!(aim.gamepad(Some([0.,90.,0.]),held),Some(GyroOutput::Inactive));
            }
            assert!(!aim.admit_scoped_live(true,true,true,released));
            assert!(aim.admit_scoped_live(true,true,true,released));
            assert!(!aim.admit_scoped_live(false,true,true,released));
            assert!(!aim.admit_scoped_live(true,true,true,unavailable));
            assert_eq!(serde_json::from_str::<GyroConfig>(&serde_json::to_string(&cfg).unwrap()).unwrap(),cfg);
            let forward = GyroConfig{activation:GyroActivation::ButtonHold,..cfg};
            assert!(!forward.activation_active(released));
            assert!(forward.activation_active(held));
        }
        let old:GyroConfig=serde_json::from_str(r#"{"activation":"ButtonHold"}"#).unwrap();
        assert_eq!(old.activation, GyroActivation::ButtonHold);
        assert_eq!(old.activation_button_mask,0);
    }

    #[test]
    fn w46_scope_anchor_never_promotes_held_report_for_stick_or_mouse() {
        let held = GyroTriggerState { button_hold: true, ..Default::default() };
        let released = GyroTriggerState::default();
        let rate = [1.0, -32.0, 0.0];
        let at = |ms: u64| motion(ms * 1_000_000, MotionClock::SdlDevice, rate);
        for activation in [GyroActivation::AlwaysOn, GyroActivation::ButtonHold] {
            for behavior in [GyroBehavior::AsRightStick, GyroBehavior::AsLeftStick, GyroBehavior::AsMouse] {
                let cfg = GyroConfig {
                    behavior, activation, activation_button_mask: 0x1000,
                    stick_full_scale_deg_s: 90.0, deadzone_deg_s: 0.0,
                    mouse_counts_per_deg: 1.0, sensitivity: 1.0, ..Default::default()
                };
                let mut aim = AimStream::default();
                aim.configure(42, Some(cfg), GyroBias::default());
                // Acquisition batch is fresh by receipt, but belongs to the
                // pre-publication authority. No cached next-poll projection.
                assert!(!aim.admit_scoped_live(true, false, true, held));
                assert!(!aim.admit_scoped_live(true, true, false, held));
                assert!(aim.admit_scoped_live(true, true, true, held));
                if behavior == GyroBehavior::AsMouse {
                    assert!(aim.relative(at(10), held).is_empty());
                    assert!(aim.relative(at(60), held).dx > 0);
                } else {
                    assert!(matches!(aim.gamepad(Some(rate), held),
                        Some(GyroOutput::RightStick { x, .. } | GyroOutput::LeftStick { x, .. }) if x > 0.0));
                    assert!(aim.admit_scoped_live(true, true, false, held)); // current held report
                }

                if activation == GyroActivation::ButtonHold {
                    assert!(!aim.admit_scoped_live(true, true, false, released));
                    assert!(!aim.admit_scoped_live(true, true, true, held));
                    assert!(!aim.admit_scoped_live(true, true, false, held));
                    assert!(aim.admit_scoped_live(true, true, true, held));
                }
                // Calibration/inspection takes the output lease, including when
                // no sample arrives. The old bias/remainder cannot be replayed.
                assert!(!aim.admit_scoped_live(false, false, false, held));
                assert_eq!(aim.remainder, [0.0; 2]);
                assert!(!aim.admit_scoped_live(true, false, true, held));
                assert!(!aim.admit_scoped_live(true, true, false, held));
                assert!(aim.admit_scoped_live(true, true, true, held));
                if behavior == GyroBehavior::AsMouse {
                    assert!(aim.relative(at(310), held).is_empty()); // fresh anchor after lost report
                    assert!(aim.relative(at(360), held).dx > 0);
                }
                let new_bias = GyroBias { offset_deg_s: rate, calibrated: true };
                assert!(aim.configure(42, Some(cfg), new_bias));
                assert!(!aim.admit_scoped_live(true, false, true, held));
                assert!(!aim.admit_scoped_live(true, true, false, held));
                assert!(aim.admit_scoped_live(true, true, true, held));
                if behavior == GyroBehavior::AsMouse {
                    assert!(aim.relative(at(410), held).is_empty());
                    assert!(aim.relative(at(460), held).is_empty());
                } else {
                    assert!(matches!(aim.gamepad(Some(rate), held),
                        Some(GyroOutput::RightStick { x, y }
                            | GyroOutput::LeftStick { x, y }) if x == 0.0 && y == 0.0));
                }
            }
        }
    }

    #[test]
    fn m57c_same_stream_rebind_mouse_stick_and_gap_do_not_replay_motion() {
        use super::super::LiveInput;

        const A: u16 = 0x1000;
        const B: u16 = 0x2000;
        let mouse = GyroConfig {
            activation: GyroActivation::ButtonHold,
            activation_button_mask: A,
            deadzone_deg_s: 5.0,
            ..mouse_cfg()
        };
        let stick = GyroConfig {
            behavior: GyroBehavior::AsRightStick,
            activation: GyroActivation::ButtonNotHeld,
            activation_button_mask: B,
            ..mouse
        };
        // The game-facing mapping swaps A/B, but physical A alone is held.
        let a_live = LiveInput { raw_buttons: A, buttons: B, ..Default::default() };
        let b_live = LiveInput { raw_buttons: B, buttons: A, ..Default::default() };
        let read = |live: &LiveInput, cfg: GyroConfig| {
            GyroTriggerState::from_live_input(live, false, cfg.activation_button_mask)
        };
        let a_held = read(&a_live, mouse);
        let a_released = read(&LiveInput::default(), mouse);
        let b_released = read(&a_live, stick);
        let b_pressed = read(&b_live, stick);

        let mut stream = AimStream::default();
        let motion_at = |ms: u64, speed: f32| motion(ms * 1_000_000, MotionClock::SdlDevice, [0., -speed, 0.]);
        let one = |stream: &mut AimStream, ms, speed, gate| {
            stream.relative_batch(std::iter::once(motion_at(ms, speed)), gate)
        };

        assert!(stream.configure(42, Some(mouse), GyroBias::default()));
        assert!(!stream.admit_scoped_live(true, false, true, a_held));
        assert!(stream.admit_scoped_live(true, true, true, a_held));
        assert!(one(&mut stream, 10, 13.0, a_held).is_empty());
        assert!(one(&mut stream, 60, 13.0, a_held).is_empty());
        assert!(stream.remainder[0] > 0.0, "mouse phase must first accumulate a real subcount");

        assert!(stream.configure(42, Some(stick), GyroBias::default()));
        assert_eq!(stream.remainder, [0.0; 2], "mode change retires pointer fraction");
        assert!(!stream.admit_scoped_live(true, true, true, a_held), "old held bit is not B release");
        assert!(!stream.admit_scoped_live(true, false, true, b_released), "scope entry cannot publish the queued report");
        assert!(!stream.admit_scoped_live(true, true, false, b_released));
        assert!(stream.admit_scoped_live(true, true, true, b_released));
        assert_eq!(stream.gamepad(Some([0., -5., 0.]), b_released),
            Some(GyroOutput::RightStick { x: 0.0, y: 0.0 }));
        assert!(matches!(stream.gamepad(Some([0., -13., 0.]), b_released),
            Some(GyroOutput::RightStick { x, y: 0.0 }) if x > 0.0));
        assert!(!stream.admit_scoped_live(true, true, true, a_released), "old released bit cannot keep B active");
        assert!(!stream.admit_scoped_live(true, true, true, b_released));
        assert!(stream.admit_scoped_live(true, true, true, b_released));
        assert!(!stream.admit_scoped_live(true, true, true, b_pressed));
        assert_eq!(stream.gamepad(Some([0., -13., 0.]), b_pressed), Some(GyroOutput::Inactive));
        assert!(!stream.admit_scoped_live(true, true, true, b_released), "release is an edge, not a replay permit");

        let new_mouse = GyroConfig {
            activation_button_mask: B, ..mouse
        };
        assert!(stream.configure(42, Some(new_mouse), GyroBias::default()));
        let a_after_rebind = read(&a_live, new_mouse);
        let b_held = read(&b_live, new_mouse);
        assert!(!stream.admit_scoped_live(true, false, true, a_after_rebind), "mapped B is not physical B");
        assert!(!stream.admit_scoped_live(true, false, true, b_held));
        assert!(stream.admit_scoped_live(true, true, true, b_held));
        assert!(stream.gamepad(Some([0., -13., 0.]), b_held).is_none());
        assert!(one(&mut stream, 120, 13.0, b_held).is_empty());
        assert!(one(&mut stream, 170, 13.0, b_held).is_empty(), "new mode cannot replay old 0.4 count");
        assert_eq!(one(&mut stream, 220, 13.0, b_held).dx, 1, "sustained new motion must still map");

        // A poll may deliver queued samples on both sides of a report gap.
        // The pre-gap samples reach a count at 320ms. Neither that count
        // nor its remainder may escape.
        let delivery = [(270, 13.0), (320, 13.0), (470, 100.0)]
            .into_iter().map(|(ms, speed)| motion_at(ms, speed));
        assert!(stream.relative_batch(delivery, b_held).is_empty(), "queued count before report gap leaked");
        assert_eq!(stream.remainder, [0.0; 2], "report gap retires pointer fraction");
        assert!(one(&mut stream, 520, 5.0, b_held).is_empty());
        assert!(one(&mut stream, 570, 13.0, b_held).is_empty());
        assert_eq!(one(&mut stream, 620, 13.0, b_held).dx, 1);
    }
    #[test]
    fn w46_signed_deadzone_reversal_has_no_mouse_drift_or_absolute_residue() {
        let neutral = [1.0, -2.0, 0.5];
        let cfg = GyroConfig { behavior: GyroBehavior::AsMouse,
            deadzone_deg_s: 5.0, mouse_counts_per_deg: 1.0, sensitivity: 1.0, ..Default::default() };
        let bias = GyroBias { offset_deg_s: neutral, calibrated: true };
        let input = GyroTriggerState::default();
        let mut aim = AimStream::default();
        aim.configure(42, Some(cfg), bias);
        let stick = GyroProcessor::with_bias(GyroConfig { behavior: GyroBehavior::AsRightStick,
            stick_full_scale_deg_s: 90.0, ..cfg }, bias, true);
        let raw = |speed: f32| [neutral[0], neutral[1] - speed, neutral[2]];
        let mut ms = 10_u64;
        let sample = |ms: u64, speed| motion(ms * 1_000_000, MotionClock::SdlDevice, raw(speed));
        assert!(aim.relative(sample(ms, 0.0), input).is_empty());
        let mut total = crate::vpad::RelativeMotion::default();
        for _ in 0..32 {
            for speed in [15.0_f32, 4.0, 0.0, -4.0, -15.0, 0.0] {
                ms += 50;
                let rel = aim.relative(sample(ms, speed), input);
                total.accumulate(rel);
                match stick.step(raw(speed), input, 0.0) {
                    GyroOutput::RightStick { x, y } => {
                        assert_eq!(y, 0.0);
                        if speed.abs() <= 5.0 {
                            assert_eq!(x, 0.0);
                            assert!(rel.is_empty());
                        } else {
                            assert!(x * speed > 0.0);
                            assert!(rel.dx as f32 * speed >= 0.0 && rel.dx.abs() <= 1);
                        }
                    }
                    other => panic!("expected calibrated stick, got {other:?}"),
                }
            }
        }
        assert!(total.is_empty(), "symmetric signed motion cannot accumulate pointer drift");
        // Exactly the report freshness limit is a discontinuity, not a
        // clamped synthetic delta or a replay of an earlier fractional count.
        ms += 150;
        assert!(aim.relative(sample(ms, 100.0), input).is_empty());
        assert_eq!(aim.remainder, [0.0; 2]);
        ms += 50;
        assert!(aim.relative(sample(ms, 0.0), input).is_empty());
    }

    #[test]
    fn w39_live_activation_repress_and_profile_calibration_wait_for_fresh_motion() {
        let cfg = GyroConfig { behavior: GyroBehavior::AsMouse, activation: GyroActivation::ButtonHold,
            activation_button_mask: 0x1000, mouse_counts_per_deg: 1., deadzone_deg_s: 0., ..Default::default() };
        let held=GyroTriggerState {button_hold:true,..Default::default()};
        let release=GyroTriggerState::default();
        let mut aim=AimStream::default();
        let at=|ms,rate| motion(ms*1_000_000,MotionClock::SdlDevice,rate);
        let rate=[0.,-8.,0.];
        aim.configure(42,Some(cfg),GyroBias::default());
        assert!(!aim.admit_live(true,true,held)); // activation batch is not contemporaneous proof
        assert!(!aim.admit_live(true,false,held));
        assert!(aim.admit_live(true,true,held));
        assert!(aim.relative(at(100u64,rate),held).is_empty());
        assert!(aim.relative(at(150,rate),held).is_empty()); // 0.4 count
        assert!(!aim.admit_live(true,false,release));
        assert_eq!(aim.remainder,[0.;2]);
        assert!(!aim.admit_live(true,true,held));
        assert!(!aim.admit_live(true,false,held));
        assert!(aim.admit_live(true,true,held));
        assert!(aim.relative(at(150,rate),held).is_empty()); // cached duplicate
        assert!(aim.relative(at(200,rate),held).is_empty()); // fresh anchor
        assert!(aim.relative(at(250,rate),held).is_empty()); // no old fraction
        assert_eq!(aim.relative(at(300,rate),held).dx,1); // sustained rotation still maps
        let bias=GyroBias {offset_deg_s:rate,calibrated:true};
        assert!(aim.configure(42,Some(GyroConfig {sensitivity:2.,..cfg}),bias));
        assert!(!aim.admit_live(true,true,held)); // config/calibration boundary
        assert!(aim.admit_live(true,true,held));
        assert!(aim.relative(at(350,rate),held).is_empty());
        assert!(aim.relative(at(400,rate),held).is_empty()); // stationary corrected bias
        assert!(!aim.admit_live(false,true,held)); // disconnect or lost focus
        assert!(!aim.admit_live(true,true,held)); // reconnected owner must re-anchor
        assert!(aim.admit_live(true,true,held));
        assert!(aim.relative(motion(1,MotionClock::Evdev(9),rate),held).is_empty());
    }

    #[test]
    fn w39_reversed_clock_neutralizes_held_absolute_and_clears_relative_fraction() {
        use std::time::{Duration,Instant};
        let epoch=Instant::now();
        let at=|ms: u64| motion(ms*1_000_000,MotionClock::SdlDevice,[0.,-8.,0.]);
        let mut cache=FreshSdlRates::default();
        let mut aim=AimStream::default();
        let trigger=GyroTriggerState::default();
        aim.configure(42,Some(mouse_cfg()),GyroBias::default());
        assert!(cache.accept(at(10),epoch));
        assert!(aim.relative(at(10),trigger).is_empty());
        assert!(cache.accept(at(60),epoch+Duration::from_millis(50)));
        assert!(aim.relative(at(60),trigger).is_empty()); // +0.4
        assert!(!cache.accept(at(60),epoch+Duration::from_millis(51)));
        assert!(cache.current(epoch+Duration::from_millis(51)).is_some()); // exact duplicate is harmless
        assert!(!cache.accept(at(40),epoch+Duration::from_millis(52)));
        assert!(cache.take_discontinuity());
        assert!(cache.current(epoch+Duration::from_millis(52)).is_none());
        assert!(aim.relative(at(40),trigger).is_empty());
        assert_eq!(aim.remainder,[0.;2]);
        assert!(aim.relative(at(55),trigger).is_empty()); // cannot rewind
        assert!(!cache.accept(at(55),epoch+Duration::from_millis(53)));
        assert!(cache.current(epoch+Duration::from_millis(53)).is_none());
        assert!(cache.accept(at(100),epoch+Duration::from_millis(54)));
        assert!(aim.relative(at(100),trigger).is_empty()); // new anchor, no jump
        assert!(aim.relative(at(150),trigger).is_empty());
        assert_eq!(aim.relative(at(200),trigger).dx,1);
        assert!(cache.accept(at(300),epoch+Duration::from_millis(55)));
        assert!(cache.take_discontinuity()); // forward clock leap, even if recently received
        assert!(aim.relative(at(400),trigger).is_empty()); // integration never bridges gap
        assert!(aim.relative(at(450),trigger).is_empty());
        assert_eq!(aim.relative(at(500),trigger).dx,1);
    }

    #[test]
    fn w23_button_release_drops_relative_remainder_and_reanchors() {
        let mut aim = AimStream::default();
        let cfg = GyroConfig {
            behavior: GyroBehavior::AsMouse, activation: GyroActivation::ButtonHold,
            activation_button_mask: 0x1000, deadzone_deg_s: 0.0,
            mouse_counts_per_deg: 1.0, ..Default::default()
        };
        aim.configure(42, Some(cfg), GyroBias::default());
        let held = GyroTriggerState::from_live_input(&super::super::LiveInput {
            raw_buttons: 0x1000, ..Default::default()
        }, false, cfg.activation_button_mask);
        let release = GyroTriggerState::default();
        let sample = |ns| TimedRate { clock: MotionClock::Sdl, ns, degrees_per_second: [0.0, -8.0, 0.0] };
        assert!(aim.relative(sample(10_000_000), held).is_empty());
        assert!(aim.relative(sample(60_000_000), held).is_empty()); // 0.4 count held
        assert!(!aim.begin_relative(true, release));
        assert!(aim.relative(sample(110_000_000), held).is_empty()); // new anchor
        assert!(aim.relative(sample(160_000_000), held).is_empty()); // no old leftover
        assert!(!aim.begin_relative(false, held));
        assert!(aim.relative(sample(200_000_000), held).is_empty());
    }

    #[test]
    fn config_and_bias_serde_round_trip() {
        let cfg = GyroConfig {
            behavior: GyroBehavior::AsMouse,
            activation: GyroActivation::StickTouch,
            orientation: GyroOrientation::ControllerFlat,
            inversion: AxisInversion { invert_x: true, invert_y: false },
            sensitivity: 2.5,
            deadzone_deg_s: 3.0,
            ..Default::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        let decoded: GyroConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, cfg);

        let bias = GyroBias { offset_deg_s: [0.5, -0.25, 1.0], calibrated: true };
        let bjson = serde_json::to_string(&bias).unwrap();
        let bdecoded: GyroBias = serde_json::from_str(&bjson).unwrap();
        assert_eq!(bdecoded, bias);
    }

    #[test]
    fn non_finite_raw_sample_with_nonzero_bias_emits_zero_not_neg_bias() {
        let bias = GyroBias {
            offset_deg_s: [3.0, -4.0, 2.0],
            calibrated: true,
        };
        assert_eq!(
            bias.apply([f32::NAN, f32::INFINITY, f32::NEG_INFINITY]),
            [0.0, 0.0, 0.0]
        );
        // Mixed finite + non-finite axes only zero the corrupted axis.
        assert_eq!(bias.apply([13.0, f32::NAN, 2.0]), [10.0, 0.0, 0.0]);

        let proc = GyroProcessor::with_bias(
            GyroConfig {
                behavior: GyroBehavior::AsRightStick,
                deadzone_deg_s: 0.0,
                ..GyroConfig::default()
            },
            bias,
            true,
        );
        assert_eq!(
            proc.step([f32::NAN, f32::NAN, f32::NAN], GyroTriggerState::default(), 0.016),
            GyroOutput::RightStick { x: 0.0, y: 0.0 }
        );
    }

    #[test]
    fn calibration_rejects_deviation_spikes_and_handles_edge_params() {
        // target_samples == 0 clamps to 1; non-finite spike threshold falls back to default.
        let mut min_cal = GyroCalibrator::with_params(true, 0, f32::NAN);
        min_cal.start().unwrap();
        let res = min_cal.push_sample([0.5, -0.5, 0.25]).unwrap();
        assert!(matches!(res, CalibrationSampleOutcome::Completed(_)));

        // Deviation spike: magnitude is <= 15.0, but distance from running mean [8,0,0] is 16.0 > 15.0.
        let mut cal = GyroCalibrator::with_params(true, 2, 15.0);
        cal.start().unwrap();
        assert_eq!(
            cal.push_sample([8.0, 0.0, 0.0]).unwrap(),
            CalibrationSampleOutcome::Accepted { collected: 1, target: 2 }
        );
        assert_eq!(
            cal.push_sample([-8.0, 0.0, 0.0]).unwrap(),
            CalibrationSampleOutcome::RejectedSpike { rejected_spikes: 1 }
        );
        // A perfectly steady 8 deg/s is still a turn. It cannot train zero.
        assert_eq!(cal.push_sample([8.0, 0.0, 0.0]).unwrap(),
            CalibrationSampleOutcome::RejectedSpike { rejected_spikes: 2 });
        assert_eq!(cal.bias(), GyroBias::default());
        assert!(matches!(cal.push_sample([0.5; 3]).unwrap(),
            CalibrationSampleOutcome::Accepted { collected: 1, .. }));
        assert!(matches!(cal.push_sample([0.5; 3]).unwrap(),
            CalibrationSampleOutcome::Completed(_)));
        // Pushing after Completed returns CalibrationNotStarted.
        assert_eq!(
            cal.push_sample([0.0, 0.0, 0.0]),
            Err(GyroError::CalibrationNotStarted)
        );
    }

    #[test]
    fn calibration_imu_loss_mid_sampling_retires_prior_bias() {
        let prior = GyroBias {
            offset_deg_s: [0.4, -0.6, 0.1],
            calibrated: true,
        };
        let mut cal = GyroCalibrator::with_prior_bias(true, prior);
        cal.start().unwrap();
        cal.push_sample([2.0, 2.0, 2.0]).unwrap();
        cal.set_has_imu(false);
        assert_eq!(cal.state(), CalibrationState::Unavailable);
        assert_eq!(cal.bias(), GyroBias::default());
        assert_eq!(cal.push_sample([0.0, 0.0, 0.0]), Err(GyroError::NoImuSensor));

        cal.set_has_imu(true);
        assert_eq!(cal.state(), CalibrationState::Idle);
        assert_eq!(cal.bias(), GyroBias::default());
    }

    #[test]
    fn m27a_processor_never_reuses_bias_after_sensor_loss() {
        let bias = GyroBias { offset_deg_s: [0., -1., 0.], calibrated: true };
        let mut p = GyroProcessor::with_bias(GyroConfig { behavior: GyroBehavior::AsRightStick,
            activation: GyroActivation::AlwaysOn, deadzone_deg_s: 0., ..Default::default() }, bias, true);
        let gate = GyroTriggerState::default();
        assert_eq!(p.step(bias.offset_deg_s, gate, 0.), GyroOutput::RightStick { x: 0., y: 0. });
        p.set_has_imu(false);
        assert_eq!(p.step([0.; 3], gate, 0.), GyroOutput::NoImuSensor);
        p.set_bias(bias); // Offline review cannot seed a replacement either.
        p.set_has_imu(true);
        assert_eq!(p.bias(), GyroBias::default());
        assert_eq!(p.step([0.; 3], gate, 0.), GyroOutput::RightStick { x: 0., y: 0. });
    }

    #[test]
    fn deadzone_continuity_and_sensitivity_monotonicity() {
        let cfg = GyroConfig {
            behavior: GyroBehavior::AsRightStick,
            deadzone_deg_s: 5.0,
            sensitivity: 1.5,
            stick_full_scale_deg_s: 90.0,
            ..GyroConfig::default()
        };
        let proc = GyroProcessor::new(cfg, true);

        let mut prev_x = 0.0_f32;
        for step in 0..=100 {
            let rate = step as f32;
            match proc.step([0.0, -rate, 0.0], GyroTriggerState::default(), 0.016) {
                GyroOutput::RightStick { x, y } => {
                    assert_eq!(y, 0.0);
                    assert!(x.is_finite() && (0.0..=1.0).contains(&x));
                    assert!(x + 1e-6 >= prev_x, "non-monotonic gyro stick at rate={rate}");
                    if rate <= 5.0 {
                        assert_eq!(x, 0.0);
                    }
                    prev_x = x;
                }
                other => panic!("expected RightStick, got {other:?}"),
            }
        }
        assert!(approx_eq(prev_x, 1.0, 1e-5));
    }

    #[test]
    fn mouse_dt_and_delta_clamping_and_dpad_mutual_exclusion() {
        let proc_mouse = GyroProcessor::new(
            GyroConfig {
                behavior: GyroBehavior::AsMouse,
                deadzone_deg_s: 0.0,
                sensitivity: MAX_SENSITIVITY,
                mouse_counts_per_deg: 100.0,
                ..GyroConfig::default()
            },
            true,
        );
        // Huge dt_secs clamps to MAX_DT_SECS (0.25), huge rate clamps to MAX_MOUSE_DELTA.
        match proc_mouse.step([1_000_000.0, -1_000_000.0, 0.0], GyroTriggerState::default(), 5.0) {
            GyroOutput::MouseDelta { dx, dy } => {
                assert_eq!(dx, MAX_MOUSE_DELTA);
                assert_eq!(dy, -MAX_MOUSE_DELTA);
            }
            other => panic!("expected MouseDelta, got {other:?}"),
        }

        // D-pad never asserts opposing directions simultaneously.
        let proc_dpad = GyroProcessor::new(
            GyroConfig {
                behavior: GyroBehavior::AsDpad,
                deadzone_deg_s: 0.0,
                dpad_threshold_deg_s: 10.0,
                ..GyroConfig::default()
            },
            true,
        );
        for sample in [
            [20.0, -20.0, 0.0],
            [-20.0, 20.0, 0.0],
            [0.0, 0.0, 0.0],
            [f32::NAN, f32::INFINITY, 0.0],
        ] {
            if let GyroOutput::Dpad(d) = proc_dpad.step(sample, GyroTriggerState::default(), 0.016) {
                assert!(!(d.up && d.down));
                assert!(!(d.left && d.right));
            } else {
                panic!("expected Dpad output");
            }
        }
    }
}
