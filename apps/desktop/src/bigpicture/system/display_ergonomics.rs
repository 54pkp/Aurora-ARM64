//! Steam Game Mode display ergonomics:
//! - **Perceptual Backlight Curve with Anti-Blackout Floor**: maps user UI
//!   brightness (`0..=100%`) to hardware DRM/DSI backlight integers
//!   (`0..=max_brightness`, e.g. Odin 3 `4095`) along a perceptual power curve
//!   while enforcing a non-zero minimum floor (`>= 1%` of `max_brightness`) so
//!   sliding to `0%` dims smoothly without blacking out the physical DSI panel.
//! - **Night Mode (夜间模式) Schedule & HDR Guard**: models daily schedules
//!   (`start_minute..end_minute`, wrapping cleanly across midnight) and color
//!   temperature (`2700..=6500 K`), with a strict HDR bypass guard that surfaces
//!   a Chinese notice whenever HDR is active.

use serde::{Deserialize, Serialize};

/// Default hardware `max_brightness` for the AYN Odin 3 DSI panel.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) const ODIN3_MAX_BRIGHTNESS: u32 = 4095;

/// Default perceptual luminance gamma (Stevens' power law / display gamma).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) const DEFAULT_PERCEPTUAL_GAMMA: f64 = 2.2;
/// Minimum allowed perceptual gamma exponent.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) const MIN_PERCEPTUAL_GAMMA: f64 = 1.0;
/// Maximum allowed perceptual gamma exponent.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) const MAX_PERCEPTUAL_GAMMA: f64 = 4.0;

/// Warmest supported Night Mode color temperature (Kelvin).
pub(crate) const MIN_COLOR_TEMP_KELVIN: u16 = 2700;
/// Neutral daylight (D65) color temperature upper bound (Kelvin).
pub(crate) const MAX_COLOR_TEMP_KELVIN: u16 = 6500;
/// Default warm Night Mode color temperature (Kelvin).
pub(crate) const DEFAULT_COLOR_TEMP_KELVIN: u16 = 3400;

/// Total minutes in a 24-hour day.
pub(crate) const MINUTES_PER_DAY: u16 = 24 * 60;

/// User-facing notice shown when HDR output forces Night Mode to pause.
pub(crate) const HDR_NIGHT_MODE_BYPASS_NOTICE: &str =
    "HDR 模式下已自动暂停夜间模式以避免偏色";

/// Computes the minimum safe non-zero backlight floor (`>= 1%` of
/// `max_brightness`, e.g. `41` for `max_brightness = 4095`) so the physical
/// DSI panel never blacks out at `0%` UI brightness.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) const fn safe_min_visible_floor(max_brightness: u32) -> u32 {
    if max_brightness == 0 {
        return 0;
    }
    let one_percent = max_brightness.div_ceil(100);
    let floor = if one_percent < 1 { 1 } else { one_percent };
    if floor > max_brightness {
        max_brightness
    } else {
        floor
    }
}

