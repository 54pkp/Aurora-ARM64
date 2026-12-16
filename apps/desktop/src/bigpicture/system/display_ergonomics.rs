//! Steam Game Mode display ergonomics:
//! - **Perceptual Backlight Curve with Anti-Blackout Floor**: maps user UI
//!   brightness (`0..=100%`) to hardware DRM/DSI backlight integers
//!   (`0..=max_brightness`, e.g. Odin 3 `4095`) along a perceptual power curve
//!   while enforcing a non-zero minimum floor (`>= 1%` of `max_brightness`) so
//!   sliding to `0%` dims smoothly without blacking out the physical DSI panel.
//! - **Night Mode (夜间模式) Schedule & HDR Guard**: models daily schedules
//!   (`start_minute..end_minute`, wrapping cleanly across midnight), color
//!   temperature (`2700..=6500 K`), and RGB white-point multipliers, with a
//!   strict HDR bypass guard that forces neutral `[1.0, 1.0, 1.0]` output and
//!   surfaces a Chinese notice whenever HDR is active.

#![allow(dead_code)]

use serde::{Deserialize, Serialize};

/// Default hardware `max_brightness` for the AYN Odin 3 DSI panel.
pub(crate) const ODIN3_MAX_BRIGHTNESS: u32 = 4095;

/// Default perceptual luminance gamma (Stevens' power law / display gamma).
pub(crate) const DEFAULT_PERCEPTUAL_GAMMA: f64 = 2.2;
/// Minimum allowed perceptual gamma exponent.
pub(crate) const MIN_PERCEPTUAL_GAMMA: f64 = 1.0;
/// Maximum allowed perceptual gamma exponent.
pub(crate) const MAX_PERCEPTUAL_GAMMA: f64 = 4.0;

/// Warmest supported Night Mode color temperature (Kelvin).
pub(crate) const MIN_COLOR_TEMP_KELVIN: u16 = 2700;
/// Neutral daylight (D65) color temperature upper bound (Kelvin).
pub(crate) const MAX_COLOR_TEMP_KELVIN: u16 = 6500;
/// Default warm Night Mode color temperature (Kelvin).
pub(crate) const DEFAULT_COLOR_TEMP_KELVIN: u16 = 3400;
/// Neutral white-point temperature corresponding to `[1.0, 1.0, 1.0]`.
pub(crate) const NEUTRAL_WHITE_POINT_KELVIN: u16 = 6500;
/// Identity RGB white-point multipliers (no tint applied).
pub(crate) const NEUTRAL_RGB_MULTIPLIERS: [f32; 3] = [1.0, 1.0, 1.0];

/// Total minutes in a 24-hour day.
pub(crate) const MINUTES_PER_DAY: u16 = 24 * 60;

/// User-facing notice shown when HDR output forces Night Mode to pause.
pub(crate) const HDR_NIGHT_MODE_BYPASS_NOTICE: &str =
    "HDR 模式下已自动暂停夜间模式以避免偏色";

/// Computes the minimum safe non-zero backlight floor (`>= 1%` of
/// `max_brightness`, e.g. `41` for `max_brightness = 4095`) so the physical
/// DSI panel never blacks out at `0%` UI brightness.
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
///
/// Linearly interpolates in perceptual brightness space `P = (raw / max)^(1 / gamma)`
/// between `P_min = (min_visible / max)^(1 / gamma)` and `1.0`, then converts back
/// to hardware luminance via `P^gamma * max`. This yields smooth perceptual steps,
/// guarantees `percent_to_raw(0) == min_visible`, and provides a closed-form exact
/// inverse mapping.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BacklightCurve {
    max_brightness: u32,
    min_visible: u32,
    gamma: f64,
}