/// Perceptual backlight mapper with an enforced anti-blackout floor.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BacklightCurve {
    max_brightness: u32,
    min_visible: u32,
    gamma: f64,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl BacklightCurve {
    /// Creates a perceptual curve for the given `max_brightness` using the
    /// default perceptual gamma (`2.2`) and safe `>= 1%` anti-blackout floor.
    pub(crate) fn new(max_brightness: u32) -> Self {
        Self::with_options(
            max_brightness,
            safe_min_visible_floor(max_brightness),
            DEFAULT_PERCEPTUAL_GAMMA,
        )
    }

    /// Creates a perceptual curve tuned for the Odin 3 DSI panel (`4095`).
    pub(crate) fn odin3() -> Self {
        Self::new(ODIN3_MAX_BRIGHTNESS)
    }

    /// Computes the minimum safe non-zero backlight floor (`>= 1%` of `max_brightness`,
    /// e.g. `41` for `max_brightness = 4095`).
    pub(crate) const fn safe_min_visible_floor(max_brightness: u32) -> u32 {
        safe_min_visible_floor(max_brightness)
    }

    /// Creates a curve with an explicit floor and gamma, enforcing that
    /// `min_visible` is at least `safe_min_visible_floor(max_brightness)` and
    /// never exceeds `max_brightness`, and that `gamma` is finite and clamped.
    pub(crate) fn with_options(max_brightness: u32, min_visible: u32, gamma: f64) -> Self {
        let safe_floor = safe_min_visible_floor(max_brightness);
        let clamped_floor = if max_brightness == 0 {
            0
        } else {
            min_visible.max(safe_floor).min(max_brightness)
        };
        let safe_gamma = if gamma.is_finite() {
            gamma.clamp(MIN_PERCEPTUAL_GAMMA, MAX_PERCEPTUAL_GAMMA)
        } else {
            DEFAULT_PERCEPTUAL_GAMMA
        };
        Self {
            max_brightness,
            min_visible: clamped_floor,
            gamma: safe_gamma,
        }
    }

    /// Enforced anti-blackout minimum hardware backlight value.
    #[cfg(test)]
    pub(crate) const fn min_visible(&self) -> u32 {
        self.min_visible
    }

    #[inline]
    fn perceptual_floor(&self) -> f64 {
        ((self.min_visible as f64) / (self.max_brightness as f64)).powf(1.0 / self.gamma)
    }

    /// Maps a UI brightness percentage (`0.0..=100.0`) to a hardware DRM/DSI
    /// backlight integer in `min_visible..=max_brightness`.
    pub(crate) fn percent_f32_to_raw(&self, percent: f32) -> u32 {
        if self.max_brightness == 0 {
            return 0;
        }
        if self.min_visible >= self.max_brightness {
            return self.max_brightness;
        }
        let clamped = if percent.is_nan() {
            0.0
        } else {
            percent.clamp(0.0, 100.0)
        };
        if clamped <= 0.0 {
            return self.min_visible;
        }
        if clamped >= 100.0 {
            return self.max_brightness;
        }

        let t = (clamped as f64) / 100.0;
        let p_min = self.perceptual_floor();
        let p = p_min + t * (1.0 - p_min);
        let luminance = p.powf(self.gamma);
        let raw = (luminance * (self.max_brightness as f64)).round() as u32;
        raw.clamp(self.min_visible, self.max_brightness)
    }

    /// Maps an integer UI brightness percentage (`0..=100`) to a hardware
    /// DRM/DSI backlight integer in `min_visible..=max_brightness`.
    pub(crate) fn percent_to_raw(&self, percent: u8) -> u32 {
        self.percent_f32_to_raw(percent.min(100) as f32)
    }

    /// Exact inverse mapping from a hardware DRM/DSI backlight integer back to
    /// a UI brightness percentage in `0.0..=100.0`.
    pub(crate) fn raw_to_percent_f32(&self, raw: u32) -> f32 {
        if self.max_brightness == 0 {
            return 0.0;
        }
        if raw <= self.min_visible {
            return 0.0;
        }
        if raw >= self.max_brightness {
            return 100.0;
        }

        let p_min = self.perceptual_floor();
        let denom = 1.0 - p_min;
        if denom <= f64::EPSILON {
            return 100.0;
        }
        let luminance = (raw as f64) / (self.max_brightness as f64);
        let p = luminance.powf(1.0 / self.gamma);
        let t = ((p - p_min) / denom).clamp(0.0, 1.0);
        (t * 100.0) as f32
    }

    /// Exact integer inverse mapping from a hardware backlight value to UI
    /// brightness percentage (`0..=100`).
    pub(crate) fn raw_to_percent(&self, raw: u32) -> u8 {
        self.raw_to_percent_f32(raw).round().clamp(0.0, 100.0) as u8
    }
}

/// Daily Night Mode active window represented as half-open minutes since
/// midnight (`start_minute..end_minute`, normalized to `0..1440`).
///
/// When `start_minute > end_minute` (e.g. `22:00..07:00`), the window wraps
/// cleanly across midnight. When `start_minute == end_minute`, the window is
/// empty and never active.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NightModeSchedule {
    start_minute: u16,
    end_minute: u16,
}

impl Default for NightModeSchedule {
    fn default() -> Self {
        Self::from_hm(22, 0, 7, 0)
    }
}

impl NightModeSchedule {
    /// Creates a schedule from minutes since midnight (normalized modulo 1440).
    pub(crate) const fn new(start_minute: u16, end_minute: u16) -> Self {
        Self {
            start_minute: start_minute % MINUTES_PER_DAY,
            end_minute: end_minute % MINUTES_PER_DAY,
        }
    }

    /// Creates a schedule from 24-hour `(hour, minute)` pairs.
    pub(crate) const fn from_hm(
        start_hour: u8,
        start_min: u8,
        end_hour: u8,
        end_min: u8,
    ) -> Self {
        let start = ((start_hour as u16) % 24) * 60 + ((start_min as u16) % 60);
        let end = ((end_hour as u16) % 24) * 60 + ((end_min as u16) % 60);
        Self::new(start, end)
    }

    /// Window start in minutes since midnight (`0..1440`).
    pub(crate) const fn start_minute(&self) -> u16 {
        self.start_minute % MINUTES_PER_DAY
    }

    /// Window end in minutes since midnight (`0..1440`).
    pub(crate) const fn end_minute(&self) -> u16 {
        self.end_minute % MINUTES_PER_DAY
    }

    /// Returns `true` if `minute_of_day` (normalized modulo `1440`) falls inside
    /// `start_minute..end_minute`, handling midnight wrap-around cleanly.
    pub(crate) const fn is_active_at(&self, minute_of_day: u16) -> bool {
        let minute = minute_of_day % MINUTES_PER_DAY;
        let start = self.start_minute();
        let end = self.end_minute();
        if start == end {
            false
        } else if start < end {
            minute >= start && minute < end
        } else {
            minute >= start || minute < end
        }
    }

    /// Formats the schedule as `"HH:MM - HH:MM"`.
    pub(crate) fn format_window(&self) -> String {
        let start = self.start_minute();
        let end = self.end_minute();
        format!(
            "{:02}:{:02} - {:02}:{:02}",
            start / 60,
            start % 60,
            end / 60,
            end % 60
        )
    }
}

/// Clamps a Night Mode color temperature to the supported `2700..=6500 K` range.
pub(crate) const fn clamp_color_temp_kelvin(kelvin: u16) -> u16 {
    if kelvin < MIN_COLOR_TEMP_KELVIN {
        MIN_COLOR_TEMP_KELVIN
    } else if kelvin > MAX_COLOR_TEMP_KELVIN {
        MAX_COLOR_TEMP_KELVIN
    } else {
        kelvin
    }
}

/// Persistent Night Mode user configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NightModeConfig {
    /// Master toggle for Night Mode.
    pub enabled: bool,
    /// When `true`, Night Mode only activates inside `schedule`; when `false`,
    /// it stays active whenever `enabled` is `true` (subject to HDR guard).
    pub use_schedule: bool,
    /// Daily schedule window (`start_minute..end_minute`).
    pub schedule: NightModeSchedule,
    /// Target color temperature in Kelvin (clamped to `2700..=6500 K`).
    pub color_temp_kelvin: u16,
}

impl Default for NightModeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            use_schedule: true,
            schedule: NightModeSchedule::default(),
            color_temp_kelvin: DEFAULT_COLOR_TEMP_KELVIN,
        }
    }
}

/// Effective runtime state of Night Mode after evaluating schedule and HDR.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NightModeStatus {
    /// Master switch is off.
    Disabled,
    /// Master switch is on with a schedule, but current time is outside the window.
    ScheduledInactive,
    /// Night Mode is actively tinting the display.
    Active,
    /// Night Mode would be active, but HDR output is active so it is bypassed
    /// to avoid corrupting Auto-HDR / HDR LUTs.
    BypassedForHdr,
}

/// Result of evaluating [`NightModeConfig`] at a given time and HDR state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NightModeEvaluation {
    /// Current operational status.
    pub status: NightModeStatus,
    /// Optional Chinese notice explaining why Night Mode is paused.
    pub notice: Option<&'static str>,
}

impl NightModeEvaluation {
    /// Returns `true` when HDR output forced a strict bypass.
    pub(crate) const fn is_hdr_bypassed(&self) -> bool {
        matches!(self.status, NightModeStatus::BypassedForHdr)
    }
}

impl NightModeConfig {
    /// Returns the color temperature clamped to `2700..=6500 K`.
    pub(crate) const fn clamped_kelvin(&self) -> u16 {
        clamp_color_temp_kelvin(self.color_temp_kelvin)
    }