impl Default for BacklightCurve {
    fn default() -> Self {
        Self::odin3()
    }
}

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

    /// Maximum hardware backlight integer supported by the panel.
    pub(crate) const fn max_brightness(&self) -> u32 {
        self.max_brightness
    }

    /// Enforced anti-blackout minimum hardware backlight value.
    pub(crate) const fn min_visible(&self) -> u32 {
        self.min_visible
    }

    /// Perceptual gamma exponent used by this curve.
    pub(crate) const fn gamma(&self) -> f64 {
        self.gamma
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

    /// Steps UI brightness by `delta` percentage points (clamped to `0..=100`)
    /// and returns `(new_percent, hardware_raw)`.
    pub(crate) fn step_percent(&self, current_percent: u8, delta: i8) -> (u8, u32) {
        let next = (current_percent.min(100) as i16 + delta as i16).clamp(0, 100) as u8;
        (next, self.percent_to_raw(next))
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

    /// Returns `true` when the active window crosses midnight (`start > end`).
    pub(crate) const fn wraps_midnight(&self) -> bool {
        self.start_minute() > self.end_minute()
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

/// Converts a color temperature in Kelvin (`2700..=6500 K`, clamped) into
/// normalized `[R, G, B]` white-point multipliers in `(0.0, 1.0]`.
///
/// Based on Tanner Helland's blackbody approximation normalized so `6500 K`
/// maps to exact neutral `[1.0, 1.0, 1.0]` and warmer temperatures smoothly
/// attenuate green and blue while preserving red at `1.0`.
pub(crate) fn kelvin_to_rgb_multipliers(kelvin: u16) -> [f32; 3] {
    let clamped = clamp_color_temp_kelvin(kelvin);
    if clamped == NEUTRAL_WHITE_POINT_KELVIN {
        return NEUTRAL_RGB_MULTIPLIERS;
    }

    let temp = (clamped as f64) / 100.0;
    let d65_temp = (NEUTRAL_WHITE_POINT_KELVIN as f64) / 100.0;

    let green_raw = |t: f64| -> f64 { 99.470_802_586_1 * t.ln() - 161.119_568_166_1 };
    let blue_raw = |t: f64| -> f64 { 138.517_731_223_1 * (t - 10.0).ln() - 305.044_792_730_7 };

    let g = (green_raw(temp) / green_raw(d65_temp)).clamp(0.0, 1.0) as f32;
    let b = (blue_raw(temp) / blue_raw(d65_temp)).clamp(0.0, 1.0) as f32;

    [1.0, g, b]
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
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct NightModeEvaluation {
    /// Current operational status.
    pub status: NightModeStatus,
    /// Effective RGB white-point multipliers (`[1.0, 1.0, 1.0]` when inactive
    /// or bypassed for HDR).
    pub rgb_multipliers: [f32; 3],
    /// Effective color temperature in Kelvin (`6500` when inactive or bypassed).
    pub effective_kelvin: u16,
    /// Optional Chinese notice explaining why Night Mode is paused.
    pub notice: Option<&'static str>,
}

impl NightModeEvaluation {
    /// Returns `true` when warm RGB white-point multipliers are actively applied.
    pub(crate) const fn is_applying_tint(&self) -> bool {
        matches!(self.status, NightModeStatus::Active)
    }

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

    /// Updates the target color temperature, clamping to `2700..=6500 K`.
    pub(crate) fn set_color_temp_kelvin(&mut self, kelvin: u16) {
        self.color_temp_kelvin = clamp_color_temp_kelvin(kelvin);
    }

    /// Evaluates Night Mode at `minute_of_day` (`0..1440`) and `is_hdr_active`.
    ///
    /// Enforces a strict HDR bypass guard: whenever `is_hdr_active` is `true`,
    /// `rgb_multipliers` is guaranteed to be neutral `[1.0, 1.0, 1.0]`, and if
    /// Night Mode would otherwise be active, [`HDR_NIGHT_MODE_BYPASS_NOTICE`]
    /// is returned so Auto-HDR / HDR LUTs are never corrupted.
    pub(crate) fn evaluate(&self, minute_of_day: u16, is_hdr_active: bool) -> NightModeEvaluation {
        if !self.enabled {
            return NightModeEvaluation {
                status: NightModeStatus::Disabled,
                rgb_multipliers: NEUTRAL_RGB_MULTIPLIERS,
                effective_kelvin: NEUTRAL_WHITE_POINT_KELVIN,
                notice: None,
            };
        }

        let in_active_window = !self.use_schedule || self.schedule.is_active_at(minute_of_day);
        if !in_active_window {
            return NightModeEvaluation {
                status: NightModeStatus::ScheduledInactive,
                rgb_multipliers: NEUTRAL_RGB_MULTIPLIERS,
                effective_kelvin: NEUTRAL_WHITE_POINT_KELVIN,
                notice: None,
            };
        }

        if is_hdr_active {
            return NightModeEvaluation {
                status: NightModeStatus::BypassedForHdr,
                rgb_multipliers: NEUTRAL_RGB_MULTIPLIERS,
                effective_kelvin: NEUTRAL_WHITE_POINT_KELVIN,
                notice: Some(HDR_NIGHT_MODE_BYPASS_NOTICE),
            };
        }

        let kelvin = self.clamped_kelvin();
        NightModeEvaluation {
            status: NightModeStatus::Active,
            rgb_multipliers: kelvin_to_rgb_multipliers(kelvin),
            effective_kelvin: kelvin,
            notice: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- Perceptual Backlight Curve & Anti-Blackout Floor ----

    #[test]
    fn safe_floor_enforces_at_least_one_percent_and_non_zero() {
        assert_eq!(safe_min_visible_floor(0), 0);
        assert_eq!(safe_min_visible_floor(1), 1);
        assert_eq!(safe_min_visible_floor(10), 1);
        assert_eq!(safe_min_visible_floor(100), 1);
        assert_eq!(safe_min_visible_floor(4000), 40);
        // Odin 3 DSI panel (4095): ceil(4095 * 1%) = 41 >= 40.
        assert_eq!(safe_min_visible_floor(ODIN3_MAX_BRIGHTNESS), 41);
        assert!(safe_min_visible_floor(ODIN3_MAX_BRIGHTNESS) * 100 >= ODIN3_MAX_BRIGHTNESS);
    }

    #[test]
    fn anti_blackout_floor_prevents_panel_blackout_at_zero_percent() {
        let odin3 = BacklightCurve::odin3();
        assert_eq!(odin3.max_brightness(), 4095);
        assert_eq!(odin3.min_visible(), 41);
        assert_eq!(odin3.percent_to_raw(0), 41);
        assert_eq!(odin3.percent_to_raw(100), 4095);

        // Even if a caller explicitly passes 0 or a sub-1% floor, the safe floor is enforced.
        let clamped_low = BacklightCurve::with_options(4095, 0, 2.2);
        assert_eq!(clamped_low.min_visible(), 41);
        assert_eq!(clamped_low.percent_to_raw(0), 41);

        let clamped_sub_1pct = BacklightCurve::with_options(4095, 10, 2.2);
        assert_eq!(clamped_sub_1pct.min_visible(), 41);

        // Custom higher floor is respected up to max_brightness.
        let custom_floor = BacklightCurve::with_options(4095, 120, 2.2);
        assert_eq!(custom_floor.min_visible(), 120);
        assert_eq!(custom_floor.percent_to_raw(0), 120);

        let over_max_floor = BacklightCurve::with_options(4095, 9999, 2.2);
        assert_eq!(over_max_floor.min_visible(), 4095);
        assert_eq!(over_max_floor.percent_to_raw(0), 4095);
    }

    #[test]
    fn backlight_curve_is_perceptual_and_strictly_monotonic_on_odin3() {
        let curve = BacklightCurve::odin3();
        let mut prev = curve.percent_to_raw(0);
        for pct in 1..=100u8 {
            let raw = curve.percent_to_raw(pct);
            assert!(
                raw > prev,
                "expected strictly increasing raw value at {pct}%: {raw} <= {prev}"
            );
            prev = raw;
        }
        assert_eq!(prev, 4095);

        // Perceptual curve (gamma = 2.2): 50% UI brightness should sit well below
        // the linear midpoint (~2068) so low-light steps feel smooth and fine-grained.
        let mid = curve.percent_to_raw(50);
        assert!(mid > curve.min_visible() && mid < 1500, "unexpected mid raw: {mid}");
    }

    #[test]
    fn backlight_exact_round_trip_for_every_percent_0_to_100() {
        for &max_b in &[1023u32, 2047, 4095, 65535] {
            let curve = BacklightCurve::new(max_b);
            for pct in 0..=100u8 {
                let raw = curve.percent_to_raw(pct);
                assert!(raw >= curve.min_visible() && raw <= max_b);
                let round_tripped = curve.raw_to_percent(raw);
                assert_eq!(
                    round_tripped, pct,
                    "round-trip mismatch for max={max_b} at {pct}% (raw={raw})"
                );
            }
        }
    }

    #[test]
    fn backlight_edge_cases_and_clamping() {
        let zero_panel = BacklightCurve::new(0);
        assert_eq!(zero_panel.min_visible(), 0);
        assert_eq!(zero_panel.percent_to_raw(50), 0);
        assert_eq!(zero_panel.raw_to_percent(0), 0);

        let one_panel = BacklightCurve::new(1);
        assert_eq!(one_panel.min_visible(), 1);
        assert_eq!(one_panel.percent_to_raw(0), 1);
        assert_eq!(one_panel.percent_to_raw(100), 1);

        let curve = BacklightCurve::with_options(4095, 41, f64::NAN);
        assert_eq!(curve.gamma(), DEFAULT_PERCEPTUAL_GAMMA);
        assert_eq!(curve.percent_to_raw(150), 4095);
        assert_eq!(curve.percent_f32_to_raw(f32::NAN), 41);
        assert_eq!(curve.percent_f32_to_raw(-10.0), 41);
        assert_eq!(curve.percent_f32_to_raw(120.0), 4095);

        // Values below anti-blackout floor or above max clamp cleanly on inverse.
        assert_eq!(curve.raw_to_percent(0), 0);
        assert_eq!(curve.raw_to_percent(20), 0);
        assert_eq!(curve.raw_to_percent(41), 0);
        assert_eq!(curve.raw_to_percent(4095), 100);
        assert_eq!(curve.raw_to_percent(9999), 100);

        // Controller stepping clamps cleanly at 0 and 100.
        assert_eq!(curve.step_percent(2, -5), (0, 41));
        assert_eq!(curve.step_percent(98, 5), (100, 4095));
    }

    // ---- Night Mode Schedule (including Midnight Wrap) ----

    #[test]
    fn midnight_wrapping_schedule_evaluates_boundaries_cleanly() {
        // 22:00 (1320) .. 07:00 (420)
        let sched = NightModeSchedule::from_hm(22, 0, 7, 0);
        assert!(sched.wraps_midnight());
        assert_eq!(sched.format_window(), "22:00 - 07:00");

        // Just before start -> inactive
        assert!(!sched.is_active_at(21 * 60 + 59));
        // Exact start -> active
        assert!(sched.is_active_at(22 * 60));
        // Just before midnight -> active
        assert!(sched.is_active_at(23 * 60 + 59));
        // Exact midnight -> active
        assert!(sched.is_active_at(0));
        // Modulo-1440 wrap at 24:00 -> active
        assert!(sched.is_active_at(MINUTES_PER_DAY));
        // Just before end -> active
        assert!(sched.is_active_at(6 * 60 + 59));
        // Exact end (half-open) -> inactive
        assert!(!sched.is_active_at(7 * 60));
        // Midday -> inactive
        assert!(!sched.is_active_at(12 * 60));
    }

    #[test]
    fn same_day_edge_and_empty_schedules() {
        // Same-day window: 09:00..17:00
        let daytime = NightModeSchedule::from_hm(9, 0, 17, 0);
        assert!(!daytime.wraps_midnight());
        assert!(!daytime.is_active_at(8 * 60 + 59));
        assert!(daytime.is_active_at(9 * 60));
        assert!(daytime.is_active_at(16 * 60 + 59));
        assert!(!daytime.is_active_at(17 * 60));

        // Late-evening window ending at midnight: 23:00..00:00
        let until_midnight = NightModeSchedule::from_hm(23, 0, 0, 0);
        assert!(until_midnight.wraps_midnight());
        assert!(!until_midnight.is_active_at(22 * 60 + 59));
        assert!(until_midnight.is_active_at(23 * 60));
        assert!(until_midnight.is_active_at(23 * 60 + 59));
        assert!(!until_midnight.is_active_at(0));

        // Early-morning window starting at midnight: 00:00..06:00
        let after_midnight = NightModeSchedule::from_hm(0, 0, 6, 0);
        assert!(!after_midnight.wraps_midnight());
        assert!(!after_midnight.is_active_at(23 * 60 + 59));
        assert!(after_midnight.is_active_at(0));
        assert!(after_midnight.is_active_at(5 * 60 + 59));
        assert!(!after_midnight.is_active_at(6 * 60));

        // Empty window: start == end
        let empty = NightModeSchedule::from_hm(12, 0, 12, 0);
        assert!(!empty.wraps_midnight());
        assert!(!empty.is_active_at(0));
        assert!(!empty.is_active_at(12 * 60));
    }

    // ---- Color Temperature Clamping & RGB White-Point Multipliers ----

    #[test]
    fn kelvin_clamping_enforces_2700_to_6500() {
        assert_eq!(clamp_color_temp_kelvin(0), MIN_COLOR_TEMP_KELVIN);
        assert_eq!(clamp_color_temp_kelvin(1500), MIN_COLOR_TEMP_KELVIN);
        assert_eq!(clamp_color_temp_kelvin(2700), 2700);
        assert_eq!(clamp_color_temp_kelvin(4000), 4000);
        assert_eq!(clamp_color_temp_kelvin(6500), 6500);
        assert_eq!(clamp_color_temp_kelvin(9000), MAX_COLOR_TEMP_KELVIN);

        let mut cfg = NightModeConfig::default();
        cfg.set_color_temp_kelvin(1000);
        assert_eq!(cfg.color_temp_kelvin, 2700);
        cfg.set_color_temp_kelvin(10_000);
        assert_eq!(cfg.color_temp_kelvin, 6500);
    }

    #[test]
    fn kelvin_to_rgb_is_neutral_at_6500k_and_warms_monotonically() {
        assert_eq!(kelvin_to_rgb_multipliers(6500), [1.0, 1.0, 1.0]);
        assert_eq!(kelvin_to_rgb_multipliers(12_000), [1.0, 1.0, 1.0]);

        let warm = kelvin_to_rgb_multipliers(2700);
        assert_eq!(warm, kelvin_to_rgb_multipliers(1000));
        assert_eq!(warm[0], 1.0);
        assert!(warm[1] > 0.5 && warm[1] < 0.8, "2700K green={}", warm[1]);
        assert!(warm[2] > 0.2 && warm[2] < 0.5, "2700K blue={}", warm[2]);
        assert!(warm[1] > warm[2], "2700K must attenuate blue more than green");

        let mut prev = warm;
        for k in (2800..=6500).step_by(100) {
            let cur = kelvin_to_rgb_multipliers(k);
            assert_eq!(cur[0], 1.0);
            assert!(cur[1] >= prev[1], "green must rise monotonically at {k}K");
            assert!(cur[2] >= prev[2], "blue must rise monotonically at {k}K");
            assert!(cur[1] <= 1.0 && cur[2] <= 1.0);
            prev = cur;
        }
    }

    // ---- Strict HDR Bypass Guard ----

    #[test]
    fn hdr_bypass_guard_forces_neutral_rgb_and_chinese_notice() {
        let cfg = NightModeConfig {
            enabled: true,
            use_schedule: true,
            schedule: NightModeSchedule::from_hm(22, 0, 7, 0),
            color_temp_kelvin: 3200,
        };

        // Inside midnight-wrapping window (01:30), SDR -> Night Mode active with warm tint.
        let sdr = cfg.evaluate(90, false);
        assert_eq!(sdr.status, NightModeStatus::Active);
        assert!(sdr.is_applying_tint());
        assert!(!sdr.is_hdr_bypassed());
        assert_eq!(sdr.effective_kelvin, 3200);
        assert_eq!(sdr.rgb_multipliers, kelvin_to_rgb_multipliers(3200));
        assert!(sdr.rgb_multipliers[2] < 0.8);
        assert_eq!(sdr.notice, None);

        // Same time (01:30), HDR active -> strict bypass to neutral [1.0, 1.0, 1.0] + notice.
        let hdr = cfg.evaluate(90, true);
        assert_eq!(hdr.status, NightModeStatus::BypassedForHdr);
        assert!(!hdr.is_applying_tint());
        assert!(hdr.is_hdr_bypassed());
        assert_eq!(hdr.rgb_multipliers, [1.0, 1.0, 1.0]);
        assert_eq!(hdr.effective_kelvin, 6500);
        assert_eq!(
            hdr.notice,
            Some("HDR 模式下已自动暂停夜间模式以避免偏色")
        );

        // Manual Night Mode (use_schedule = false) also strictly bypassed in HDR.
        let manual = NightModeConfig {
            use_schedule: false,
            ..cfg
        };
        let manual_hdr = manual.evaluate(12 * 60, true);
        assert_eq!(manual_hdr.status, NightModeStatus::BypassedForHdr);
        assert_eq!(manual_hdr.rgb_multipliers, [1.0, 1.0, 1.0]);
        assert_eq!(manual_hdr.notice, Some(HDR_NIGHT_MODE_BYPASS_NOTICE));

        // Outside schedule (12:00) -> neutral with no bypass notice even in HDR.
        let outside = cfg.evaluate(12 * 60, true);
        assert_eq!(outside.status, NightModeStatus::ScheduledInactive);
        assert_eq!(outside.rgb_multipliers, [1.0, 1.0, 1.0]);
        assert_eq!(outside.notice, None);

        // Disabled -> neutral with no bypass notice even in HDR.
        let disabled = NightModeConfig {
            enabled: false,
            ..cfg
        };
        let off = disabled.evaluate(90, true);
        assert_eq!(off.status, NightModeStatus::Disabled);
        assert_eq!(off.rgb_multipliers, [1.0, 1.0, 1.0]);
        assert_eq!(off.notice, None);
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