    /// Evaluates Night Mode at `minute_of_day` (`0..1440`) and `is_hdr_active`.
    pub(crate) fn evaluate(&self, minute_of_day: u16, is_hdr_active: bool) -> NightModeEvaluation {
        if !self.enabled {
            return NightModeEvaluation {
                status: NightModeStatus::Disabled,
                notice: None,
            };
        }

        let in_active_window = !self.use_schedule || self.schedule.is_active_at(minute_of_day);
        if !in_active_window {
            return NightModeEvaluation {
                status: NightModeStatus::ScheduledInactive,
                notice: None,
            };
        }

        if is_hdr_active {
            return NightModeEvaluation {
                status: NightModeStatus::BypassedForHdr,
                notice: Some(HDR_NIGHT_MODE_BYPASS_NOTICE),
            };
        }

        NightModeEvaluation {
            status: NightModeStatus::Active,
            notice: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_floor_and_anti_blackout_odin3_curve() {
        assert_eq!(safe_min_visible_floor(0), 0);
        assert_eq!(safe_min_visible_floor(ODIN3_MAX_BRIGHTNESS), 41);

        let curve = BacklightCurve::odin3();
        assert_eq!(curve.min_visible(), 41);
        assert_eq!(curve.percent_to_raw(0), 41);
        assert_eq!(curve.percent_to_raw(100), ODIN3_MAX_BRIGHTNESS);

        let mut prev = curve.percent_to_raw(0);
        for pct in 1..=100u8 {
            let raw = curve.percent_to_raw(pct);
            assert!(raw > prev);
            assert_eq!(curve.raw_to_percent(raw), pct);
            prev = raw;
        }
    }

    #[test]
    fn midnight_wrapping_and_same_day_schedules() {
        let sched = NightModeSchedule::from_hm(22, 0, 7, 0);
        assert_eq!(sched.format_window(), "22:00 - 07:00");
        assert!(!sched.is_active_at(21 * 60 + 59));
        assert!(sched.is_active_at(22 * 60));
        assert!(sched.is_active_at(0));
        assert!(sched.is_active_at(6 * 60 + 59));
        assert!(!sched.is_active_at(7 * 60));

        let empty = NightModeSchedule::from_hm(12, 0, 12, 0);
        assert!(!empty.is_active_at(12 * 60));
    }

    #[test]
    fn kelvin_clamping_and_hdr_bypass_guard() {
        assert_eq!(clamp_color_temp_kelvin(1500), MIN_COLOR_TEMP_KELVIN);
        assert_eq!(clamp_color_temp_kelvin(4000), 4000);
        assert_eq!(clamp_color_temp_kelvin(9000), MAX_COLOR_TEMP_KELVIN);

        let cfg = NightModeConfig {
            enabled: true,
            use_schedule: true,
            schedule: NightModeSchedule::from_hm(22, 0, 7, 0),
            color_temp_kelvin: 3200,
        };
        let sdr = cfg.evaluate(90, false);
        assert_eq!(sdr.status, NightModeStatus::Active);
        assert!(!sdr.is_hdr_bypassed());
        assert_eq!(sdr.notice, None);

        let hdr = cfg.evaluate(90, true);
        assert_eq!(hdr.status, NightModeStatus::BypassedForHdr);
        assert!(hdr.is_hdr_bypassed());
        assert_eq!(hdr.notice, Some(HDR_NIGHT_MODE_BYPASS_NOTICE));

        let outside = cfg.evaluate(12 * 60, true);
        assert_eq!(outside.status, NightModeStatus::ScheduledInactive);
        assert_eq!(outside.notice, None);
    }

    #[test]
    fn night_mode_config_serde_round_trip() {
        let cfg = NightModeConfig {
            enabled: true,
            use_schedule: true,
            schedule: NightModeSchedule::from_hm(21, 30, 6, 45),
            color_temp_kelvin: 3600,
        };
        let json = serde_json::to_string(&cfg).expect("serialize NightModeConfig");
        let decoded: NightModeConfig =
            serde_json::from_str(&json).expect("deserialize NightModeConfig");
        assert_eq!(decoded, cfg);
    }
}
