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

use i18n::t;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

pub(crate) mod saver;
pub(crate) use saver::saver_minutes;

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[path = "controls/ambient_light.rs"]
pub(super) mod ambient_light;

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AmbientIssue {
    NoSensor,
    ServiceNotReady,
    Ambiguous,
    PermissionDenied,
    ReadFailed,
    Stale,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct AmbientSnapshot {
    pub(crate) lux: f64,
    pub(crate) sampled_at: Instant,
    /// Retired on source changes, sampling gaps, and suspend/resume.
    pub(crate) source_generation: u64,
    /// Advice only, using UI slider percent; does not set screen brightness.
    pub(crate) suggested_percent: Option<u8>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum AmbientLightView {
    Pending,
    Observed(AmbientSnapshot),
    Unavailable(AmbientIssue),
}

/// Only a real OS permission error is a permission denial. Keep missing,
/// malformed, replaced and arbitrary failed reads distinguishable.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn ambient_io_issue(error: std::io::Error) -> AmbientIssue {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        AmbientIssue::PermissionDenied
    } else {
        AmbientIssue::ReadFailed
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AmbientOwnerIssue {
    OnlineSessionRequired,
    ForegroundRequired,
    Resuming,
    TestSession,
}

/// Presentation only; a label or a pending reason can never grant a write.
/// Ready is derived from the existing joint broker proof, under its lock.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AmbientOutputView {
    Ready(u64),
    Checking,
    NoManagedChannel,
    Incompatible,
    Unconfirmed,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl AmbientOutputView {
    pub(crate) fn generation(self) -> Option<u64> {
        match self {
            Self::Ready(generation) => Some(generation),
            _ => None,
        }
    }
}

#[cfg(test)]
#[test]
fn w52_ambient_permission_reason_requires_real_permission_error() {
    use std::io::{Error, ErrorKind};
    assert_eq!(ambient_io_issue(Error::from(ErrorKind::PermissionDenied)), AmbientIssue::PermissionDenied);
    for kind in [ErrorKind::NotFound, ErrorKind::TimedOut, ErrorKind::InvalidData, ErrorKind::Other] {
        assert_eq!(ambient_io_issue(Error::from(kind)), AmbientIssue::ReadFailed);
    }
}

// Advisory interpolation on a log-lux axis, independent of display nits,
// physical backlight counts, brightness preferences and output authority.
// These are provisional UI policy knots, not a device calibration.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn ambient_brightness_suggestion(lux: f64) -> u8 {
    const KNOTS: [(f64, f64); 7] = [
        (0.0, 12.0), (5.0, 18.0), (30.0, 30.0), (120.0, 44.0),
        (500.0, 62.0), (2000.0, 80.0), (10_000.0, 100.0),
    ];
    for pair in KNOTS.windows(2) {
        let [(lo, low_pct), (hi, high_pct)] = pair else { unreachable!() };
        if lux <= *hi {
            let portion = (lux.ln_1p() - lo.ln_1p()) / (hi.ln_1p() - lo.ln_1p());
            return (low_pct + portion * (high_pct - low_pct)).round() as u8;
        }
    }
    100
}

#[cfg(test)]
#[test]
fn w52_ambient_advice_curve_is_monotone_and_has_no_backlight_dependency() {
    assert_eq!(ambient_brightness_suggestion(0.0), 12);
    assert_eq!(ambient_brightness_suggestion(120.0), 44);
    assert_eq!(ambient_brightness_suggestion(100_000.0), 100);
    let levels = [0.0, 2.0, 5.0, 15.0, 30.0, 120.0, 350.0, 2000.0, 7500.0, 100_000.0];
    let mapped = levels.map(ambient_brightness_suggestion);
    assert!(mapped.windows(2).all(|p| p[0] < p[1]));
}

// These are UI coordinates only. The platform keeps its existing hardware
// curve, minimum write floor, quantization and permission checks.
pub(crate) const BACKLIGHT_TRACK_POINTS: usize = 101;

pub(crate) fn backlight_track_fraction(percent: u8) -> f32 {
    f32::from(percent.min(100)) / 100.0
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BacklightReadback<K> {
    pub(crate) key: K,
    pub(crate) raw: u32,
    pub(crate) percent: u8,
    pub(crate) revision: u64,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl<K> BacklightReadback<K> {
    fn observed(key: Option<K>, raw: Option<u32>, percent: Option<u8>, revision: u64, unsettled: bool) -> Option<Self> {
        if unsettled { return None; }
        Some(Self { key: key?, raw: raw?, percent: percent.filter(|v| *v <= 100)?, revision })
    }

    pub(crate) fn borrowed(&self) -> BacklightReadback<&K> {
        BacklightReadback { key: &self.key, raw: self.raw, percent: self.percent, revision: self.revision }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl<K: Clone> BacklightReadback<&K> {
    pub(crate) fn owned(self) -> BacklightReadback<K> {
        BacklightReadback { key: self.key.clone(), raw: self.raw, percent: self.percent, revision: self.revision }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn handheld_backlight(status: &super::SystemStatus, masked: bool)
    -> Option<BacklightReadback<&super::Backlight>>
{
    let controls = &status.controls;
    BacklightReadback::observed(
        controls.light.as_ref(), controls.light_raw, status.brightness_percent,
        controls.light_observation_revision, masked || controls.unavailable || controls.pending_light,
    )
}

// The input endpoint stays stable during a real same-panel drag, but an
// observed disconnect, wake, range or write-authority change retires it.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn handheld_backlight_endpoint(status: &super::SystemStatus) -> Option<(u64, super::Backlight)> {
    let c = &status.controls;
    if c.loading || c.unavailable || c.light_raw.is_none() { return None; }
    Some((c.light_route_revision, c.light.clone()?))
}

#[test]
fn w52_handheld_brightness_witness_retires_raw_range_and_pending_edges() {
    let seen = |key, raw, pct, unsettled| BacklightReadback::observed(key, raw, pct, 7, unsettled);
    let panel = ("panel-a", 4095);
    let first = seen(Some(panel), Some(628), Some(43), false).unwrap();
    assert_eq!(backlight_track_fraction(first.percent), 0.43);
    assert_eq!(first.borrowed().revision, 7);
    assert_ne!(BacklightReadback::observed(Some(panel), Some(628), Some(43), 8, false), Some(first));
    assert_ne!(seen(Some(panel), Some(629), Some(43), false), Some(first));
    assert_ne!(seen(Some(("panel-a", 2047)), Some(628), Some(43), false), Some(first));
    assert_ne!(seen(Some(("panel-b", 4095)), Some(628), Some(43), false), Some(first));
    assert_eq!(seen(Some(panel), Some(628), Some(43), true), None);
    assert_eq!(seen(None, Some(628), Some(43), false), None);
    assert_eq!(seen(Some(panel), None, Some(43), false), None);
    assert_eq!(seen(Some(panel), Some(628), Some(101), false), None);
    assert_eq!(seen(Some(panel), Some(0), Some(0), false).unwrap().percent, 0);
}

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

    /// Integer readback from a hardware backlight value to UI
    /// brightness percentage (`0..=100`).
    pub(crate) fn raw_to_percent(&self, raw: u32) -> u8 {
        // Integer display readback distinguishes a physically lit low-level
        // panel from an observed off panel; never invent light for raw zero.
        let pct=self.raw_to_percent_f32(raw).round().clamp(0.0, 100.0) as u8;
        pct.max(u8::from(raw>0 && self.max_brightness>0))
    }
}

// Half-open local-time windows and resume reconciliation are independent of
// elapsed uptime: suspend, DST and crossing midnight can skip either boundary.
mod night_clock {
    pub(super) const fn active(minute: u16, start: u16, end: u16) -> bool {
        let day = super::MINUTES_PER_DAY;
        let start = start % day;
        let span = (end % day + day - start) % day;
        (minute % day + day - start) % day < span
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    #[derive(Default)]
    pub(super) struct Resume {
        epoch: u64,
        awaiting_panel_clock: bool,
    }
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    impl Resume {
        pub(super) fn minute(
            &mut self,
            epoch: u64,
            cached: u16,
            wall: impl FnOnce() -> Option<u16>,
        ) -> Option<u16> {
            if epoch != self.epoch {
                self.epoch = epoch;
                self.awaiting_panel_clock = true;
            }
            let cached = cached % super::MINUTES_PER_DAY;
            if !self.awaiting_panel_clock {
                return Some(cached);
            }
            let fresh = wall().filter(|m| *m < super::MINUTES_PER_DAY)?;
            self.awaiting_panel_clock = fresh != cached;
            Some(fresh)
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn midnight_is_half_open_even_if_sleep_skips_both_edges() {
            let (start, end) = (22 * 60, 7 * 60);
            for (m, want) in [
                (start - 1, false),
                (start, true),
                (1439, true),
                (0, true),
                (end - 1, true),
                (end, false),
                (1441, true),
            ] {
                assert_eq!(active(m, start, end), want);
            }
            for m in 0..1440 {
                assert!(!active(m, 0, 0));
                assert_eq!(active(m, 60, 120), (60..120).contains(&m));
            }
        }
        #[test]
        fn a_new_wake_uses_current_wall_clock_until_the_ui_snapshot_catches_up() {
            let mut r = Resume::default();
            let (start, end) = (1320, 420);
            assert_eq!(
                r.minute(0, 1380, || panic!("no wall poll in steady state")),
                Some(1380)
            );
            let mut is_night = |epoch, cached, now| {
                r.minute(epoch, cached, || now)
                    .map(|m| active(m, start, end))
            };
            assert_eq!(is_night(1, 1380, None), None);
            assert_eq!(is_night(1, 1380, Some(480)), Some(false));
            assert_eq!(is_night(1, 1380, Some(481)), Some(false));
            assert_eq!(is_night(1, 481, Some(481)), Some(false));
            assert_eq!(is_night(2, 481, Some(15)), Some(true));
        }
    }
}

#[cfg(test)]
mod w41_manual_control_tests {
    use super::*;

    #[test]
    fn clock_loss_and_06_00_boundary_never_turn_a_stale_gesture_into_a_write() {
        let mut cfg = NightModeConfig::default();
        let at = |seconds, minute| NightWallTime::from_parts(seconds, minute).unwrap();
        let start = at(23 * 3600, 23 * 60);
        let midnight = at(24 * 3600, 0);
        let deadline = 30 * 3600;
        assert_eq!(cfg.toggle_manual_at(false, None, None), Err(NightClockUnavailable));
        assert_eq!(cfg, NightModeConfig::default());
        assert_eq!(cfg.toggle_manual_at(false, Some(start), Some((start, deadline))), Ok(true));
        assert!(!cfg.schedule_enabled());
        assert_eq!(cfg.configured_state_at(Some(midnight)), Some(true));
        let saved = cfg;
        assert_eq!(cfg.configured_state_at(None), None);
        assert_eq!(cfg.toggle_manual_at(true, None, None), Err(NightClockUnavailable));
        let rolled_back = at(22 * 3600, 22 * 60);
        assert_eq!(cfg.configured_state_at(Some(rolled_back)), Some(false));
        let before = at(deadline - 1, 359);
        assert_eq!(before.seconds_until_minute(), 1);
        assert_eq!(cfg.configured_state_at(Some(before)), Some(true));
        let daybreak = at(deadline, 360);
        assert_eq!(cfg.configured_state_at(Some(daybreak)), Some(false));
        assert_eq!(cfg.toggle_manual_at(true, Some(daybreak), None), Ok(false));
        assert_eq!(cfg, saved, "wake or clock loss must not erase the confirmed interval");
        // Previously this stale pre-expiry gesture could clear a resurrected
        // interval. It now has no owner, and it cannot mutate the saved config.
        assert_eq!(cfg.toggle_manual_at(true, Some(before), None), Ok(false));
        assert_eq!(cfg, saved);
        assert_eq!(cfg.manual_active_at(None), Some(false));
    }
}

// An explicit override is stored with the schedule's private representation so
// existing NightModeConfig struct literals and old display-color.json still
// work. None means legacy semantics, not "consent to enable a schedule".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ManualNight {
    Automatic,
    // Legacy persisted value; continue reading without migration or clock rewrite.
    Until([i64; 2]),
    // A fresh explicit activation is distinct even after a clock rollback to
    // the exact same second. The complete lease remains one compare-and-replace value.
    UntilInstance([i64; 2], u64),
}

const MANUAL_MORNING_HOUR: i32 = 6;
const MAX_MANUAL_WINDOW: i64 = 27 * 60 * 60; // permits a civil day with a DST fallback

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NightWallTime {
    unix_seconds: i64,
    minute: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NightClockUnavailable;

#[derive(Clone, Copy)]
pub(crate) enum NightControl {
    ManualUntilMorning { shown_active: bool },
    Schedule,
}

impl NightWallTime {
    pub(crate) fn from_parts(unix_seconds: i64, local_minute: u16) -> Option<Self> {
        let sample = Self { unix_seconds, minute: local_minute };
        sample.valid().then_some(sample)
    }

    pub(crate) fn seconds_until_minute(self) -> u64 {
        60 - self.unix_seconds.rem_euclid(60) as u64
    }

    fn valid(self) -> bool {
        self.unix_seconds >= 0 && self.minute < MINUTES_PER_DAY
    }

    #[cfg(target_os = "linux")]
    fn read_native() -> Option<(Self, libc::tm)> {
        let seconds = i64::try_from(SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).ok()?.as_secs()).ok()?;
        let t: libc::time_t = seconds.try_into().ok()?;
        let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
        // SAFETY: both pointers refer to aligned, live storage; only consume
        // the tm after localtime_r reports successful initialization.
        if unsafe { libc::localtime_r(&t, local.as_mut_ptr()) }.is_null() {
            return None;
        }
        let local = unsafe { local.assume_init() };
        if !(0..24).contains(&local.tm_hour) || !(0..60).contains(&local.tm_min) {
            return None;
        }
        Some((Self::from_parts(seconds, (local.tm_hour * 60 + local.tm_min) as u16)?, local))
    }

    pub(crate) fn now() -> Option<Self> {
        #[cfg(target_os = "linux")]
        { Self::read_native().map(|(sample, _)| sample) }
        #[cfg(not(target_os = "linux"))]
        { None } // native color controls are Linux-only; no guessed UTC or midnight
    }

    /// Read-only UI interaction witness: the same real local sample and
    /// validated morning deadline that a new manual activation would use.
    /// No preference change, and no invented day or guessed UTC offset.
    pub(crate) fn interaction_morning() -> Option<(Self, i64)> {
        let observed = Self::activation()?;
        ManualNight::activation_window(Some(observed))?;
        Some(observed)
    }

    fn activation() -> Option<(Self, i64)> {
        #[cfg(target_os = "linux")]
        {
            let (sample, mut morning) = Self::read_native()?;
            // Local 06:00, independently of the configured schedule bounds.
            // mktime normalizes tomorrow across month/year and resolves the
            // *target* date's offset; adding 24h would be wrong across DST.
            if i32::from(sample.minute) >= MANUAL_MORNING_HOUR * 60 {
                morning.tm_mday = morning.tm_mday.checked_add(1)?;
            }
            morning.tm_hour = MANUAL_MORNING_HOUR;
            morning.tm_min = 0;
            morning.tm_sec = 0;
            morning.tm_isdst = -1;
            // SAFETY: mktime may normalize fields in this initialized local tm.
            let end = unsafe { libc::mktime(&mut morning) };
            if end < 0 || morning.tm_hour != MANUAL_MORNING_HOUR || morning.tm_min != 0 {
                return None;
            }
            Some((sample, i64::try_from(end).ok()?))
        }
        #[cfg(not(target_os = "linux"))]
        { None }
    }
}

impl ManualNight {
    fn activation_window(activation: Option<(NightWallTime, i64)>) -> Option<[i64; 2]> {
        let (opened, expires) = activation?;
        let duration = expires.checked_sub(opened.unix_seconds)?;
        (opened.valid() && (1..=MAX_MANUAL_WINDOW).contains(&duration))
            .then_some([opened.unix_seconds, expires])
    }

    fn from_activation(activation: Option<(NightWallTime, i64)>) -> Option<Self> {
        Self::activation_window(activation).map(|window| {
            use std::sync::atomic::{AtomicU64, Ordering};
            static SERIAL: AtomicU64 = AtomicU64::new(1);
            // A persisted serial from a previous process can equal the next
            // counter. Skip any exact instance already retired by this process.
            loop {
                let next = Self::UntilInstance(window,
                    SERIAL.fetch_add(1, Ordering::Relaxed));
                if !next.retired() { break next; }
            }
        })
    }

    fn retirements() -> &'static std::sync::Mutex<std::collections::HashSet<ManualNight>> {
        static RETIRED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<ManualNight>>> = std::sync::OnceLock::new();
        RETIRED.get_or_init(Default::default)
    }

    fn retired(self) -> bool {
        self.timed() && Self::retirements().lock().unwrap_or_else(|e| e.into_inner()).contains(&self)
    }

    fn timed(self) -> bool { !matches!(self, Self::Automatic) }

    fn active_at(self, sample: Option<NightWallTime>) -> bool {
        let [opened, expires] = match self {
            Self::Automatic => return false,
            Self::Until(window) | Self::UntilInstance(window, _) => window,
        };
        let Some(now) = sample.filter(|s| s.valid()) else { return false; };
        if opened < 0 || !expires.checked_sub(opened).is_some_and(|d| (1..=MAX_MANUAL_WINDOW).contains(&d)) { return false; }
        // All Settings/QAM/color readers share process-local proof; neither a
        // missing clock nor a stale copy of the config can resurrect a lease.
        let mut retired=Self::retirements().lock().unwrap_or_else(|e| e.into_inner());
        if now.unix_seconds >= expires { retired.insert(self); }
        !retired.contains(&self) && (opened..expires).contains(&now.unix_seconds)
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manual: Option<ManualNight>,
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
            manual: None,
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

    /// Change just the chosen hour; keep both the selected time's minute
    /// and the opposite endpoint unchanged.
    pub(crate) const fn with_start_hour(self, hour: u8) -> Self {
        Self { start_minute: (hour as u16 % 24) * 60 + self.start_minute() % 60, ..self }
    }

    pub(crate) const fn with_end_hour(self, hour: u8) -> Self {
        Self { end_minute: (hour as u16 % 24) * 60 + self.end_minute() % 60, ..self }
    }

    /// Accept only an exact, validated endpoint; retain the other end and manual override.
    pub(crate) fn with_exact_endpoint(mut self, start: bool, minute: u16) -> Option<Self> {
        if minute >= MINUTES_PER_DAY { return None; }
        if start { self.start_minute = minute; } else { self.end_minute = minute; }
        Some(self)
    }

    /// Returns `true` if `minute_of_day` (normalized modulo `1440`) falls inside
    /// `start_minute..end_minute`, handling midnight wrap-around cleanly.
    pub(crate) const fn is_active_at(&self, minute_of_day: u16) -> bool {
        night_clock::active(minute_of_day,self.start_minute(),self.end_minute())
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

/// Stored as one compare-and-replace tuple so two surfaces cannot silently
/// combine different tint curves. No entry means the legacy Kelvin path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "[i16; 3]", into = "[i16; 3]")]
pub(crate) struct NightTint {
    pub hue_deg: u8,
    pub peak_pct: u8,
    pub shadow_pct: i8,
}

impl Default for NightTint {
    fn default() -> Self {
        // Amber at the legacy 3400 K setting, no additional shadow bias.
        Self { hue_deg: 27, peak_pct: 77, shadow_pct: 0 }
    }
}

impl TryFrom<[i16; 3]> for NightTint {
    type Error = &'static str;

    fn try_from([hue, peak, shadow]: [i16; 3]) -> Result<Self, Self::Error> {
        if !(0..=60).contains(&hue) || !(50..=100).contains(&peak)
            || !(-100..=100).contains(&shadow) {
            return Err("night tint outside supported range");
        }
        Ok(Self { hue_deg: hue as u8, peak_pct: peak as u8, shadow_pct: shadow as i8 })
    }
}

impl From<NightTint> for [i16; 3] {
    fn from(tint: NightTint) -> Self {
        [tint.hue_deg.into(), tint.peak_pct.into(), tint.shadow_pct.into()]
    }
}

/// Persistent Night Mode user configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NightModeConfig {
    /// Legacy master flag. In explicit mode this pairs with use_schedule.
    pub enabled: bool,
    /// When `true`, Night Mode only activates inside `schedule`; when `false`,
    /// it stays active whenever `enabled` is `true` (subject to HDR guard).
    pub use_schedule: bool,
    /// Daily schedule window (`start_minute..end_minute`).
    pub schedule: NightModeSchedule,
    /// Target color temperature in Kelvin (clamped to `2700..=6500 K`).
    pub color_temp_kelvin: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advanced: Option<NightTint>,
}

impl Default for NightModeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            use_schedule: true,
            schedule: NightModeSchedule::default(),
            color_temp_kelvin: DEFAULT_COLOR_TEMP_KELVIN,
            advanced: None,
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
    /// Effective checkbox for the *manual* control, not the scheduled tint.
    /// Old always-on, unscheduled preferences retain their state until edited.
    pub(crate) fn manual_active_at(&self, now: Option<NightWallTime>) -> Option<bool> {
        match self.schedule.manual {
            None => Some(self.enabled && !self.use_schedule),
            Some(ManualNight::Automatic) => Some(false),
            Some(m) if m.retired() => Some(false),
            Some(m) => now.filter(|s| s.valid()).map(|s| m.active_at(Some(s))),
        }
    }

    pub(crate) fn apply_control(&mut self, control: NightControl) -> Result<bool, NightClockUnavailable> {
        match control {
            NightControl::ManualUntilMorning { shown_active: false } => {
                let activation = NightWallTime::activation();
                self.toggle_manual_at(false, activation.map(|value| value.0), activation)
            }
            NightControl::ManualUntilMorning { shown_active: true } => {
                self.toggle_manual_at(true, NightWallTime::now(), None)
            }
            NightControl::Schedule => self.set_schedule_enabled(!self.schedule_enabled()),
        }
    }

    // Revalidate the painted state against the action-time wall sample.
    // A frame that crossed the deadline cannot edit the expired lease.
    fn toggle_manual_at(
        &mut self, shown_active: bool, now: Option<NightWallTime>, activation: Option<(NightWallTime, i64)>,
    ) -> Result<bool, NightClockUnavailable> {
        if self.manual_active_at(now).ok_or(NightClockUnavailable)? != shown_active {
            return Ok(false);
        }
        self.set_manual_until_morning_at(!shown_active, activation)
    }

    /// A failed clock read must not mutate any preference or report success.
    /// Feed this into the host's existing guarded, atomic write/readback, never
    /// publish a mutated draft directly to a renderer.
    pub(crate) fn set_manual_until_morning(&mut self, on: bool) -> Result<bool, NightClockUnavailable> {
        self.set_manual_until_morning_at(on, on.then(NightWallTime::activation).flatten())
    }

    pub(crate) fn set_manual_until_morning_at(&mut self, on: bool, activation: Option<(NightWallTime, i64)>) -> Result<bool, NightClockUnavailable> {
        let next = if on {
            // Observe/retire the old lease before allocating a new instance,
            // otherwise a previous-process exact serial could be reused.
            ManualNight::activation_window(activation).ok_or(NightClockUnavailable)?;
            if self.schedule.manual.is_some_and(|m| m.active_at(activation.map(|a| a.0))) {
                return Ok(false);
            }
            ManualNight::from_activation(activation).ok_or(NightClockUnavailable)?
        } else {
            ManualNight::Automatic
        };
        if self.schedule.manual == Some(next) { return Ok(false); }
        self.schedule.manual = Some(next);
        Ok(true)
    }

    pub(crate) fn schedule_enabled(&self) -> bool {
        self.enabled && self.use_schedule
    }

    /// Change only schedule ownership; a previously indefinite legacy manual
    /// setting is converted to one real morning on the first explicit edit.
    pub(crate) fn set_schedule_enabled(&mut self, on: bool) -> Result<bool, NightClockUnavailable> {
        let migrating_legacy_manual = self.schedule.manual.is_none() && self.enabled && !self.use_schedule;
        self.set_schedule_enabled_at(on, migrating_legacy_manual.then(NightWallTime::activation).flatten())
    }

    pub(crate) fn set_schedule_enabled_at(&mut self, on: bool, activation: Option<(NightWallTime, i64)>) -> Result<bool, NightClockUnavailable> {
        if self.schedule_enabled() == on { return Ok(false); }
        if self.schedule.manual.is_none() {
            let next = if self.enabled && !self.use_schedule {
                ManualNight::from_activation(activation).ok_or(NightClockUnavailable)?
            } else {
                ManualNight::Automatic
            };
            self.schedule.manual = Some(next);
        }
        self.enabled = on;
        self.use_schedule = on;
        Ok(true)
    }

    pub(crate) fn requires_wall_clock(&self) -> bool {
        self.schedule_enabled() || self.schedule.manual.is_some_and(|m| m.timed() && !m.retired())
    }

    /// No clock is not evidence that a timed override or schedule is off.
    pub(crate) fn configured_state_at(&self, sample: Option<NightWallTime>) -> Option<bool> {
        if self.requires_wall_clock() && sample.is_none() {
            None
        } else {
            Some(self.configured_active_at(sample))
        }
    }

    /// Evaluate the persisted interval together with process-local expiry
    /// proof. A restart normally uses the persisted deadline alone; a clock
    /// rollback after observed expiry cannot revive this process's old lease.
    /// The independently stored daily window still follows civil time.
    pub(crate) fn configured_active_at(&self, sample: Option<NightWallTime>) -> bool {
        let local = sample.filter(|s| s.valid());
        let Some(manual) = self.schedule.manual else {
            return self.legacy_active(local.map(|s| s.minute));
        };
        manual.active_at(local) || self.schedule_enabled()
            && local.is_some_and(|s| self.schedule.is_active_at(s.minute))
    }

    fn legacy_active(&self, local_minute: Option<u16>) -> bool {
        self.enabled && (!self.use_schedule || local_minute.is_some_and(|minute| {
            minute < MINUTES_PER_DAY && self.schedule.is_active_at(minute)
        }))
    }

    /// With an absolute override, HH:MM alone cannot establish its day.
    pub(crate) fn configured_active(&self, local_minute: Option<u16>) -> bool {
        if self.schedule.manual.is_some() { self.configured_active_at(NightWallTime::now()) }
        else { self.legacy_active(local_minute) }
    }

    /// Returns the color temperature clamped to `2700..=6500 K`.
    pub(crate) const fn clamped_kelvin(&self) -> u16 {
        clamp_color_temp_kelvin(self.color_temp_kelvin)
    }

    /// Evaluates Night Mode at `minute_of_day` (`0..1440`) and `is_hdr_active`.
    pub(crate) fn evaluate(&self, minute_of_day: u16, is_hdr_active: bool) -> NightModeEvaluation {
        // Settings samples the wall clock on wake. QAM may still carry its
        // pre-suspend HH:MM: don't replay that value on the next frame.
        #[cfg(all(target_os="linux",target_arch="aarch64",not(test)))]
        let minute_of_day=if self.schedule.manual.is_none() && self.enabled && self.use_schedule {
            thread_local! {static CLOCK: std::cell::RefCell<night_clock::Resume> = Default::default();}
            let epoch=crate::odin_resume::recovery::global_wake_epoch();
            let fresh=CLOCK.with(|c|c.borrow_mut().minute(epoch,minute_of_day,||{
                let (hm,_)=super::local_clock_hm();
                super::parse_hm_to_minute_of_day(&hm)
            }));
            let Some(minute)=fresh else {return NightModeEvaluation{status:NightModeStatus::ScheduledInactive,notice:None};};
            minute
        } else {minute_of_day};
        self.evaluate_with_output(
            minute_of_day, is_hdr_active, crate::bigpicture::color_pass::live_output_hdr_active(),
        )
    }

    // The launch environment may not reflect a compositor HDR transition.
    // Read the confirmed output state too; never rewrite the user's SDR schedule.
    fn evaluate_with_output(
        &self, minute_of_day: u16, requested_hdr: bool, live_hdr: bool,
    ) -> NightModeEvaluation {
        if self.schedule.manual.is_some() {
            return self.evaluate_at(NightWallTime::now(), requested_hdr, live_hdr);
        }
        self.evaluation(self.legacy_active(Some(minute_of_day)), requested_hdr, live_hdr)
    }

    pub(crate) fn evaluate_at(&self, sample: Option<NightWallTime>, requested_hdr: bool, live_hdr: bool) -> NightModeEvaluation {
        self.evaluation(self.configured_active_at(sample), requested_hdr, live_hdr)
    }

    fn evaluation(&self, active: bool, requested_hdr: bool, live_hdr: bool) -> NightModeEvaluation {
        if !active {
            let status = if self.schedule_enabled() { NightModeStatus::ScheduledInactive } else { NightModeStatus::Disabled };
            return NightModeEvaluation { status, notice: None };
        }

        if requested_hdr || live_hdr {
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
mod w40_until_morning {
    use super::*;
    const H: i64 = 3600;
    fn at(t: i64, minute: u16) -> NightWallTime { NightWallTime { unix_seconds: t, minute } }
    fn config(scheduled: bool) -> NightModeConfig {
        NightModeConfig { enabled: scheduled, use_schedule: scheduled,
            schedule: NightModeSchedule::from_hm(21, 0, 5, 0), color_temp_kelvin: 3700, advanced: None }
    }

    #[test]
    fn w40_until_morning_expires_over_midnight_and_skipped_wake() {
        let mut c = config(false);
        assert_eq!(c.set_manual_until_morning_at(true, Some((at(22*H, 1320), 30*H))), Ok(true));
        let bytes = serde_json::to_vec(&c).unwrap();
        let reopened: NightModeConfig = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reopened.manual_active_at(None), None);
        assert_eq!(reopened.configured_state_at(None), None);
        assert_eq!(reopened.evaluate_at(Some(at(24*H,0)), false, true).status, NightModeStatus::BypassedForHdr);
        assert_eq!(reopened.evaluate_at(Some(at(24*H,0)), true, false).status, NightModeStatus::BypassedForHdr);
        assert_eq!(reopened.evaluate_at(Some(at(24*H,0)), false, false).status, NightModeStatus::Active);
        for (t, m, on) in [(22*H,1320,true),(24*H,0,true),(30*H-1,359,true),
                           (30*H,360,false),(48*H+H,60,false),(21*H,1260,false)] {
            assert_eq!(reopened.configured_active_at(Some(at(t, m))), on);
            assert_eq!(reopened.manual_active_at(Some(at(t, m))), Some(on));
        }
        assert_eq!(reopened.manual_active_at(None), Some(false));
        assert_eq!(reopened.configured_state_at(None), Some(false));
        assert!(!reopened.configured_active_at(None));
        let rolled_back = at(30*H-600, 350);
        assert_eq!(reopened.manual_active_at(Some(rolled_back)), Some(false));
        assert!(!c.configured_active_at(Some(rolled_back)));
        assert_eq!(reopened.evaluate_at(Some(rolled_back), false, false).status, NightModeStatus::Disabled);
        // Explicit new activation must work even at the same original wall instant.
        assert_eq!(c.set_manual_until_morning_at(true, Some((at(22*H,1320),30*H))), Ok(true));
        assert!(c.configured_active_at(Some(rolled_back)));
        assert!(!reopened.configured_active_at(Some(rolled_back)));
        assert_eq!(reopened.evaluate_at(Some(at(30*H,360)), true, true).status, NightModeStatus::Disabled);
        assert!(!reopened.schedule_enabled());
    }

    #[test]
    fn w40_until_morning_never_replaces_user_schedule_or_rearms_on_wake() {
        let mut c = config(true);
        let before = c.schedule.format_window();
        let set = at(12*H, 720);
        assert_eq!(c.set_manual_until_morning_at(true, Some((set, 30*H))), Ok(true));
        assert_eq!(c.set_manual_until_morning_at(true, Some((at(13*H,780), 31*H))), Ok(false));
        assert!(c.configured_active_at(Some(set)));
        assert!(!c.configured_active_at(Some(at(30*H,360))));
        assert!(c.configured_active_at(Some(at(45*H,1260))));
        assert_eq!(c.manual_active_at(Some(at(45*H,1260))), Some(false));
        assert_eq!(c.set_manual_until_morning_at(false, None), Ok(true));
        assert!(c.configured_active_at(Some(at(45*H,1260))));
        assert_eq!(c.schedule.format_window(), before);
        assert!(c.schedule_enabled());
    }

    #[test]
    fn m29k_legacy_night_expiry_is_shared_by_all_consumers_but_not_daily_plan() {
        let mut c = config(false);
        c.schedule.manual = Some(ManualNight::Until([100*H, 110*H]));
        let remounted = c;
        let rollback = at(109*H, 300);
        assert_eq!(c.manual_active_at(None), None);
        assert!(c.configured_active_at(Some(rollback)));
        // Even a masked output observes expiry rather than reviving on SDR.
        assert_eq!(c.evaluate_at(Some(at(110*H, 360)), true, true).status, NightModeStatus::Disabled);
        assert_eq!(remounted.manual_active_at(Some(rollback)), Some(false));
        assert_eq!(remounted.configured_state_at(None), Some(false));
        assert!(!remounted.configured_active_at(Some(rollback)));
        c.set_schedule_enabled_at(true, None).unwrap();
        assert!(c.configured_active_at(Some(at(109*H, 240))));
        assert_eq!(c.manual_active_at(Some(at(109*H, 240))), Some(false));
        assert_eq!(c.configured_state_at(None), None); // daily plan still needs a clock
        assert_eq!(c.set_manual_until_morning_at(true, Some((at(100*H, 1320), 110*H))), Ok(true));
        assert!(c.manual_active_at(Some(rollback)).unwrap());
        assert!(!remounted.manual_active_at(Some(rollback)).unwrap());
    }

    #[test]
    fn w40_until_morning_preserves_manual_when_schedule_is_edited() {
        let mut c = config(false);
        assert_eq!(c.set_manual_until_morning_at(true, Some((at(H,60), 6*H))), Ok(true));
        assert_eq!(c.set_schedule_enabled_at(true, None), Ok(true));
        c.schedule = c.schedule.with_start_hour(20).with_end_hour(5);
        assert_eq!(c.manual_active_at(Some(at(2*H,120))), Some(true));
        assert_eq!(c.set_schedule_enabled_at(false, None), Ok(true));
        assert_eq!(c.manual_active_at(Some(at(3*H,180))), Some(true));
        assert!(!c.configured_active_at(Some(at(20*H,1200))));
    }

    #[test]
    fn w40_until_morning_legacy_json_no_eager_write_and_bad_clock_no_edit() {
        let bytes = br#"{"enabled":true,"use_schedule":false,"schedule":{"start_minute":1260,"end_minute":360},"color_temp_kelvin":3400}"#;
        let mut c: NightModeConfig = serde_json::from_slice(bytes).unwrap();
        assert_eq!(serde_json::to_value(c).unwrap(), serde_json::from_slice::<serde_json::Value>(bytes).unwrap());
        let old = c;
        for bad in [None, Some((at(100,1440),200)), Some((at(100,0),99)),
                    Some((at(100,0),100+MAX_MANUAL_WINDOW+1))] {
            assert_eq!(c.set_manual_until_morning_at(true, bad), Err(NightClockUnavailable));
            assert_eq!(c, old);
        }
        assert!(c.configured_active_at(None));
        assert_eq!(c.set_schedule_enabled_at(true, None), Err(NightClockUnavailable));
        assert_eq!(c, old);
        assert_eq!(c.set_schedule_enabled_at(true, Some((at(H,60),6*H))), Ok(true));
        assert_eq!(c.manual_active_at(Some(at(H,60))), Some(true));
        assert_eq!(c.manual_active_at(Some(at(6*H,360))), Some(false));
    }

    #[test]
    fn w40_until_morning_atomic_readback_merges_schedule_not_another_manual_activation() {
        let base = config(true);
        let mut requested = base;
        assert_eq!(requested.set_manual_until_morning_at(true, Some((at(H,60),6*H))), Ok(true));
        let mut other = base;
        other.schedule = other.schedule.with_start_hour(5).with_end_hour(9);
        let mut raw = serde_json::to_value(other).unwrap();
        raw["future_setting"] = serde_json::json!(42);
        let merged = merge_preference_fields(&base, &requested, &other, &mut raw).unwrap();
        assert_eq!(raw["future_setting"], 42);
        assert_eq!(merged.manual_active_at(Some(at(6*H,360))), Some(false));
        assert!(merged.configured_active_at(Some(at(6*H,360)))); // schedule owns the tint now
        assert!(!merged.configured_active_at(Some(at(9*H,540))));
        assert_eq!(other.set_manual_until_morning_at(true, Some((at(2*H,120),6*H))), Ok(true));
        let mut race = serde_json::to_value(other).unwrap();
        let err = merge_preference_fields(&base, &requested, &other, &mut race).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
    }

    #[test]
    fn w40_until_morning_real_elapsed_deadline_not_24h_or_local_minute_arithmetic() {
        // Synthetic local clocks on opposite sides of a DST change; the UTC
        // delay to the same civil 06:00 is respectively 23 or 25 hours.
        for span in [23*H,25*H] {
            let mut c = config(false);
            assert_eq!(c.set_manual_until_morning_at(true,Some((at(10*H,360),10*H+span))), Ok(true));
            assert_eq!(c.manual_active_at(Some(at(10*H+span-1,359))), Some(true));
            assert_eq!(c.manual_active_at(Some(at(10*H+span,360))), Some(false));
        }
    }
}

// ============================================================================
// Frozen Power Sleep Policy, Runtime Keep-Alive Decision & Zero-DPMS Idle / Battery Guards
// ============================================================================

/// Frozen JSON config filename under `client::store::config_dir()` (Contract 1).
pub(crate) const POWER_SLEEP_POLICY_FILENAME: &str = "power_sleep_policy.json";
/// Current schema version for `power_sleep_policy.json`.
pub(crate) const POWER_SLEEP_POLICY_VERSION: u32 = 1;
/// Upper clamp for sleep / dim timeout minutes (`0` = Never, `1..=240` mins).
pub(crate) const POWER_SLEEP_MAX_MINS: u16 = 240;
/// `egui::Context` temp key bumped by `Settings -> Power` on every save.
pub(crate) const POWER_SLEEP_POLICY_REV_CTX_KEY: &str = "aurora_power_sleep_policy_rev";
/// `egui::Context` temp key publishing live keep-alive status string for `Settings -> Power`.
pub(crate) const SLEEP_INHIBIT_STATUS_CTX_KEY: &str = "aurora_sleep_inhibit_status";
/// Runtime environment override for `inhibit_what` (`idle` or `idle:sleep`).
pub(crate) const KEEPALIVE_INHIBIT_WHAT_ENV: &str = "AURORA_KEEPALIVE_INHIBIT_WHAT";

const MAX_POLICY_FILE_BYTES: u64 = 64 * 1024;
const POLICY_POLL_INTERVAL: Duration = Duration::from_secs(5);
const POLICY_LAST_CONFIRMED_AGE: Duration = Duration::from_secs(15);
const CRITICAL_BATTERY_COUNTDOWN_SECS: u64 = 15;

/// Extensible `systemd-logind` inhibit scope for Aurora's keep-alive lock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum KeepAliveWhat {
    #[default]
    #[serde(rename = "idle:sleep", alias = "idle_and_sleep")]
    IdleAndSleep,
    #[serde(rename = "idle")]
    Idle,
}

impl KeepAliveWhat {
    pub(crate) const fn as_logind_what(self) -> &'static str {
        match self {
            Self::IdleAndSleep => "idle:sleep",
            Self::Idle => "idle",
        }
    }

    pub(crate) fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "idle:sleep" | "idle_and_sleep" => Some(Self::IdleAndSleep),
            "idle" => Some(Self::Idle),
            _ => None,
        }
    }

    pub(crate) fn from_env_override() -> Option<Self> {
        std::env::var(KEEPALIVE_INHIBIT_WHAT_ENV)
            .ok()
            .as_deref()
            .and_then(Self::parse_str)
    }
}

fn default_policy_version() -> u32 {
    POWER_SLEEP_POLICY_VERSION
}

fn default_true() -> bool {
    true
}

fn default_battery_sleep_mins() -> u16 {
    15
}

fn default_battery_dim_mins() -> u16 {
    5
}

/// Frozen `power_sleep_policy.json` schema shared between `Settings -> Power` and runtime keep-alive.
/// `0` means `"Never sleep"` / `"Never dim"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct PowerSleepPolicy {
    #[serde(default = "default_policy_version")]
    pub version: u32,
    pub ac_sleep_mins: u16,
    #[serde(default = "default_battery_sleep_mins")]
    pub battery_sleep_mins: u16,
    pub ac_dim_mins: u16,
    #[serde(default = "default_battery_dim_mins")]
    pub battery_dim_mins: u16,
    #[serde(default = "default_true")]
    pub inhibit_during_activity: bool,
    #[serde(default, deserialize_with = "read_keepalive_scope")]
    pub inhibit_what: KeepAliveWhat,
}

// Old settings used a string and normalized unknown values to the default.
fn read_keepalive_scope<'de, D: serde::Deserializer<'de>>(d: D) -> Result<KeepAliveWhat, D::Error> {
    Ok(KeepAliveWhat::parse_str(&String::deserialize(d)?).unwrap_or_default())
}

/// Atomic owner-private config write shared by the power and game display settings.
pub(crate) fn save_json_atomic_private(path: &Path, json: &str) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind, Write};
    use std::sync::atomic::{AtomicU64, Ordering};
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    if let Ok(m) = std::fs::symlink_metadata(path) && !m.is_file() {
        return Err(Error::new(ErrorKind::InvalidInput, "config path is not a regular file"));
    }
    if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) { std::fs::create_dir_all(d)?; }
    let tmp = path.with_extension(format!("{}.{}.tmp", std::process::id(), SERIAL.fetch_add(1, Ordering::Relaxed)));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    { use std::os::unix::fs::OpenOptionsExt; opts.mode(0o600); }
    let mut f = opts.open(&tmp)?;
    let result = f.write_all(json.as_bytes()).and_then(|()| f.sync_all());
    drop(f);
    let result = result.and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() { let _ = std::fs::remove_file(tmp); }
    result
}

fn apply_preference_delta(
    expected: &serde_json::Value, desired: &serde_json::Value,
    observed: &serde_json::Value, raw: &mut serde_json::Value,
) -> std::io::Result<()> {
    use serde_json::Value;
    use std::io::{Error, ErrorKind};
    if expected == desired {
        return Ok(());
    }
    if let (Value::Object(before), Value::Object(after), Value::Object(disk)) =
        (expected, desired, observed)
    {
        // The typed schemas retained compatibility defaults on read. Start an
        // omitted parent from those defaults, but preserve unknown raw siblings.
        if !raw.is_object() { *raw = observed.clone(); }
        let stored = raw.as_object_mut().ok_or_else(|| Error::other("preference is not an object"))?;
        let keys: std::collections::BTreeSet<_> = before.keys().chain(after.keys()).collect();
        for key in keys {
            let previous = before.get(key);
            let next = after.get(key);
            if previous == next { continue; }
            match (previous, next, disk.get(key)) {
                (Some(old), Some(new), Some(now)) => {
                    let slot = stored.entry(key.clone()).or_insert_with(|| now.clone());
                    apply_preference_delta(old, new, now, slot)?;
                }
                (None, Some(new), now) if now.is_none() || now == next => {
                    stored.insert(key.clone(), new.clone());
                }
                (Some(old), None, now) if now.is_none() || now == Some(old) => {
                    stored.remove(key);
                }
                _ => return Err(Error::new(ErrorKind::WouldBlock, "preference field changed")),
            }
        }
    } else if observed == expected || observed == desired {
        *raw = desired.clone();
    } else {
        return Err(Error::new(ErrorKind::WouldBlock, "preference field changed"));
    }
    Ok(())
}

pub(crate) fn merge_preference_fields<T>(
    expected: &T, desired: &T, observed: &T, raw: &mut serde_json::Value,
) -> std::io::Result<T>
where T: serde::Serialize + serde::de::DeserializeOwned {
    let invalid = |error| std::io::Error::new(std::io::ErrorKind::InvalidData, error);
    apply_preference_delta(
        &serde_json::to_value(expected).map_err(invalid)?,
        &serde_json::to_value(desired).map_err(invalid)?,
        &serde_json::to_value(observed).map_err(invalid)?, raw,
    )?;
    serde_json::from_value(raw.clone()).map_err(invalid)
}

const PREFERENCE_FILE_LIMIT: u64 = 64 * 1024;

// Only for the leaf below the already validated and held native QA parent.
// Pin the leaf before reading: metadata on a path plus a later regular open
// would otherwise allow a symlink replacement (or an unexpected FIFO).
fn read_qa_accessibility_bytes(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    #[cfg(target_os = "linux")]
    {
        use std::{fs, io::{Error, ErrorKind, Read},
            os::{fd::AsRawFd, unix::fs::{MetadataExt, OpenOptionsExt}}};
        let pinned = match fs::OpenOptions::new().read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW).open(path)
        {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        let meta = pinned.metadata()?;
        // SAFETY: geteuid takes no arguments and has no error return.
        let uid = unsafe { libc::geteuid() };
        if !meta.is_file() || meta.nlink() != 1 || meta.uid() != uid
            || meta.mode() & 0o7777 != 0o600 || meta.len() > PREFERENCE_FILE_LIMIT
        {
            return Err(Error::new(ErrorKind::InvalidData, "invalid private accessibility file"));
        }
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        fs::File::open(format!("/proc/self/fd/{}", pinned.as_raw_fd()))?
            .take(PREFERENCE_FILE_LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > PREFERENCE_FILE_LIMIT {
            return Err(Error::new(ErrorKind::InvalidData, "private accessibility file exceeds limit"));
        }
        Ok(Some(bytes))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// Merge an explicit edit with the latest owner-private file, preserving
/// fields outside the edit and refusing conflicting newer values. The byte
/// comparison detects changes up to replacement; it is not a cross-process lock.
pub(crate) fn persist_preference_fields<T>(
    path: &Path, expected: &T, desired: &T, defaults: T,
) -> std::io::Result<T>
where T: serde::Serialize + serde::de::DeserializeOwned + PartialEq {
    persist_preference_fields_at(path, expected, desired, defaults, false, || true)
}

pub(crate) fn persist_preference_fields_checked<T>(
    path: &Path, expected: &T, desired: &T, defaults: T, current: impl Fn() -> bool,
) -> std::io::Result<T>
where T: serde::Serialize + serde::de::DeserializeOwned + PartialEq {
    persist_preference_fields_at(path, expected, desired, defaults, false, current)
}

fn persist_preference_fields_at<T>(
    path: &Path, expected: &T, desired: &T, defaults: T, qa: bool, current: impl Fn() -> bool,
) -> std::io::Result<T>
where T: serde::Serialize + serde::de::DeserializeOwned + PartialEq {
    use std::io::{Error, ErrorKind, Read};
    static GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());
    const LIMIT: u64 = PREFERENCE_FILE_LIMIT;
    let _lock = GUARD.lock().map_err(|_| Error::other("preference store unavailable"))?;
    if !current() { return Err(ErrorKind::WouldBlock.into()); }
    let read = || -> std::io::Result<Option<Vec<u8>>> {
        if qa { return read_qa_accessibility_bytes(path); }
        let meta = match std::fs::symlink_metadata(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        if !meta.is_file() || meta.len() > LIMIT {
            return Err(Error::new(ErrorKind::InvalidData, "invalid preference file"));
        }
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        std::fs::File::open(path)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            return Err(Error::new(ErrorKind::InvalidData, "preference file exceeds limit"));
        }
        Ok(Some(bytes))
    };
    let invalid = |error| Error::new(ErrorKind::InvalidData, error);
    let revision = read()?;
    let (observed, mut raw): (T, serde_json::Value) = if let Some(bytes) = &revision {
        let raw: serde_json::Value = serde_json::from_slice(bytes).map_err(invalid)?;
        if !raw.is_object() { return Err(Error::new(ErrorKind::InvalidData, "invalid preference document")); }
        (serde_json::from_value(raw.clone()).map_err(invalid)?, raw)
    } else {
        let raw = serde_json::to_value(&defaults).map_err(invalid)?;
        (defaults, raw)
    };
    let merged = merge_preference_fields(expected, desired, &observed, &mut raw)?;
    if !current() { return Err(ErrorKind::WouldBlock.into()); }
    if merged == observed { return Ok(observed); }
    let next = serde_json::to_string_pretty(&raw).map_err(invalid)?;
    if next.len() as u64 > LIMIT || read()? != revision || !current() {
        return Err(Error::new(ErrorKind::WouldBlock, "preference revision changed"));
    }
    save_json_atomic_private(path, &next)?;
    if read()?.as_deref() != Some(next.as_bytes()) {
        return Err(Error::new(ErrorKind::WouldBlock, "preference readback differed"));
    }
    Ok(merged)
}

#[test]
fn w15_preference_delta_preserves_siblings_and_rejects_stale_touch() {
    use serde_json::json;
    let before = json!({"night":{"enabled":false,"kelvin":3500},"text":100});
    let after = json!({"night":{"enabled":true,"kelvin":3500},"text":100});
    let disk = json!({"night":{"enabled":false,"kelvin":4700},"text":130});
    let mut raw = json!({"night":{"enabled":false,"kelvin":4700,"future":7},"text":130,"external":4});
    apply_preference_delta(&before, &after, &disk, &mut raw).unwrap();
    assert_eq!(raw, json!({"night":{"enabled":true,"kelvin":4700,"future":7},"text":130,"external":4}));
    let conflict = json!({"night":{"enabled":false,"kelvin":6500},"text":100});
    assert!(apply_preference_delta(&before, &conflict, &disk, &mut raw).is_err());
}

impl Default for PowerSleepPolicy {
    fn default() -> Self {
        Self {
            version: POWER_SLEEP_POLICY_VERSION,
            ac_sleep_mins: 0,
            battery_sleep_mins: default_battery_sleep_mins(),
            ac_dim_mins: 0,
            battery_dim_mins: default_battery_dim_mins(),
            inhibit_during_activity: true,
            inhibit_what: KeepAliveWhat::IdleAndSleep,
        }
    }
}

impl PowerSleepPolicy {
    const fn clamp_mins(v: u16) -> u16 {
        if v > POWER_SLEEP_MAX_MINS {
            POWER_SLEEP_MAX_MINS
        } else {
            v
        }
    }

    pub(crate) const fn sanitized(self) -> Self {
        Self {
            version: if self.version == 0 {
                POWER_SLEEP_POLICY_VERSION
            } else {
                self.version
            },
            ac_sleep_mins: Self::clamp_mins(self.ac_sleep_mins),
            battery_sleep_mins: Self::clamp_mins(self.battery_sleep_mins),
            ac_dim_mins: Self::clamp_mins(self.ac_dim_mins),
            battery_dim_mins: Self::clamp_mins(self.battery_dim_mins),
            inhibit_during_activity: self.inhibit_during_activity,
            inhibit_what: self.inhibit_what,
        }
    }

    pub(crate) fn effective_what(self) -> KeepAliveWhat {
        KeepAliveWhat::from_env_override().unwrap_or(self.inhibit_what)
    }

    pub(crate) const fn sleep_mins_for(self, on_ac: bool) -> u16 {
        if on_ac {
            self.ac_sleep_mins
        } else {
            self.battery_sleep_mins
        }
    }

    pub(crate) const fn dim_mins_for(self, on_ac: bool) -> u16 {
        if on_ac {
            self.ac_dim_mins
        } else {
            self.battery_dim_mins
        }
    }

    pub(crate) fn default_path() -> PathBuf {
        client::store::config_dir().join(POWER_SLEEP_POLICY_FILENAME)
    }

    pub(crate) fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        let json = serde_json::to_string_pretty(&self.sanitized())
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        save_json_atomic_private(path, &json)
    }

    /// Only a proven missing file implies factory defaults. Settings and
    /// runtime use the same bounded reader for valid and unknown evidence.
    pub(crate) fn read_preference(path: &Path) -> std::io::Result<Option<Self>> {
        use std::io::{Error, ErrorKind, Read};
        let before = match std::fs::symlink_metadata(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        let invalid = || Error::new(ErrorKind::InvalidData, "invalid sleep preference file");
        if !regular_policy_file(&before) { return Err(invalid()); }
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x00200000;
            opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let mut file = opts.open(path)?;
        let opened = file.metadata()?;
        if !same_policy_file(&before, &opened) { return Err(invalid()); }
        let mut bytes = Vec::new();
        (&mut file).take(MAX_POLICY_FILE_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_POLICY_FILE_BYTES
            || !same_policy_file(&opened, &file.metadata()?)
            || !same_policy_file(&opened, &std::fs::symlink_metadata(path)?)
        { return Err(invalid()); }
        let json: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| Error::new(ErrorKind::InvalidData, e))?;
        if !json.is_object() { return Err(invalid()); }
        serde_json::from_value::<Self>(json)
            .map(|policy| Some(policy.sanitized()))
            .map_err(|e| Error::new(ErrorKind::InvalidData, e))
    }

    fn without_idle_timers(self) -> Self {
        Self { ac_sleep_mins: 0, battery_sleep_mins: 0, ac_dim_mins: 0, battery_dim_mins: 0, ..self }
    }
}

fn regular_policy_file(m: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 { return false; }
    }
    m.is_file() && m.len() <= MAX_POLICY_FILE_BYTES
}

fn same_policy_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    if !regular_policy_file(a) || !regular_policy_file(b)
        || a.len() != b.len() || a.modified().ok() != b.modified().ok()
    { return false; }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (a.dev(), a.ino(), a.ctime(), a.ctime_nsec()) != (b.dev(), b.ino(), b.ctime(), b.ctime_nsec()) {
            return false;
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if a.creation_time() != b.creation_time() { return false; }
    }
    true
}

#[derive(Clone, Copy, Debug)]
enum PowerSleepEvidence {
    Missing,
    Confirmed(PowerSleepPolicy, Instant),
    Unknown(Option<(PowerSleepPolicy, Instant)>),
}

impl PowerSleepEvidence {
    fn update(self, observed: std::io::Result<Option<PowerSleepPolicy>>, now: Instant) -> Self {
        match observed {
            Ok(None) => Self::Missing,
            Ok(Some(policy)) => Self::Confirmed(policy, now),
            Err(_) => Self::Unknown(match self {
                Self::Missing => None,
                Self::Confirmed(policy, sampled) => Some((policy, sampled)),
                Self::Unknown(prior) => prior,
            }),
        }
    }

    fn effective_policy(self, now: Instant) -> PowerSleepPolicy {
        match self {
            Self::Missing => PowerSleepPolicy::default(),
            Self::Confirmed(policy, _) => policy,
            Self::Unknown(Some((policy, sampled)))
                if now.saturating_duration_since(sampled) < POLICY_LAST_CONFIRMED_AGE => policy,
            // There is no finite timer authority after a prolonged evidence
            // loss. Engine manual/critical-battery decisions remain independent.
            Self::Unknown(prior) => prior.map_or_else(PowerSleepPolicy::default, |(p, _)| p)
                .without_idle_timers(),
        }
    }
}

/// Bounded, revision-aware content refresh. Metadata alone cannot detect a
/// replacement that intentionally retained the old length and timestamp.
#[derive(Clone, Debug)]
pub(crate) struct PowerSleepPolicyCache {
    path: PathBuf,
    last_checked: Option<Instant>,
    last_rev: u64,
    evidence: PowerSleepEvidence,
}

impl Default for PowerSleepPolicyCache {
    fn default() -> Self {
        Self::new(PowerSleepPolicy::default_path())
    }
}

impl PowerSleepPolicyCache {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path, last_checked: None, last_rev: 0, evidence: PowerSleepEvidence::Unknown(None) }
    }

    pub(crate) fn get_or_reload(&mut self, now: Instant, ctx_rev: u64, force: bool) -> PowerSleepPolicy {
        self.get_or_reload_with(now, ctx_rev, force, PowerSleepPolicy::read_preference)
    }

    fn get_or_reload_with(&mut self, now: Instant, ctx_rev: u64, force: bool,
        read: impl FnOnce(&Path) -> std::io::Result<Option<PowerSleepPolicy>>) -> PowerSleepPolicy {
        if force || ctx_rev != self.last_rev
            || self.last_checked.is_none_or(|at| now.saturating_duration_since(at) >= POLICY_POLL_INTERVAL)
        {
            self.last_rev = ctx_rev;
            self.last_checked = Some(now);
            self.evidence = self.evidence.update(read(&self.path), now);
        }
        self.evidence.effective_policy(now)
    }
}

/// Live inputs to [`evaluate_keepalive`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct KeepAliveInput {
    pub on_ac: bool,
    pub active_download: bool,
    pub active_game: bool,
    pub idle_secs: u64,
    pub manual_sleep_releasing: bool,
}

/// Primary reason why Aurora is holding (or releasing) its runtime sleep inhibitor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeepAliveReason {
    ActiveGame,
    ActiveDownload,
    PolicyNeverSleep,
    PolicyGraceWindow,
    Inactive,
}

/// Evaluated runtime keep-alive decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct KeepAliveDecision {
    pub active: bool,
    pub what: KeepAliveWhat,
    pub reason: KeepAliveReason,
}

impl KeepAliveDecision {
    pub(crate) fn logind_why(self) -> &'static str {
        match self.reason {
            KeepAliveReason::ActiveGame => t!("Game running in Aurora"),
            KeepAliveReason::ActiveDownload => t!("Download or install active in Aurora"),
            KeepAliveReason::PolicyNeverSleep => t!("Aurora power policy set to Never sleep"),
            KeepAliveReason::PolicyGraceWindow => t!("Aurora idle sleep timer active"),
            KeepAliveReason::Inactive => t!("Idle"),
        }
    }

    pub(crate) fn status_summary(self, on_ac: bool) -> String {
        let power_src = if on_ac { t!("AC") } else { t!("Battery") };
        let what = self.what.as_logind_what();
        match self.reason {
            KeepAliveReason::ActiveGame => t!("Game running · requested {what}", what = what),
            KeepAliveReason::ActiveDownload => t!("Download active · requested {what}", what = what),
            KeepAliveReason::PolicyNeverSleep => {
                t!("{power_src}: Never sleep · requested {what}", power_src = power_src, what = what)
            }
            KeepAliveReason::PolicyGraceWindow => {
                t!("{power_src}: timer active · requested {what}", power_src = power_src, what = what)
            }
            KeepAliveReason::Inactive => t!("Inactive · {power_src} sleep allowed", power_src = power_src),
        }
    }
}

/// Pure decision matrix determining whether Aurora should hold its runtime
/// keep-alive inhibitor (`idle:sleep` or `idle`, `block`).
pub(crate) fn evaluate_keepalive(
    policy: PowerSleepPolicy,
    input: KeepAliveInput,
) -> KeepAliveDecision {
    let policy = policy.sanitized();
    let what = policy.effective_what();
    if input.manual_sleep_releasing {
        return KeepAliveDecision {
            active: false,
            what,
            reason: KeepAliveReason::Inactive,
        };
    }
    if policy.inhibit_during_activity && input.active_game {
        return KeepAliveDecision {
            active: true,
            what,
            reason: KeepAliveReason::ActiveGame,
        };
    }
    if policy.inhibit_during_activity && input.active_download {
        return KeepAliveDecision {
            active: true,
            what,
            reason: KeepAliveReason::ActiveDownload,
        };
    }
    let sleep_mins = policy.sleep_mins_for(input.on_ac);
    if sleep_mins == 0 {
        return KeepAliveDecision {
            active: true,
            what,
            reason: KeepAliveReason::PolicyNeverSleep,
        };
    }
    let timeout_secs = u64::from(sleep_mins).saturating_mul(60);
    if input.idle_secs < timeout_secs {
        KeepAliveDecision {
            active: true,
            what,
            reason: KeepAliveReason::PolicyGraceWindow,
        }
    } else {
        KeepAliveDecision {
            active: false,
            what,
            reason: KeepAliveReason::Inactive,
        }
    }
}

/// Action emitted by [`IdlePowerState::tick`] (strictly zero-DPMS: dim uses
/// `logind SetBrightness` >= [`safe_min_visible_floor`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IdlePowerAction {
    None,
    DimBacklight { target_raw: u32 },
    RestoreBacklight { target_raw: u32 },
    TriggerAutoSleep,
}

/// Time in which a newly requested dim can first be corroborated by the
/// periodic backlight observation. This is not a dim or sleep timer.
const IDLE_DIM_READBACK_WINDOW: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug)]
struct IdleDimRound {
    previous_raw: u32,
    target_raw: u32,
    max_raw: u32,
    requested_at: Instant,
    confirmed: bool,
}

#[derive(Clone, Copy, Debug)]
enum IdleDimState {
    Ready,
    Requested(IdleDimRound),
    // A different level or range belongs to the user/provider, not this dim.
    // A new input/wake re-arms dimming without treating it as a restoration.
    Overridden,
}

/// Portable zero-DPMS idle dim & auto-sleep state machine driven by input activity.
#[derive(Clone, Copy, Debug)]
pub(crate) struct IdlePowerState {
    last_activity: Instant,
    dim: IdleDimState,
    // Source and effective (sanitized) minutes that actually fired this idle interval.
    sleep_triggered: Option<(bool, u16)>,
    // The portable fallback cannot revive a cold intent after losing its source.
    pending_source_lost: bool,
}

impl IdlePowerState {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            last_activity: now,
            dim: IdleDimState::Ready,
            sleep_triggered: None,
            pending_source_lost: false,
        }
    }

    pub(crate) fn idle_secs(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.last_activity).as_secs()
    }

    /// Record input immediately. The input callback has no raw brightness/range
    /// observation; only the policy tick can safely emit a restoration.
    pub(crate) fn on_user_activity(&mut self, now: Instant) -> IdlePowerAction {
        self.last_activity = now;
        self.sleep_triggered = None;
        self.pending_source_lost = false;
        if matches!(self.dim, IdleDimState::Overridden) {
            self.dim = IdleDimState::Ready;
        }
        IdlePowerAction::None
    }

    /// Reset idle timer after system wake so a freshly woken device never immediately re-sleeps.
    pub(crate) fn on_wake(&mut self, now: Instant) {
        self.last_activity = now;
        self.dim = IdleDimState::Ready;
        self.sleep_triggered = None;
        self.pending_source_lost = false;
    }

    pub(crate) fn allows_sleep_source(&mut self, source: Option<bool>, portable_hot: bool) -> bool {
        if source.is_some() {
            self.pending_source_lost = false;
            true
        } else {
            portable_hot && !self.pending_source_lost
        }
    }

    fn due_sleep_window(
        &self, now: Instant, policy: PowerSleepPolicy, source: Option<bool>, inhibited: bool,
    ) -> Option<(bool, u16)> {
        let ac = source?;
        let mins = policy.sanitized().sleep_mins_for(ac);
        (!inhibited && mins != 0 && self.idle_secs(now) >= u64::from(mins) * 60)
            .then_some((ac, mins))
    }

    /// Only an outstanding cold-probe intent may release its unspent one-shot.
    /// Do not reset the idle clock for a settings/source change or touch the dim round.
    pub(crate) fn retain_pending_sleep(
        &mut self, now: Instant, policy: PowerSleepPolicy, source: Option<bool>, inhibited: bool,
    ) -> bool {
        if self.sleep_triggered.is_some()
            && self.sleep_triggered == self.due_sleep_window(now, policy, source, inhibited)
        {
            return true;
        }
        if inhibited {
            self.on_user_activity(now);
        } else {
            self.sleep_triggered = None;
        }
        self.pending_source_lost |= source.is_none();
        false
    }

    /// Evaluate idle dim and auto-sleep timers. Never emits DPMS toggles;
    /// `DimBacklight` always clamps `target_raw >= safe_min_visible_floor(max_brightness)`.
    pub(crate) fn tick(
        &mut self,
        now: Instant,
        policy: PowerSleepPolicy,
        source: impl Into<Option<bool>>,
        activity_inhibited: bool,
        current_raw_brightness: Option<u32>,
        max_brightness: u32,
    ) -> IdlePowerAction {
        let source = source.into();
        let policy = policy.sanitized();
        if activity_inhibited {
            self.on_user_activity(now);
        }
        if self.sleep_triggered.is_some() {
            return IdlePowerAction::None;
        }
        let idle_secs = self.idle_secs(now);
        if let Some(window) = self.due_sleep_window(now, policy, source, activity_inhibited) {
            self.sleep_triggered = Some(window);
            return IdlePowerAction::TriggerAutoSleep;
        }

        let dim_due = source.map(|ac| {
            let mins = policy.dim_mins_for(ac);
            !activity_inhibited && mins > 0 && idle_secs >= u64::from(mins) * 60
        });

        if let IdleDimState::Requested(mut round) = self.dim {
            if (max_brightness != 0 && max_brightness != round.max_raw)
                || (!round.confirmed
                    && now.saturating_duration_since(round.requested_at) > IDLE_DIM_READBACK_WINDOW)
            {
                self.dim = IdleDimState::Overridden;
                return IdlePowerAction::None;
            }

            match current_raw_brightness {
                Some(raw) if max_brightness == round.max_raw && raw == round.target_raw => {
                    // Losing source evidence alone neither starts nor undoes a dim.
                    // Real input after this request can still restore a matched level.
                    if dim_due == Some(false)
                        || (dim_due.is_none() && self.last_activity >= round.requested_at)
                    {
                        // Consume before dispatch: repeated observations of the
                        // target may arrive while the restore is in flight.
                        self.dim = IdleDimState::Ready;
                        return IdlePowerAction::RestoreBacklight {
                            target_raw: round.previous_raw,
                        };
                    }
                    round.confirmed = true;
                    self.dim = IdleDimState::Requested(round);
                }
                Some(raw)
                    if !round.confirmed
                        && max_brightness == round.max_raw
                        && raw == round.previous_raw =>
                {
                    // The asynchronous dim may not have landed yet.
                }
                // A failed read cannot qualify a restore. A subsequent fresh
                // match can still qualify, unless the original request expired.
                None => {}
                Some(_) => self.dim = IdleDimState::Overridden,
            }
            return IdlePowerAction::None;
        }

        if dim_due == Some(true) && matches!(self.dim, IdleDimState::Ready) && max_brightness > 0 {
            let floor = safe_min_visible_floor(max_brightness);
            if let Some(cur) = current_raw_brightness
                && cur > floor
                && cur <= max_brightness
            {
                self.dim = IdleDimState::Requested(IdleDimRound {
                    previous_raw: cur,
                    target_raw: floor,
                    max_raw: max_brightness,
                    requested_at: now,
                    confirmed: false,
                });
                return IdlePowerAction::DimBacklight { target_raw: floor };
            }
        }
        IdlePowerAction::None
    }
}

/// Discharging low-battery toast tiers (15% / 10% / 5%).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum BatteryAlertLevel {
    Low15,
    VeryLow10,
    Critical5,
}

/// Actions emitted by [`BatteryGuard::update`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BatteryAlertAction {
    None,
    Toast(BatteryAlertLevel),
    StartCriticalCountdown { secs_remaining: u8 },
    CancelCriticalCountdown,
    TriggerCriticalSleep,
}

/// Hysteresis low-battery alert & 15-second cancellable critical-battery sleep guard.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct BatteryGuard {
    notified_15: bool,
    notified_10: bool,
    notified_5: bool,
    countdown_started_at: Option<Instant>,
    cancelled_this_discharge: bool,
    triggered_this_discharge: bool,
}

impl BatteryGuard {
    /// A completed critical countdown is not an idle timeout. Keep its own
    /// discharge/level authority until dispatch; an unknown sample is not evidence.
    pub(crate) fn permits_pending_sleep(&self, percent: Option<u8>, discharging: Option<bool>) -> bool {
        self.triggered_this_discharge && !self.cancelled_this_discharge
            && discharging == Some(true) && matches!(percent, Some(0..=5))
    }

    /// Cancel an active critical-battery sleep countdown for the current discharge cycle.
    pub(crate) fn cancel_countdown(&mut self) -> bool {
        if self.countdown_started_at.take().is_some() {
            self.cancelled_this_discharge = true;
            true
        } else {
            false
        }
    }

    pub(crate) fn countdown_remaining_secs(&self, now: Instant) -> Option<u8> {
        let started = self.countdown_started_at?;
        let elapsed = now.saturating_duration_since(started).as_secs();
        Some(CRITICAL_BATTERY_COUNTDOWN_SECS.saturating_sub(elapsed) as u8)
    }

    fn withdraw_countdown(&mut self) -> BatteryAlertAction {
        if self.countdown_started_at.take().is_some() {
            BatteryAlertAction::CancelCriticalCountdown
        } else {
            BatteryAlertAction::None
        }
    }

    /// Evaluate battery percentage & discharging status with hysteresis.
    pub(crate) fn update(
        &mut self,
        now: Instant,
        percent: Option<u8>,
        discharging: bool,
    ) -> BatteryAlertAction {
        let Some(pct) = percent else {
            // An unknown sample revokes the active countdown, but it cannot
            // prove a new discharge cycle or clear a manual cancel/sleep latch.
            return self.withdraw_countdown();
        };
        if !discharging {
            self.notified_15 = false;
            self.notified_10 = false;
            self.notified_5 = false;
            self.cancelled_this_discharge = false;
            self.triggered_this_discharge = false;
            return self.withdraw_countdown();
        }
        // Hysteresis reset if fuel gauge rebounds above threshold + 5%.
        if pct >= 20 {
            self.notified_15 = false;
        }
        if pct >= 15 {
            self.notified_10 = false;
        }
        if pct >= 10 {
            self.notified_5 = false;
            self.cancelled_this_discharge = false;
            self.triggered_this_discharge = false;
        }

        // Countdown eligibility ends at 5%. The 10% hysteresis threshold
        // still controls toast and per-discharge latches, not the deadline.
        if pct > 5 && self.countdown_started_at.is_some() {
            return self.withdraw_countdown();
        }

        if pct <= 5 {
            if !self.notified_5 {
                self.notified_5 = true;
                self.notified_10 = true;
                self.notified_15 = true;
                return BatteryAlertAction::Toast(BatteryAlertLevel::Critical5);
            }
            if !self.cancelled_this_discharge && !self.triggered_this_discharge {
                if let Some(started) = self.countdown_started_at {
                    if now.saturating_duration_since(started).as_secs()
                        >= CRITICAL_BATTERY_COUNTDOWN_SECS
                    {
                        self.countdown_started_at = None;
                        self.triggered_this_discharge = true;
                        return BatteryAlertAction::TriggerCriticalSleep;
                    }
                } else {
                    self.countdown_started_at = Some(now);
                    return BatteryAlertAction::StartCriticalCountdown {
                        secs_remaining: CRITICAL_BATTERY_COUNTDOWN_SECS as u8,
                    };
                }
            }
            return BatteryAlertAction::None;
        }
        if pct <= 10 && !self.notified_10 {
            self.notified_10 = true;
            self.notified_15 = true;
            return BatteryAlertAction::Toast(BatteryAlertLevel::VeryLow10);
        }
        if pct <= 15 && !self.notified_15 {
            self.notified_15 = true;
            return BatteryAlertAction::Toast(BatteryAlertLevel::Low15);
        }
        BatteryAlertAction::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_idle_source_waits_without_resetting_the_clock_or_undoing_a_dim() {
        let t = Instant::now();
        let due = t + Duration::from_secs(300);
        for (ac_dim_mins, battery_dim_mins, active_source) in [(0, 5, false), (5, 0, true)] {
            let policy = PowerSleepPolicy {
                ac_dim_mins, battery_dim_mins, ac_sleep_mins: 0, battery_sleep_mins: 0,
                ..PowerSleepPolicy::default()
            };
            let mut idle = IdlePowerState::new(t);
            let none = IdlePowerAction::None;
            assert_eq!(idle.tick(due, policy, None, false, Some(500), 1000), none);
            assert_eq!(idle.idle_secs(due), 300);
            assert_eq!(idle.tick(due, policy, !active_source, false, Some(500), 1000), none);
            assert_eq!(idle.tick(due, policy, active_source, false, Some(500), 1000),
                IdlePowerAction::DimBacklight { target_raw: 10 });
            assert_eq!(idle.tick(due, policy, None, false, Some(10), 1000), none);
            assert_eq!(idle.tick(due, policy, active_source, false, Some(10), 1000), none);
            let input = due + Duration::from_secs(1);
            assert_eq!(idle.on_user_activity(input), none);
            assert_eq!(idle.tick(input, policy, None, false, None, 0), none);
            assert_eq!(idle.tick(input, policy, None, false, Some(10), 1000),
                IdlePowerAction::RestoreBacklight { target_raw: 500 });
            assert_eq!(idle.tick(input, policy, None, false, Some(10), 1000), none);
        }
    }

    #[test]
    fn safe_floor_and_anti_blackout_odin3_curve() {
        assert_eq!(safe_min_visible_floor(0), 0);
        assert_eq!(safe_min_visible_floor(ODIN3_MAX_BRIGHTNESS), 41);

        let curve = BacklightCurve::odin3();
        assert_eq!(curve.min_visible(), 41);
        assert_eq!(curve.percent_to_raw(0), 41);
        assert_eq!(curve.raw_to_percent(0), 0);
        assert_eq!(curve.raw_to_percent(1), 1);
        assert_eq!(curve.raw_to_percent(curve.min_visible()), 1);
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
            advanced: None,
        };
        let sdr = cfg.evaluate_with_output(90, false, false);
        assert_eq!(sdr.status, NightModeStatus::Active);
        assert!(!sdr.is_hdr_bypassed());
        assert_eq!(sdr.notice, None);

        let hdr = cfg.evaluate_with_output(90, true, false);
        assert_eq!(cfg.evaluate_with_output(90, false, true), hdr);
        assert_eq!(cfg.evaluate_with_output(90, false, false), sdr);
        assert_eq!(hdr.status, NightModeStatus::BypassedForHdr);
        assert!(hdr.is_hdr_bypassed());
        assert_eq!(hdr.notice, Some(HDR_NIGHT_MODE_BYPASS_NOTICE));

        let outside = cfg.evaluate(12 * 60, true);
        assert_eq!(outside.status, NightModeStatus::ScheduledInactive);
        assert_eq!(outside.notice, None);
    }

    #[test]
    fn w52_night_tint_is_optional_bounded_and_atomically_replaced() {
        let old = NightModeConfig::default();
        let mut raw = serde_json::to_value(old).unwrap();
        assert!(raw.get("advanced").is_none());
        assert_eq!(serde_json::from_value::<NightModeConfig>(raw.clone()).unwrap(), old);
        for bad in [[-1, 50, 0], [61, 90, 0], [0, 49, 0], [0, 101, 0], [0, 50, -101], [0, 50, 101]] {
            assert!(serde_json::from_value::<NightTint>(serde_json::json!(bad)).is_err());
        }
        raw["future"] = serde_json::json!(42);
        let low = NightModeConfig { advanced: Some(NightTint::try_from([0, 50, -100]).unwrap()), ..old };
        let high = NightModeConfig { advanced: Some(NightTint::try_from([60, 100, 100]).unwrap()), ..old };
        assert_eq!(merge_preference_fields(&old, &low, &old, &mut raw).unwrap(), low);
        assert!(merge_preference_fields(&old, &high, &low, &mut raw).is_err());
        assert_eq!(merge_preference_fields(&low, &high, &low, &mut raw).unwrap(), high);
        assert_eq!(merge_preference_fields(&high, &old, &high, &mut raw).unwrap(), old);
        assert!(raw.get("advanced").is_none());
        assert_eq!(raw["future"], 42);
    }

    #[test]
    fn night_mode_config_serde_round_trip() {
        let cfg = NightModeConfig {
            enabled: true,
            use_schedule: true,
            schedule: NightModeSchedule::from_hm(21, 30, 6, 45),
            color_temp_kelvin: 3600,
            advanced: None,
        };
        let json = serde_json::to_string(&cfg).expect("serialize NightModeConfig");
        let decoded: NightModeConfig =
            serde_json::from_str(&json).expect("deserialize NightModeConfig");
        assert_eq!(decoded, cfg);
    }

    #[test]
    fn w53_night_kelvin_and_tint_reset_merge_reopen_consistency() {
        let base = NightModeConfig {
            enabled: true,
            use_schedule: true,
            schedule: NightModeSchedule::from_hm(22, 0, 7, 0),
            color_temp_kelvin: DEFAULT_COLOR_TEMP_KELVIN,
            advanced: None,
        };
        let tint = NightTint::try_from([32, 82, -15]).unwrap();
        let edited = NightModeConfig {
            color_temp_kelvin: 4200,
            advanced: Some(tint),
            ..base
        };
        // Concurrent schedule update merges cleanly with kelvin + tint edit and preserves unknown keys.
        let other = NightModeConfig {
            schedule: base.schedule.with_start_hour(21),
            ..base
        };
        let mut raw = serde_json::to_value(other).unwrap();
        raw["future_night_field"] = serde_json::json!("keep");
        let merged = merge_preference_fields(&base, &edited, &other, &mut raw).unwrap();
        assert_eq!(merged.color_temp_kelvin, 4200);
        assert_eq!(merged.clamped_kelvin(), 4200);
        assert_eq!(merged.advanced, Some(tint));
        assert_eq!(merged.schedule.start_minute(), 21 * 60);
        assert_eq!(raw["future_night_field"], "keep");

        // Stale kelvin edit against a newer disk value is rejected with WouldBlock.
        let stale = NightModeConfig { color_temp_kelvin: 3000, ..base };
        let mut race_raw = raw.clone();
        let err = merge_preference_fields(&base, &stale, &merged, &mut race_raw).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);

        // Reopen round-trip preserves exact kelvin/tint and HDR bypass guard without mutating config.
        let reopened: NightModeConfig = serde_json::from_str(&serde_json::to_string(&merged).unwrap()).unwrap();
        assert_eq!(reopened, merged);
        assert_eq!(reopened.evaluate_with_output(23 * 60, false, true).status, NightModeStatus::BypassedForHdr);
        assert_eq!(reopened.evaluate_with_output(23 * 60, false, false).status, NightModeStatus::Active);

        // Resetting back to default kelvin + no advanced tint removes `advanced` cleanly on disk.
        let reset = NightModeConfig {
            color_temp_kelvin: DEFAULT_COLOR_TEMP_KELVIN,
            advanced: None,
            ..merged
        };
        let after_reset = merge_preference_fields(&merged, &reset, &merged, &mut raw).unwrap();
        assert_eq!(after_reset.color_temp_kelvin, DEFAULT_COLOR_TEMP_KELVIN);
        assert_eq!(after_reset.advanced, None);
        assert!(raw.get("advanced").is_none());
        assert_eq!(raw["future_night_field"], "keep");
    }

    #[test]
    fn w53_idle_policy_cache_unknown_never_invents_finite_timers_and_same_metadata_recovers() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(POWER_SLEEP_POLICY_FILENAME);
        let at = Instant::now();
        let mut cache = PowerSleepPolicyCache::new(path.clone());
        assert_eq!(cache.get_or_reload(at, 0, false), PowerSleepPolicy::default());
        let never = PowerSleepPolicy::default().without_idle_timers();
        never.save_to_path(&path).unwrap();
        assert_eq!(cache.get_or_reload(at, 1, false), never);
        let corrupt = b"not a policy";
        std::fs::write(&path, corrupt).unwrap();
        let observed = cache.get_or_reload(at + POLICY_POLL_INTERVAL, 1, false);
        assert_eq!(observed, never);
        assert!(matches!(cache.evidence, PowerSleepEvidence::Unknown(Some(_))));
        let expired = cache.get_or_reload_with(at + POLICY_LAST_CONFIRMED_AGE, 1, false,
            |_| Err(std::io::ErrorKind::PermissionDenied.into()));
        assert_eq!(expired, never);
        let mut unknown = PowerSleepPolicyCache::new(path.clone());
        assert_eq!(unknown.get_or_reload(at, 0, false), never);

        let stale = br#"{"battery_sleep_mins":0,"battery_dim_mins":0,"ac_sleep_mins":8}"#;
        let replacement = br#"{"battery_sleep_mins":5,"battery_dim_mins":6,"ac_sleep_mins":8}"#;
        std::fs::write(&path, stale).unwrap();
        let read_at = at + POLICY_LAST_CONFIRMED_AGE + POLICY_POLL_INTERVAL;
        assert_eq!(cache.get_or_reload(read_at, 1, false).battery_sleep_mins, 0);
        let old_meta = std::fs::metadata(&path).unwrap();
        let staged = root.path().join("staged");
        std::fs::write(&staged, replacement).unwrap();
        std::fs::File::options().write(true).open(&staged).unwrap()
            .set_modified(old_meta.modified().unwrap()).unwrap();
        std::fs::rename(staged, &path).unwrap();
        let new_meta = std::fs::metadata(&path).unwrap();
        assert_eq!(new_meta.modified().unwrap(), old_meta.modified().unwrap());
        assert_eq!(new_meta.len(), old_meta.len());
        let recovered = cache.get_or_reload(read_at + POLICY_POLL_INTERVAL, 1, false);
        assert_eq!((recovered.ac_sleep_mins, recovered.battery_sleep_mins, recovered.battery_dim_mins), (8, 5, 6));
        assert!(!evaluate_keepalive(expired, KeepAliveInput {
            on_ac: false, active_game: true, manual_sleep_releasing: true,
            ..Default::default()
        }).active);
        let stale_finite = PowerSleepEvidence::Confirmed(recovered, at)
            .update(Err(std::io::ErrorKind::PermissionDenied.into()), at + POLICY_POLL_INTERVAL);
        assert_eq!(stale_finite.effective_policy(at + POLICY_POLL_INTERVAL), recovered);
        assert_eq!(stale_finite.effective_policy(at + POLICY_LAST_CONFIRMED_AGE), recovered.without_idle_timers());
    }

    #[test]
    fn power_sleep_policy_decision_matrix_ac_battery_activity_and_manual_drop() {
        let mut policy = PowerSleepPolicy {
            version: 1,
            ac_sleep_mins: 0,
            battery_sleep_mins: 15,
            ac_dim_mins: 0,
            battery_dim_mins: 5,
            inhibit_during_activity: true,
            inhibit_what: KeepAliveWhat::IdleAndSleep,
        };

        // AC Never sleep -> active keep-alive even when idle for hours.
        let ac_never = evaluate_keepalive(
            policy,
            KeepAliveInput {
                on_ac: true,
                active_download: false,
                active_game: false,
                idle_secs: 7200,
                manual_sleep_releasing: false,
            },
        );
        assert!(ac_never.active);
        assert_eq!(ac_never.reason, KeepAliveReason::PolicyNeverSleep);
        assert_eq!(ac_never.what, KeepAliveWhat::IdleAndSleep);

        // Battery finite 15m timeout: active during grace window (< 900s), inactive at >= 900s.
        let bat_grace = evaluate_keepalive(
            policy,
            KeepAliveInput {
                on_ac: false,
                active_download: false,
                active_game: false,
                idle_secs: 899,
                manual_sleep_releasing: false,
            },
        );
        assert!(bat_grace.active);
        assert_eq!(bat_grace.reason, KeepAliveReason::PolicyGraceWindow);

        let bat_expired = evaluate_keepalive(
            policy,
            KeepAliveInput {
                on_ac: false,
                active_download: false,
                active_game: false,
                idle_secs: 900,
                manual_sleep_releasing: false,
            },
        );
        assert!(!bat_expired.active);
        assert_eq!(bat_expired.reason, KeepAliveReason::Inactive);

        // Active download or game overrides expired battery timeout, then releases back on finish.
        let bat_dl = evaluate_keepalive(
            policy,
            KeepAliveInput {
                on_ac: false,
                active_download: true,
                active_game: false,
                idle_secs: 3600,
                manual_sleep_releasing: false,
            },
        );
        assert!(bat_dl.active);
        assert_eq!(bat_dl.reason, KeepAliveReason::ActiveDownload);

        let bat_game = evaluate_keepalive(
            policy,
            KeepAliveInput {
                on_ac: false,
                active_download: false,
                active_game: true,
                idle_secs: 3600,
                manual_sleep_releasing: false,
            },
        );
        assert!(bat_game.active);
        assert_eq!(bat_game.reason, KeepAliveReason::ActiveGame);

        // Manual sleep releasing ALWAYS yields immediately even with AC Never sleep + active game.
        let manual = evaluate_keepalive(
            policy,
            KeepAliveInput {
                on_ac: true,
                active_download: true,
                active_game: true,
                idle_secs: 0,
                manual_sleep_releasing: true,
            },
        );
        assert!(!manual.active);
        assert_eq!(manual.reason, KeepAliveReason::Inactive);

        // Clamping 0..=240 and idle-only inhibit_what serde round-trip.
        policy.ac_sleep_mins = 999;
        policy.battery_dim_mins = 500;
        policy.inhibit_what = KeepAliveWhat::Idle;
        let sanitized = policy.sanitized();
        assert_eq!(sanitized.ac_sleep_mins, POWER_SLEEP_MAX_MINS);
        assert_eq!(sanitized.battery_dim_mins, POWER_SLEEP_MAX_MINS);
        let raw = serde_json::to_string(&sanitized).unwrap();
        let parsed: PowerSleepPolicy = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed, sanitized);
    }

    #[test]
    fn idle_dim_uses_safe_visible_floor_without_dpms_and_restores_on_activity() {
        let t0 = Instant::now();
        let mut idle = IdlePowerState::new(t0);
        let policy = PowerSleepPolicy {
            battery_dim_mins: 5,
            battery_sleep_mins: 15,
            ..Default::default()
        };

        // Activity-inhibited never dims or sleeps.
        assert_eq!(
            idle.tick(
                t0 + Duration::from_secs(1000),
                policy,
                false,
                true,
                Some(2048),
                ODIN3_MAX_BRIGHTNESS,
            ),
            IdlePowerAction::None
        );

        // After 5m idle on battery, dims strictly to safe_min_visible_floor(4095) == 41.
        let t_dim = t0 + Duration::from_secs(1000) + Duration::from_secs(5 * 60);
        assert_eq!(
            idle.tick(t_dim, policy, false, false, Some(2048), ODIN3_MAX_BRIGHTNESS),
            IdlePowerAction::DimBacklight { target_raw: 41 }
        );
        // Input retires the idle interval immediately; no unqualified write
        // is allowed until the policy tick sees this round's actual dim target.
        let t_input = t_dim + Duration::from_secs(1);
        assert_eq!(idle.on_user_activity(t_input), IdlePowerAction::None);
        assert_eq!(
            idle.tick(t_input, policy, false, false, Some(41), ODIN3_MAX_BRIGHTNESS),
            IdlePowerAction::RestoreBacklight { target_raw: 2048 }
        );
        assert_eq!(
            idle.tick(t_input + Duration::from_secs(1), policy, false, false, Some(41), ODIN3_MAX_BRIGHTNESS),
            IdlePowerAction::None
        );
        // After 15m idle on battery, emits TriggerAutoSleep once.
        let t_sleep = t_input + Duration::from_secs(15 * 60);
        assert_eq!(
            idle.tick(t_sleep, policy, false, false, Some(2048), ODIN3_MAX_BRIGHTNESS),
            IdlePowerAction::TriggerAutoSleep
        );
        assert_eq!(
            idle.tick(t_sleep + Duration::from_secs(5), policy, false, false, Some(2048), ODIN3_MAX_BRIGHTNESS),
            IdlePowerAction::None
        );
    }

    #[test]
    fn w52_idle_dim_reconciles_both_power_edges_and_keeps_original_sleep_deadline() {
        for new_source in [false, true] {
            for new_dim in [0, 10] {
                let t0 = Instant::now();
                let mut idle = IdlePowerState::new(t0);
                let policy = PowerSleepPolicy {
                    ac_dim_mins: if new_source { new_dim } else { 5 },
                    battery_dim_mins: if new_source { 5 } else { new_dim },
                    ac_sleep_mins: 12,
                    battery_sleep_mins: 12,
                    ..Default::default()
                };
                let mut tick = |seconds, source, raw| {
                    idle.tick(t0 + Duration::from_secs(seconds), policy, source, false, raw, 4095)
                };
                assert_eq!(tick(300, !new_source, Some(2048)), IdlePowerAction::DimBacklight { target_raw: 41 });
                assert_eq!(tick(301, !new_source, Some(41)), IdlePowerAction::None);
                assert_eq!(tick(360, new_source, Some(41)), IdlePowerAction::RestoreBacklight { target_raw: 2048 });
                assert_eq!(tick(361, new_source, Some(41)), IdlePowerAction::None);
                assert_eq!(tick(599, new_source, Some(2048)), IdlePowerAction::None);
                let at_new_deadline = if new_dim == 0 {
                    IdlePowerAction::None
                } else {
                    IdlePowerAction::DimBacklight { target_raw: 41 }
                };
                assert_eq!(tick(600, new_source, Some(2048)), at_new_deadline);
                assert_eq!(tick(601, new_source, Some(41)), IdlePowerAction::None);
                assert_eq!(tick(719, new_source, Some(41)), IdlePowerAction::None);
                assert_eq!(tick(720, new_source, Some(41)), IdlePowerAction::TriggerAutoSleep);
                assert_eq!(tick(721, new_source, Some(41)), IdlePowerAction::None);
            }
        }
    }

    #[test]
    fn w52_idle_dim_manual_override_or_new_range_cannot_reacquire_old_round() {
        // 4095 and 4090 have the same numeric floor; target equality alone
        // does not establish that the brightness observation has the old range.
        for (raw, max) in [(180, 4095), (41, 4090), (4100, 4095)] {
            let t0 = Instant::now();
            let mut idle = IdlePowerState::new(t0);
            let policy = PowerSleepPolicy {
                ac_dim_mins: 0,
                battery_dim_mins: 5,
                ..Default::default()
            };
            assert_eq!(idle.tick(t0 + Duration::from_secs(300), policy, false, false, Some(2048), 4095),
                IdlePowerAction::DimBacklight { target_raw: 41 });
            assert_eq!(idle.tick(t0 + Duration::from_secs(301), policy, false, false, Some(41), 4095),
                IdlePowerAction::None);
            assert_eq!(idle.tick(t0 + Duration::from_secs(302), policy, true, false, Some(raw), max),
                IdlePowerAction::None);
            assert_eq!(idle.tick(t0 + Duration::from_secs(303), policy, true, false, Some(41), 4095),
                IdlePowerAction::None);
            assert_eq!(idle.tick(t0 + Duration::from_secs(304), policy, false, false, Some(900), 4095),
                IdlePowerAction::None);
            assert_eq!(idle.on_user_activity(t0 + Duration::from_secs(305)), IdlePowerAction::None);
            assert_eq!(idle.tick(t0 + Duration::from_secs(605), policy, false, false, Some(900), 4095),
                IdlePowerAction::DimBacklight { target_raw: 41 });
        }
    }

    #[test]
    fn w52_idle_dim_requires_matching_readback_and_sleep_still_wins_at_boundary() {
        let t0 = Instant::now();
        let policy = PowerSleepPolicy {
            ac_dim_mins: 0,
            battery_dim_mins: 5,
            ac_sleep_mins: 6,
            battery_sleep_mins: 15,
            ..Default::default()
        };
        for sleep_due in [false, true] {
            let mut idle = IdlePowerState::new(t0);
            let mut tick = |seconds, on_ac, raw, max| {
                idle.tick(t0 + Duration::from_secs(seconds), policy, on_ac, false, raw, max)
            };
            assert_eq!(tick(299, false, Some(0), 4095), IdlePowerAction::None);
            assert_eq!(tick(300, false, Some(5000), 4095), IdlePowerAction::None);
            assert_eq!(tick(301, false, Some(2048), 4095), IdlePowerAction::DimBacklight { target_raw: 41 });
            assert_eq!(tick(302, true, Some(2048), 4095), IdlePowerAction::None);
            assert_eq!(tick(303, true, None, 0), IdlePowerAction::None);
            if sleep_due {
                assert_eq!(tick(304, false, Some(41), 4095), IdlePowerAction::None);
                assert_eq!(tick(360, true, Some(41), 4095), IdlePowerAction::TriggerAutoSleep);
                assert_eq!(tick(361, true, Some(41), 4095), IdlePowerAction::None);
                idle.on_wake(t0 + Duration::from_secs(362));
                assert_eq!(idle.tick(t0 + Duration::from_secs(363), policy, true, false, Some(41), 4095),
                    IdlePowerAction::None);
            } else {
                assert_eq!(tick(304, true, Some(41), 4095), IdlePowerAction::RestoreBacklight { target_raw: 2048 });
                assert_eq!(tick(305, true, Some(41), 4095), IdlePowerAction::None);
            }
        }

        let mut idle = IdlePowerState::new(t0);
        assert_eq!(idle.tick(t0 + Duration::from_secs(300), policy, false, false, Some(2048), 4095),
            IdlePowerAction::DimBacklight { target_raw: 41 });
        assert_eq!(idle.tick(t0 + Duration::from_secs(304), policy, true, false, Some(41), 4095),
            IdlePowerAction::None); // An expired request cannot authorize a late match.
    }

    fn start_w19_battery_countdown(guard: &mut BatteryGuard, t0: Instant) -> Instant {
        assert_eq!(
            guard.update(t0, Some(5), true),
            BatteryAlertAction::Toast(BatteryAlertLevel::Critical5)
        );
        let started = t0 + Duration::from_secs(1);
        assert_eq!(
            guard.update(started, Some(5), true),
            BatteryAlertAction::StartCriticalCountdown { secs_remaining: 15 }
        );
        started
    }

    #[test]
    fn w19_battery_ineligible_sample_withdraws_once_and_restarts_full_countdown() {
        for (percent, discharging) in [(Some(6), true), (Some(9), true), (None, true), (None, false)]
        {
            let t0 = Instant::now();
            let mut guard = BatteryGuard::default();
            let started = start_w19_battery_countdown(&mut guard, t0);
            let recovery = t0 + Duration::from_secs(17);
            assert_eq!(
                guard.update(t0 + Duration::from_secs(2), percent, discharging),
                BatteryAlertAction::CancelCriticalCountdown
            );
            assert_eq!(guard.countdown_remaining_secs(started), None);
            // The old deadline has passed, but the input remains ineligible.
            assert_eq!(
                guard.update(t0 + Duration::from_secs(16), percent, discharging),
                BatteryAlertAction::None
            );
            assert_eq!(guard.countdown_remaining_secs(recovery), None);
            assert_eq!(
                guard.update(recovery, Some(5), true),
                BatteryAlertAction::StartCriticalCountdown { secs_remaining: 15 }
            );
            let almost = recovery + Duration::from_millis(14_999);
            assert_eq!(guard.update(almost, Some(5), true), BatteryAlertAction::None);
            assert_eq!(guard.countdown_remaining_secs(almost), Some(1));
            assert_eq!(
                guard.update(recovery + Duration::from_secs(15), Some(5), true),
                BatteryAlertAction::TriggerCriticalSleep
            );
        }
    }

    #[test]
    fn w19_battery_non_discharging_edge_beats_expired_deadline() {
        let t0 = Instant::now();
        let mut guard = BatteryGuard::default();
        let started = start_w19_battery_countdown(&mut guard, t0);
        let expired = started + Duration::from_secs(15);
        assert_eq!(
            guard.update(expired, Some(5), false),
            BatteryAlertAction::CancelCriticalCountdown
        );
        assert_eq!(guard.countdown_remaining_secs(expired), None);
        assert_eq!(guard.update(expired, None, false), BatteryAlertAction::None);
        let unplugged = expired + Duration::from_secs(1);
        assert_eq!(
            guard.update(unplugged, Some(5), true),
            BatteryAlertAction::Toast(BatteryAlertLevel::Critical5)
        );
        let restarted = unplugged + Duration::from_secs(1);
        assert_eq!(
            guard.update(restarted, Some(5), true),
            BatteryAlertAction::StartCriticalCountdown { secs_remaining: 15 }
        );
        assert_eq!(
            guard.update(restarted + Duration::from_secs(1), Some(5), false),
            BatteryAlertAction::CancelCriticalCountdown
        );
        assert_eq!(guard.countdown_remaining_secs(restarted), None);
    }

    #[test]
    fn w19_battery_transient_unknown_preserves_manual_cancel_and_fired_hysteresis() {
        for manually_cancel in [true, false] {
            let t0 = Instant::now();
            let mut guard = BatteryGuard::default();
            let started = start_w19_battery_countdown(&mut guard, t0);
            let expired = started + Duration::from_secs(15);
            if manually_cancel {
                assert!(guard.cancel_countdown());
            } else {
                assert_eq!(
                    guard.update(expired, Some(5), true),
                    BatteryAlertAction::TriggerCriticalSleep
                );
            }
            assert_eq!(guard.update(expired, None, false), BatteryAlertAction::None);
            assert_eq!(guard.update(expired, None, true), BatteryAlertAction::None);
            assert_eq!(guard.update(expired, Some(9), true), BatteryAlertAction::None);
            assert_eq!(guard.update(expired, Some(5), true), BatteryAlertAction::None);
            assert_eq!(guard.countdown_remaining_secs(expired), None);

            // Only the existing known >=10% hysteresis boundary re-arms this cycle.
            assert_eq!(guard.update(expired, Some(10), true), BatteryAlertAction::None);
            assert_eq!(
                guard.update(expired, Some(5), true),
                BatteryAlertAction::Toast(BatteryAlertLevel::Critical5)
            );
            assert_eq!(
                guard.update(expired + Duration::from_secs(1), Some(5), true),
                BatteryAlertAction::StartCriticalCountdown { secs_remaining: 15 }
            );
        }
    }

    #[test]
    fn battery_guard_hysteresis_and_cancellable_critical_countdown() {
        let t0 = Instant::now();
        let mut guard = BatteryGuard::default();
        assert_eq!(guard.update(t0, Some(50), true), BatteryAlertAction::None);
        assert_eq!(
            guard.update(t0, Some(15), true),
            BatteryAlertAction::Toast(BatteryAlertLevel::Low15)
        );
        assert_eq!(guard.update(t0, Some(15), true), BatteryAlertAction::None);
        assert_eq!(
            guard.update(t0, Some(10), true),
            BatteryAlertAction::Toast(BatteryAlertLevel::VeryLow10)
        );
        assert_eq!(
            guard.update(t0, Some(5), true),
            BatteryAlertAction::Toast(BatteryAlertLevel::Critical5)
        );
        assert_eq!(
            guard.update(t0 + Duration::from_secs(1), Some(5), true),
            BatteryAlertAction::StartCriticalCountdown { secs_remaining: 15 }
        );
        assert!(guard.cancel_countdown());
        // Once cancelled, does not re-trigger during the same discharge cycle.
        assert_eq!(
            guard.update(t0 + Duration::from_secs(30), Some(4), true),
            BatteryAlertAction::None
        );
        // Plugging in resets discharge cycle state.
        assert_eq!(guard.update(t0 + Duration::from_secs(31), Some(4), false), BatteryAlertAction::None);
        assert_eq!(
            guard.update(t0 + Duration::from_secs(32), Some(5), true),
            BatteryAlertAction::Toast(BatteryAlertLevel::Critical5)
        );
        let start_t = t0 + Duration::from_secs(33);
        assert_eq!(
            guard.update(start_t, Some(5), true),
            BatteryAlertAction::StartCriticalCountdown { secs_remaining: 15 }
        );
        assert_eq!(
            guard.update(start_t + Duration::from_secs(15), Some(5), true),
            BatteryAlertAction::TriggerCriticalSleep
        );
    }
}


/// Persistent view state V. Text scale T remains a separate field. Unity in
/// Auto delegates to the existing viewport/DPI algorithm rather than fixing
/// any particular effective factor, and manual unity is a different state.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ViewScalePreference {
    Manual(f32),
    Auto { restore: f32 },
}

impl ViewScalePreference {
    pub(crate) fn from_manual(value: f32) -> Option<Self> {
        (0.85..=1.5).contains(&value).then_some(Self::Manual(value))
    }

    pub(crate) fn is_auto(self) -> bool {
        matches!(self, Self::Auto { .. })
    }

    pub(crate) fn effective_multiplier(self) -> f32 {
        match self { Self::Manual(value) => value, Self::Auto { .. } => 1.0 }
    }

    /// The saved manual value, including the exact legacy value under Auto.
    pub(crate) fn manual_restore_value(self) -> f32 {
        match self { Self::Manual(value) | Self::Auto { restore: value } => value }
    }

    pub(crate) fn request_auto(self, enable: bool) -> Option<Self> {
        match (self, enable) {
            (Self::Manual(value), true) if Self::from_manual(value).is_some() =>
                Some(Self::Auto { restore: value }),
            (Self::Auto { restore }, false) => Self::from_manual(restore),
            _ => None,
        }
    }

    pub(crate) fn request_manual(self, manual: f32) -> Option<Self> {
        Self::from_manual(manual).filter(|&candidate| candidate != self)
    }

    fn valid(self) -> bool {
        match self { Self::Manual(value) | Self::Auto { restore: value } =>
            Self::from_manual(value).is_some() }
    }
}

use super::accessibility::AccessibilityConfig;

// This is the existing accessibility.json, not a second settings sidecar.
// Serialise in-process edits shared by Display, QAM and Interface.
static ACCESSIBILITY_PREFS_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) fn with_accessibility_root<T>(
    operation: impl FnOnce(&Path, bool) -> std::io::Result<T>,
) -> std::io::Result<T> {
    with_accessibility_root_using(crate::qa_accessibility_directory, client::store::config_dir, operation)
}

fn with_accessibility_root_using<T>(
    qa_directory: impl Fn() -> std::io::Result<Option<PathBuf>>,
    normal_directory: impl FnOnce() -> PathBuf,
    operation: impl FnOnce(&Path, bool) -> std::io::Result<T>,
) -> std::io::Result<T> {
    let Some(dir) = qa_directory()? else {
        return operation(&normal_directory(), false);
    };
    let result = operation(&dir, true)?;
    // A successful I/O on the original pin isn't a valid UI receipt if its
    // named QA root vanished or changed while processing the edit.
    if qa_directory()?.as_deref() != Some(dir.as_path()) {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    Ok(result)
}

fn read_accessibility_observation_at(path: &Path, qa: bool) -> std::io::Result<Option<AccessibilityConfig>> {
    use std::io::{Error, ErrorKind};
    let json = if qa {
        match read_qa_accessibility_bytes(path)? {
            Some(bytes) => String::from_utf8(bytes).map_err(|e| Error::new(ErrorKind::InvalidData, e))?,
            None => return Ok(None),
        }
    } else {
        match std::fs::symlink_metadata(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
            Ok(meta) if !meta.is_file() || meta.len() > PREFERENCE_FILE_LIMIT =>
                return Err(Error::new(ErrorKind::InvalidData, "invalid accessibility preference file")),
            Ok(_) => {}
        }
        std::fs::read_to_string(path)?
    };
    let config = AccessibilityConfig::from_json(&json)
        .map_err(|error| Error::new(ErrorKind::InvalidData, error))?;
    if config.ui_view_scale.is_some_and(|value| !value.valid()) {
        return Err(Error::new(ErrorKind::InvalidData, "invalid view scale preference"));
    }
    Ok(Some(config))
}

pub(crate) fn read_accessibility_preferences_at(
    path: &Path, allow_missing: bool, qa: bool,
) -> std::io::Result<AccessibilityConfig> {
    match read_accessibility_observation_at(path, qa)? {
        Some(cfg) => Ok(cfg),
        None if allow_missing => Ok(AccessibilityConfig::default()),
        None => Err(std::io::ErrorKind::NotFound.into()),
    }
}

/// Files that predate the scale keys still count as observed documents.
/// Only pristine first use may synthesize defaults, never a failed-write readback.
pub(crate) fn read_live_scale_preferences(
    ctx: &egui::Context, allow_first_use: bool,
) -> std::io::Result<AccessibilityConfig> {
    let (key, observed) = with_accessibility_root(observe_scale_document)?;
    resolve_live_scale_observation(ctx, key, observed, allow_first_use)
}

fn observe_scale_document(dir: &Path, qa: bool) -> std::io::Result<(egui::Id, Option<AccessibilityConfig>)> {
    let key = egui::Id::new(("accessibility-scale-file-observed", dir, qa));
    Ok((key, read_accessibility_observation_at(&dir.join("accessibility.json"), qa)?))
}

fn resolve_live_scale_observation(
    ctx: &egui::Context, key: egui::Id, observed: Option<AccessibilityConfig>, allow_first_use: bool,
) -> std::io::Result<AccessibilityConfig> {
    ctx.data_mut(|data| match observed {
        Some(cfg) => {
            data.insert_temp(key, true);
            Ok(cfg)
        }
        None if allow_first_use && !data.get_temp::<bool>(key).unwrap_or(false) => {
            Ok(AccessibilityConfig::default())
        }
        None => Err(std::io::ErrorKind::NotFound.into()),
    })
}

pub(crate) fn view_scale_preference(
    config: &AccessibilityConfig, legacy_manual: f32,
) -> Option<ViewScalePreference> {
    match config.ui_view_scale {
        Some(value) => value.valid().then_some(value),
        None => ViewScalePreference::from_manual(legacy_manual),
    }
}

pub(crate) fn read_scale_preferences() -> std::io::Result<AccessibilityConfig> {
    with_accessibility_root(|dir, qa| read_accessibility_preferences_at(&dir.join("accessibility.json"), true, qa))
}

pub(crate) fn read_view_scale_preference(legacy_manual: f32) -> std::io::Result<ViewScalePreference> {
    view_scale_preference(&read_scale_preferences()?, legacy_manual)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid view scale preference"))
}

/// Recover from a rejected QAM write without guessing from runtime geometry.
#[cfg(target_os = "linux")]
pub(crate) fn read_qam_view_scale_after_conflict(
    legacy_manual: f32,
) -> std::io::Result<(ViewScalePreference, AccessibilityConfig)> {
    with_accessibility_root(|dir, qa| {
        let path = dir.join("accessibility.json");
        let config = read_accessibility_preferences_at(&path, true, qa)?;
        let current = view_scale_preference(&config, legacy_manual)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid view scale preference"))?;
        match_view_scale_readback(&path, legacy_manual, current, qa)
    })
}

#[cfg(any(test, target_os = "linux"))]
fn match_view_scale_readback(
    path: &Path,
    legacy_manual: f32,
    expected_read: ViewScalePreference,
    qa: bool,
) -> std::io::Result<(ViewScalePreference, AccessibilityConfig)> {
    // Do not use the missing-file defaults for a failed write. A second
    // writer between these two reads must not publish a mixed generation.
    let observed = read_accessibility_preferences_at(path, false, qa)?;
    if view_scale_preference(&observed, legacy_manual) != Some(expected_read) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::WouldBlock, "view scale changed during QAM readback",
        ));
    }
    Ok((expected_read, observed))
}

pub(crate) fn save_qa_accessibility_preferences(
    path: &Path, candidate: &AccessibilityConfig,
) -> std::io::Result<()> {
    let _guard = ACCESSIBILITY_PREFS_WRITE.lock()
        .map_err(|_| std::io::Error::other("accessibility store unavailable"))?;
    write_accessibility_confirmed(path, candidate, true).map(|_| ())
}

fn write_accessibility_confirmed(
    path: &Path, candidate: &AccessibilityConfig, qa: bool,
) -> std::io::Result<AccessibilityConfig> {
    use std::io::{Error, ErrorKind};
    if qa {
        if candidate.ui_view_scale.is_some_and(|mode| !mode.valid()) {
            return Err(Error::new(ErrorKind::InvalidData, "invalid view scale preference"));
        }
        // Preserve the distinction between first use and corrupt/private file.
        read_accessibility_preferences_at(path, true, true)?;
    }
    let json = candidate.to_json_pretty().map_err(|error| Error::new(ErrorKind::InvalidData, error))?;
    save_json_atomic_private(path, &json)?;
    let observed = read_accessibility_preferences_at(path, false, qa)?;
    if &observed == candidate {
        Ok(observed)
    } else {
        Err(Error::new(ErrorKind::InvalidData, "accessibility preference readback differed"))
    }
}

fn commit_view_scale_at(
    path: &Path, legacy_manual: f32, expected: ViewScalePreference, next: ViewScalePreference, qa: bool,
) -> std::io::Result<AccessibilityConfig> {
    use std::io::{Error, ErrorKind};
    let _guard = ACCESSIBILITY_PREFS_WRITE.lock().map_err(|_| Error::other("accessibility store unavailable"))?;
    let mut config = read_accessibility_preferences_at(path, true, qa)?;
    if !next.valid() || view_scale_preference(&config, legacy_manual) != Some(expected) {
        return Err(Error::new(ErrorKind::WouldBlock, "view scale preference changed"));
    }
    if next == expected { return Ok(config); }
    config.ui_view_scale = Some(next);
    write_accessibility_confirmed(path, &config, qa)
}

pub(crate) fn commit_view_scale_preference(
    legacy_manual: f32, expected: ViewScalePreference, next: ViewScalePreference,
) -> std::io::Result<AccessibilityConfig> {
    with_accessibility_root(|dir, qa| commit_view_scale_at(&dir.join("accessibility.json"), legacy_manual, expected, next, qa))
}

/// Appearance writers cannot replace V or clobber a newer accessibility edit.
pub(crate) fn commit_accessibility_appearance(
    expected: &AccessibilityConfig, desired: &AccessibilityConfig,
) -> std::io::Result<AccessibilityConfig> {
    with_accessibility_root(|dir, qa| commit_accessibility_appearance_at(&dir.join("accessibility.json"), expected, desired, qa))
}

fn commit_accessibility_appearance_at(
    path: &Path, expected: &AccessibilityConfig, desired: &AccessibilityConfig, qa: bool,
) -> std::io::Result<AccessibilityConfig> {
    commit_guarded_appearance_at(path, expected, desired, qa, None)
}

pub(crate) fn commit_magnifier_appearance(expected: &AccessibilityConfig, desired: &AccessibilityConfig,
    cancel: &std::sync::atomic::AtomicBool) -> std::io::Result<AccessibilityConfig> {
    with_accessibility_root(|dir, qa| commit_guarded_appearance_at(&dir.join("accessibility.json"), expected, desired, qa, Some(cancel)))
}

#[cfg(test)]
pub(crate) fn test_magnifier_write_at(path: &Path, expected: &AccessibilityConfig, desired: &AccessibilityConfig,
    cancel: &std::sync::atomic::AtomicBool) -> std::io::Result<AccessibilityConfig> {
    commit_guarded_appearance_at(path, expected, desired, false, Some(cancel))
}

fn commit_guarded_appearance_at(path: &Path, expected: &AccessibilityConfig, desired: &AccessibilityConfig,
    qa: bool, lens: Option<&std::sync::atomic::AtomicBool>) -> std::io::Result<AccessibilityConfig> {
    use std::io::{Error, ErrorKind};
    let _guard = ACCESSIBILITY_PREFS_WRITE.lock().map_err(|_| Error::other("accessibility store unavailable"))?;
    if desired.ui_view_scale != expected.ui_view_scale {
        return Err(Error::new(ErrorKind::WouldBlock, "appearance edit cannot change interface scale"));
    }
    // A changed V can invalidate the coordinates/focus of the initiating
    // control; require a fresh action. Other unrelated appearance fields merge.
    let disk = read_accessibility_preferences_at(path, true, qa)?;
    if let Some(cancel) = lens
        && (cancel.load(std::sync::atomic::Ordering::Acquire) || disk.ui_text_scale_pct != expected.ui_text_scale_pct
            || disk.magnifier_zoom != expected.magnifier_zoom
            || super::accessibility::effective_magnifier_zoom(&disk) != super::accessibility::effective_magnifier_zoom(expected)) {
        return Err(Error::new(ErrorKind::WouldBlock, "magnifier edit owner changed"));
    }
    if disk.ui_view_scale != expected.ui_view_scale {
        return Err(Error::new(ErrorKind::WouldBlock, "interface scale preference changed"));
    }
    persist_preference_fields_at(path, &expected.clone().sanitized(), &desired.clone().sanitized(),
        AccessibilityConfig::default(), qa, || true)
}

#[cfg(test)]
mod w11_view_scale_tests {
    use super::*;

    #[test]
    fn m47r_view_text_scale_restore_after_same_size_output_replug() {
        use super::super::super::{picture_scale, resolve_root_scale_ppi};
        use super::super::{
            CurrentOutputDensityReadback as Density, OutputDensityUnavailableReason as Reason,
            OutputRotation, VerifiedOutputDensity, VerifiedOutputIdentity,
        };

        let synthetic = tempfile::tempdir().unwrap();
        let path = synthetic.path().join("accessibility.json");
        let seed = AccessibilityConfig::from_json(
            r#"{"ui_text_scale_pct":125,"future_display_ui":{"value":7}}"#,
        ).unwrap();
        let manual = ViewScalePreference::Manual(1.37);
        write_accessibility_confirmed(&path, &seed, false).unwrap();
        let before = commit_view_scale_at(&path, 1.0, ViewScalePreference::Manual(1.0),
                                          manual, false).unwrap();

        // Both controls start from the same confirmed page. V is independent of T,
        // but a stale T action cannot use geometry calculated from the old V.
        let mut adjusted_text = before.clone();
        adjusted_text.set_ui_text_scale_pct(142);
        let adjusted = commit_accessibility_appearance_at(&path, &before, &adjusted_text, false).unwrap();
        let auto = manual.request_auto(true).unwrap();
        let entered = commit_view_scale_at(&path, 1.0, manual, auto, false).unwrap();
        assert_eq!(entered.ui_text_scale_pct, adjusted.ui_text_scale_pct);
        let stored = std::fs::read(&path).unwrap();
        let mut stale_text = adjusted.clone();
        stale_text.set_ui_text_scale_pct(147);
        assert_eq!(commit_accessibility_appearance_at(&path, &adjusted, &stale_text, false)
            .unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        assert_eq!(std::fs::read(&path).unwrap(), stored);
        let mut live_text = entered.clone();
        live_text.set_ui_text_scale_pct(150);
        let live = commit_accessibility_appearance_at(&path, &entered, &live_text, false).unwrap();

        let output = |generation, connector: &str, node, mode_px, rotation| VerifiedOutputIdentity {
            generation, connector: connector.into(), output_node: Some(node), mode_px, rotation,
        };
        let internal = output(11, "DSI-1", 3, (1080, 1920), OutputRotation::Rotate90);
        let external = output(12, "HDMI-A-1", 5, (1920, 1080), OutputRotation::Normal);
        let returned = output(13, "DSI-1", 3, (1080, 1920), OutputRotation::Rotate90);
        let density = |output, ppi| Density::Verified(VerifiedOutputDensity { output, ppi });
        let int_ppi = density(internal.clone(), 367.0);
        let ext_ppi = density(external.clone(), 81.0);
        let returned_ppi = density(returned.clone(), 367.0);
        let absent = Density::Unavailable(Reason::Pending);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920., 1080.));
        let calc = |cfg, evidence: &Density, current: &VerifiedOutputIdentity| {
            let v = view_scale_preference(cfg, 1.0).unwrap();
            let ppi = resolve_root_scale_ppi(Some(v), Some(367.0), evidence, Some(current),
                                             screen, 1.0, 1.0);
            (ppi, picture_scale(screen, 1.0, 1.0, ppi, v.effective_multiplier(), true))
        };
        for (evidence, current, ppi, factor) in [
            (&int_ppi, &internal, Some(367.), 1.38),
            (&int_ppi, &external, None, 1.0),
            (&ext_ppi, &external, Some(81.), 1.0),
            (&absent, &returned, None, 1.0),
            (&int_ppi, &returned, None, 1.0),
            (&returned_ppi, &returned, Some(367.), 1.38),
        ] {
            let (resolved, effective) = calc(&live, evidence, current);
            assert_eq!(resolved, ppi);
            assert!((effective - factor).abs() < 1e-5);
            assert_eq!(live.ui_text_scale_factor(), 1.5);
        }
        assert_eq!(read_accessibility_preferences_at(&path, false, false).unwrap(), live);
        let restored = commit_view_scale_at(&path, 1.0, auto, auto.request_auto(false).unwrap(), false).unwrap();
        assert_eq!(restored.ui_view_scale, Some(manual));
        assert_eq!(restored.ui_view_scale.unwrap().effective_multiplier().to_bits(), 1.37f32.to_bits());
        assert_eq!(restored.ui_text_scale_pct, 150);
        let persisted: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(persisted["future_display_ui"]["value"], 7);
    }


    #[test]
    fn w14_scale_cas_rechecks_file_before_any_write_and_preserves_legacy_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("accessibility.json");
        let mut initial = AccessibilityConfig::default();
        initial.set_ui_text_scale_pct(125);
        assert_eq!(write_accessibility_confirmed(&path, &initial, false).unwrap(), initial);
        let manual = ViewScalePreference::Manual(1.15);
        let auto = manual.request_auto(true).unwrap();
        assert_eq!(auto.manual_restore_value(), 1.15);
        assert_eq!(commit_view_scale_at(&path, 1.15, manual, auto, false).unwrap().ui_text_scale_pct, 125);
        let mut stale = initial.clone();
        stale.set_ui_text_scale_pct(140);
        assert_eq!(commit_accessibility_appearance_at(&path, &initial, &stale, false).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock);
        let read = read_accessibility_preferences_at(&path, false, false).unwrap();
        assert_eq!(read.ui_text_scale_pct, 125);
        assert_eq!(read.ui_view_scale, Some(auto));
        assert_eq!(commit_view_scale_at(&path, 1.0, auto, auto.request_auto(false).unwrap(), false).unwrap().ui_view_scale,
            Some(manual));
    }
    #[test]
    fn w11_view_auto_round_trip_and_text_independence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("accessibility.json");
        for manual in [0.85, 1.0, 1.15, 1.3, 1.5] {
            let source = ViewScalePreference::Manual(manual);
            let old = read_accessibility_preferences_at(&path, true, false).unwrap();
            let expected = view_scale_preference(&old, manual).unwrap();
            let saved = commit_view_scale_at(&path, manual, expected, source, false).unwrap();
            let mode = source.request_auto(true).unwrap();
            assert_ne!(source, mode);
            let entered = commit_view_scale_at(&path, manual, source, mode, false).unwrap();
            assert_eq!(entered.ui_text_scale_pct, saved.ui_text_scale_pct);
            assert_eq!(mode.effective_multiplier(), 1.0);
            let mut next = entered.clone();
            next.set_ui_text_scale_pct(if entered.ui_text_scale_pct == 150 { 100 } else { 150 });
            assert_eq!(commit_accessibility_appearance_at(&path, &entered, &next, false).unwrap(), next);
            assert_eq!(view_scale_preference(&read_accessibility_preferences_at(&path, true, false).unwrap(), 1.0), Some(mode));
            assert!(commit_view_scale_at(&path, 1.0, source, mode, false).is_err());
            let restored = mode.request_auto(false).unwrap();
            assert_eq!(restored, source);
            let cfg = commit_view_scale_at(&path, 1.0, mode, restored, false).unwrap();
            assert_eq!(cfg.ui_view_scale, Some(source));
            assert_eq!(cfg.ui_text_scale_pct, next.ui_text_scale_pct);
        }
    }

    #[test]
    fn w16_qam_conflict_readback_keeps_external_text_and_exact_manual_restore() {
        use std::io::ErrorKind;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("accessibility.json");
        let stale = ViewScalePreference::Manual(1.15);
        let external = ViewScalePreference::Auto { restore: 1.5 };
        assert_eq!(match_view_scale_readback(&path, 1.15, stale, false).unwrap_err().kind(), ErrorKind::NotFound);
        let mut actual = AccessibilityConfig::default();
        actual.set_ui_text_scale_pct(145);
        actual.ui_view_scale = Some(external);
        write_accessibility_confirmed(&path, &actual, false).unwrap();
        let external_bytes = std::fs::read(&path).unwrap();

        assert_eq!(commit_view_scale_at(&path, 1.15, stale, stale.request_auto(true).unwrap(), false)
            .unwrap_err().kind(), ErrorKind::WouldBlock);
        assert_eq!(match_view_scale_readback(&path, 1.15, stale, false).unwrap_err().kind(), ErrorKind::WouldBlock);
        let (mode, snapshot) = match_view_scale_readback(&path, 1.15, external, false).unwrap();
        assert_eq!(mode.effective_multiplier(), 1.0);
        assert_eq!(mode.request_auto(false), Some(ViewScalePreference::Manual(1.5)));
        assert_eq!(snapshot.ui_text_scale_pct, actual.ui_text_scale_pct);
        assert_eq!(std::fs::read(&path).unwrap(), external_bytes, "reconciliation did not retry a write");

        std::fs::write(&path, "{invalid").unwrap();
        assert_eq!(match_view_scale_readback(&path, 1.15, external, false).unwrap_err().kind(), ErrorKind::InvalidData);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{invalid");
    }

    #[test]
    fn w11_view_stale_or_corrupt_file_never_publishes_or_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("accessibility.json");
        let manual = ViewScalePreference::Manual(1.15);
        let auto = manual.request_auto(true).unwrap();
        std::fs::write(&path, "{malformed").unwrap();
        assert!(commit_view_scale_at(&path, 1.15, manual, auto, false).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{malformed");
        assert!(ViewScalePreference::from_manual(f32::NAN).is_none());
        assert!(auto.request_manual(1.6).is_none());
    }

    #[cfg(target_os = "linux")]
    fn qa_fixture() -> (tempfile::TempDir, PathBuf) {
        use std::{fs, os::unix::fs::PermissionsExt};
        let root = tempfile::Builder::new().prefix("agy-qa-").tempdir_in("/tmp").unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let seed = root.path().join("qa-app.ron");
        fs::write(&seed, b"()").unwrap();
        fs::set_permissions(&seed, fs::Permissions::from_mode(0o600)).unwrap();
        (root, seed)
    }

    #[cfg(target_os = "linux")]
    fn reopened_qa(seed: &Path) -> crate::AccessibilityRoot {
        crate::NativePersistence::select(None, Some(seed.as_os_str()), true)
            .unwrap().accessibility_root(true)
    }

    #[cfg(target_os = "linux")]
    fn qa_operation<T>(
        root: &crate::AccessibilityRoot, normal: &Path,
        operation: impl FnOnce(&Path, bool) -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        with_accessibility_root_using(|| root.qa_directory(), || normal.to_path_buf(), |dir, qa| {
            assert!(qa, "QA must not access the ordinary profile even on error");
            operation(&dir.join("accessibility.json"), qa)
        })
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn w35_qa_accessibility_reopens_manual_auto_and_text_without_touching_other_profiles() {
        use std::fs;
        let (_a, seed_a) = qa_fixture();
        let (b, seed_b) = qa_fixture();
        let normal = tempfile::tempdir().unwrap();
        let normal_leaf = normal.path().join("accessibility.json");
        fs::write(&normal_leaf, b"normal profile sentinel").unwrap();

        let mut independent = AccessibilityConfig::default();
        independent.ui_view_scale = Some(ViewScalePreference::Manual(0.95));
        qa_operation(&reopened_qa(&seed_b), normal.path(), |path, qa|
            write_accessibility_confirmed(path, &independent, qa)).unwrap();
        let b_leaf = b.path().join("accessibility.json");
        let b_before = fs::read(&b_leaf).unwrap();

        for pct in [100u8, 110, 120, 130, 140, 150] {
            let mode = ViewScalePreference::Manual(f32::from(pct) / 100.0);
            let auto = mode.request_auto(true).unwrap();
            let live = reopened_qa(&seed_a);
            qa_operation(&live, normal.path(), |path, qa| {
                let current = read_accessibility_preferences_at(path, true, qa)?;
                let expected = view_scale_preference(&current, 1.0).unwrap();
                commit_view_scale_at(path, 1.0, expected, mode, qa)?;
                let entered = commit_view_scale_at(path, 1.0, mode, auto, qa)?;
                let mut desired = entered.clone();
                desired.set_ui_text_scale_pct(pct);
                assert_eq!(commit_accessibility_appearance_at(path, &entered, &desired, qa)?, desired);
                Ok(())
            }).unwrap();
            drop(live);

            let reopened = reopened_qa(&seed_a);
            qa_operation(&reopened, normal.path(), |path, qa| {
                let (actual, config) = match_view_scale_readback(path, 1.0, auto, qa)?;
                assert_eq!(actual, auto);
                assert_eq!(config.ui_text_scale_pct, pct);
                assert_eq!(actual.request_auto(false), Some(mode));
                commit_view_scale_at(path, 1.0, auto, mode, qa)?;
                Ok(())
            }).unwrap();
            drop(reopened);
            qa_operation(&reopened_qa(&seed_a), normal.path(), |path, qa| {
                let config = read_accessibility_preferences_at(path, false, qa)?;
                assert_eq!(config.ui_view_scale, Some(mode));
                assert_eq!(config.ui_text_scale_pct, pct);
                Ok(())
            }).unwrap();
        }

        assert_eq!(fs::read(&normal_leaf).unwrap(), b"normal profile sentinel");
        assert_eq!(fs::read(&b_leaf).unwrap(), b_before);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn w35_qa_accessibility_denies_missing_root_permission_changes_and_linked_leaf() {
        use std::{fs, io::ErrorKind, os::unix::fs::{PermissionsExt, symlink}};
        let (root, seed) = qa_fixture();
        // Keep the hard-link fixture on the same synthetic /tmp filesystem.
        let normal = tempfile::tempdir_in("/tmp").unwrap();
        let normal_leaf = normal.path().join("accessibility.json");
        let leaf = root.path().join("accessibility.json");
        fs::write(&normal_leaf, b"ordinary stays untouched").unwrap();
        fs::set_permissions(&normal_leaf, fs::Permissions::from_mode(0o600)).unwrap();
        let live = reopened_qa(&seed);
        let default = AccessibilityConfig::default();
        let check_denied = |route: &crate::AccessibilityRoot| {
            let e = qa_operation(route, normal.path(), |_, _| -> std::io::Result<()> {
                panic!("invalid root authorized I/O")
            }).unwrap_err();
            assert_eq!(e.kind(), ErrorKind::PermissionDenied);
        };
        let missing = crate::NativePersistence::select(None, None, true)
            .unwrap().accessibility_root(true);
        check_denied(&missing);
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o750)).unwrap();
        check_denied(&live);
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();

        // Replacing the named scope must not let the held route follow it.
        let staging = tempfile::tempdir_in("/tmp").unwrap();
        let original = staging.path().join("original");
        fs::rename(root.path(), &original).unwrap();
        symlink(normal.path(), root.path()).unwrap();
        check_denied(&live);
        fs::rename(root.path(), staging.path().join("redirect-fixture")).unwrap();
        fs::rename(&original, root.path()).unwrap();

        symlink(&normal_leaf, &leaf).unwrap();
        let check_link = || {
            qa_operation(&live, normal.path(), |path, qa| {
                assert_eq!(read_accessibility_preferences_at(path, true, qa).unwrap_err().kind(),
                    ErrorKind::InvalidData);
                assert!(write_accessibility_confirmed(path, &default, qa).is_err());
                let mode = ViewScalePreference::Manual(1.0);
                assert!(commit_view_scale_at(path, 1.0, mode, mode.request_auto(true).unwrap(), qa).is_err());
                Ok(())
            }).unwrap();
        };
        check_link();
        fs::rename(&leaf, root.path().join("symlink-fixture")).unwrap();
        fs::hard_link(&normal_leaf, &leaf).unwrap();
        check_link();
        assert_eq!(fs::read(&normal_leaf).unwrap(), b"ordinary stays untouched");
    }

}

#[cfg(any(test, target_os = "linux"))]
pub(crate) fn responsive_scale_restore(actual: f32, restore: Option<f32>) -> Option<f32> {
    if actual == 1.0 {
        restore.filter(|value| (0.85..=1.5).contains(value))
    } else {
        None
    }
}

/// Unity leaves the native launcher viewport/DPI scaling in charge. Remember
/// the previous multiplier separately; don't let a stale lease replace a
/// manual change made through a different settings surface.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn toggle_responsive_scale(
    actual: f32,
    restore: Option<f32>,
) -> Option<(f32, Option<f32>)> {
    let valid = |value: f32| (0.85..=1.5).contains(&value);
    if !valid(actual) {
        return None;
    }
    if let Some(manual) = responsive_scale_restore(actual, restore) {
        return Some((manual, None));
    }
    Some((1.0, Some(actual)))
}

#[cfg(test)]
mod w08_responsive_scale_tests {
    use super::*;

    #[test]
    fn responsive_override_restores_manual_and_does_not_reuse_stale_baseline() {
        assert_eq!(toggle_responsive_scale(1.3, None), Some((1.0, Some(1.3))));
        assert_eq!(toggle_responsive_scale(1.0, Some(1.3)), Some((1.3, None)));
        assert_eq!(toggle_responsive_scale(1.1, Some(1.3)), Some((1.0, Some(1.1))));
        assert_eq!(toggle_responsive_scale(f32::NAN, None), None);
    }

    #[test]
    fn w09_st04_responsive_restore_is_exact_and_yields_to_host_drift() {
        for manual in [0.85, 1.0, 1.15, 1.3, 1.5] {
            let (effective, lease) = toggle_responsive_scale(manual, None).unwrap();
            assert_eq!((effective, lease), (1.0, Some(manual)));
            assert_eq!(responsive_scale_restore(effective, lease), Some(manual));
            assert_eq!(toggle_responsive_scale(effective, lease), Some((manual, None)));
        }
        assert_eq!(responsive_scale_restore(1.5, Some(0.85)), None);
        assert_eq!(responsive_scale_restore(1.0, Some(f32::NAN)), None);
        assert_eq!(responsive_scale_restore(1.0, Some(1.42)), Some(1.42));
    }

    #[test]
    fn night_edges_preserve_minutes_and_each_other_across_midnight() {
        let window = NightModeSchedule::from_hm(22, 37, 6, 19);
        let later = window.with_start_hour(23);
        assert_eq!(later.start_minute(), 23 * 60 + 37);
        assert_eq!(later.end_minute(), 6 * 60 + 19);
        let updated = later.with_end_hour(8);
        assert_eq!(updated.start_minute(), 23 * 60 + 37);
        assert_eq!(updated.end_minute(), 8 * 60 + 19);
        let edited = updated.with_exact_endpoint(true, 22 * 60 + 30).unwrap();
        assert_eq!(edited.end_minute(), updated.end_minute());
        let edited = edited.with_exact_endpoint(false, 6 * 60 + 45).unwrap();
        assert_eq!(edited.start_minute(), 22 * 60 + 30);
        assert!(edited.with_exact_endpoint(true, 1440).is_none());
        assert!(updated.is_active_at(0));
        assert!(!updated.is_active_at(8 * 60 + 19));
    }
}

/// Only touch a setting whose last value and connector identity were read back.
/// Unrecognized values (including an unknown VRR state) are never assumed off.
#[cfg(any(test, target_os = "linux"))]
pub(crate) mod live_output {
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct Identity(pub String, pub [String; 3]);

    impl Identity {
        pub(crate) fn stable_external(&self) -> bool {
            let serial = self.1[2].trim();
            super::super::dock_profile::is_external_connector_name(&self.0)
                && !serial.eq_ignore_ascii_case("unknown")
                && !serial.eq_ignore_ascii_case("n/a")
                && serial.bytes().any(|b| b.is_ascii_alphanumeric() && b != b'0')
        }
    }

    use super::super::dock_profile::{self, ActiveOutputPlan, ScalingMode};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum ImageFilter {
        Smart,
        Linear,
        Nearest,
    }

    #[derive(Clone, Debug)]
    pub(crate) struct Output {
        pub id: Identity,
        pub mode: Option<(u32, u32, u32)>,
        // The same existing GET_OUTPUTS reply; never infer powered from active.
        pub power: Option<bool>,
        pub scale: Option<f64>,
        pub scale_filter: Option<ImageFilter>,
        pub rotation: Option<&'static str>,
        pub vrr: Option<bool>,
        pub vrr_capable: bool,
    }

    impl Output {
        /// Confirm the numeric scanout scale against the dock writer's
        /// policy, never a desired value alone. Sway builds that don't
        /// expose scale_filter still only prove the numeric readback.
        pub(crate) fn image_scale_for(&self, plan: &ActiveOutputPlan) -> Option<f64> {
            if !self.id.stable_external()
                || plan.managed_image_connector() != Some(self.id.0.as_str())
            {
                return None;
            }
            let (w, h, mhz) = self.mode?;
            if (w, h) != (plan.display_mode.width, plan.display_mode.height)
                || mhz.abs_diff(plan.display_mode.refresh_hz.checked_mul(1_000)?) >= 500
            {
                return None;
            }
            let (sx, sy) = (
                f64::from(w) / f64::from(dock_profile::HANDHELD_DEFAULT_WIDTH),
                f64::from(h) / f64::from(dock_profile::HANDHELD_DEFAULT_HEIGHT),
            );
            let (scale, expected_filter) = match plan.scaling {
                ScalingMode::Auto => (sx.min(sy).round().max(1.0), ImageFilter::Smart),
                ScalingMode::Native => (1.0, ImageFilter::Nearest),
                ScalingMode::Integer => (sx.min(sy).floor().max(1.0), ImageFilter::Nearest),
                ScalingMode::Fit => (sx.min(sy), ImageFilter::Linear),
                ScalingMode::Fill => (sx.max(sy), ImageFilter::Linear),
                ScalingMode::Stretch if (sx - sy).abs() < f64::EPSILON => (sx, ImageFilter::Linear),
                ScalingMode::Stretch => return None,
            };
            let actual = self.scale?;
            let filter_matches = self.scale_filter.is_none_or(|observed| {
                observed == expected_filter
                    // This Auto policy always picks an integer factor. Sway
                    // may report Smart's resolved nearest-neighbor filter.
                    || (expected_filter == ImageFilter::Smart && observed == ImageFilter::Nearest)
            });
            ((actual - scale).abs() <= 1.0 / 120.0 && filter_matches).then_some(actual)
        }

        pub(crate) fn may_restore_image(&self, previous: &Self, attempted: &ActiveOutputPlan) -> bool {
            self.id == previous.id
                && self.mode == previous.mode
                && (self.same_image_as(previous) || self.image_scale_for(attempted).is_some())
        }

        pub(crate) fn same_image_as(&self, previous: &Self) -> bool {
            self.id == previous.id
                && self.mode.is_some()
                && self.mode == previous.mode
                && self.scale.zip(previous.scale).is_some_and(|(a, b)| (a-b).abs() <= 1.0 / 120.0)
                && self.scale_filter == previous.scale_filter
        }
    }

    /// A duplicate connector name cannot safely identify the target even
    /// when one of the entries happens to match the previous EDID.
    pub(crate) fn unique_image_output<'a>(outputs: &'a [Output], id: &Identity) -> Option<&'a Output> {
        if !id.stable_external() {
            return None;
        }
        let mut candidates = outputs.iter().filter(|out| out.id.0 == id.0);
        let found = candidates.next()?;
        (&found.id == id && candidates.next().is_none()).then_some(found)
    }

    pub(crate) const ROTATIONS: [&str; 4] = ["normal", "90", "180", "270"];

    pub(crate) fn parse(v: &serde_json::Value) -> Vec<Output> {
        v.as_array().into_iter().flatten().filter_map(|o| {
            let name = o["name"].as_str()?;
            if o["active"].as_bool() != Some(true)
                || !(name == "DSI-1" || super::super::dock_profile::is_external_connector_name(name))
            { return None; }
            let mode = &o["current_mode"];
            let number = |key: &str| u32::try_from(mode.get(key)?.as_u64()?).ok().filter(|n| *n > 0);
            Some(Output {
                id: Identity(name.into(), ["make", "model", "serial"].map(|key| o[key].as_str().unwrap_or("").to_owned())),
                mode: number("width").zip(number("height")).zip(number("refresh")).map(|((w,h),r)| (w,h,r)),
                power: o["power"].as_bool(),
                scale: o["scale"].as_f64().filter(|s| s.is_finite() && *s > 0.0),
                scale_filter: match o["scale_filter"].as_str() {
                    Some("smart") => Some(ImageFilter::Smart),
                    Some("linear") => Some(ImageFilter::Linear),
                    Some("nearest") => Some(ImageFilter::Nearest),
                    _ => None,
                },
                rotation: ROTATIONS.iter().copied().find(|r| Some(*r) == o["transform"].as_str()),
                vrr_capable: o["adaptive_sync_status"].as_str() == Some("enabled")
                    || o["adaptive_sync_supported"].as_bool() == Some(true) || o["vrr_capable"].as_bool() == Some(true),
                vrr: match o["adaptive_sync_status"].as_str() {
                    Some("enabled") => Some(true), Some("disabled") => Some(false), _ => None,
                },
            })
        }).collect()
    }

    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    pub(crate) enum Property { Rotation(&'static str), Vrr(bool) }

    impl Property {
        pub(crate) fn read(self, output: &Output) -> Option<Self> {
            match self { Self::Rotation(_) => output.rotation.map(Self::Rotation), Self::Vrr(_) => output.vrr.map(Self::Vrr) }
        }
    }

    /// Recheck the identity and the value from the UI before the first write.
    /// A lost receipt can mean the write succeeded. Roll back only that field,
    /// on the same display, and never overwrite a third-party intervening edit.
    pub(crate) fn change<T: Copy + Eq>(
        old: T, new: T,
        mut observe: impl FnMut() -> Option<T>,
        mut set: impl FnMut(T) -> bool,
    ) -> Result<(), &'static str> {
        if observe() != Some(old) { return Err("Display changed; no setting applied."); }
        if old == new { return Ok(()); }
        let acknowledged = set(new);
        let after = observe();
        if acknowledged && after == Some(new) { return Ok(()); }
        if after == Some(old) { return Err("Display change rejected; previous setting retained."); }
        if after != Some(new) { return Err("Display changed or disappeared; restoration could not be verified."); }
        let _ack = set(old);
        if observe() == Some(old) { Err("Display change failed; previous setting restored.") }
        else { Err("Display change failed; previous setting could not be verified.") }
    }

    #[cfg(target_os = "linux")]
    fn sway(args: &[&str]) -> Option<serde_json::Value> {
        if !super::super::dock_profile::live_dock_session() { return None; }
        let rt = tokio::runtime::Handle::try_current().ok()?;
        let mut cmd = tokio::process::Command::new("swaymsg");
        cmd.args(args).kill_on_drop(true);
        let reply = rt.block_on(async { tokio::time::timeout(std::time::Duration::from_secs(3), cmd.output()).await }).ok()?.ok()?;
        if !reply.status.success() || reply.stdout.len() > 2 * 1024 * 1024 { return None; }
        serde_json::from_slice(&reply.stdout).ok()
    }

    // Read-only Settings evidence. Keep the raw reply until duplicate
    // connectors (including inactive twins) and advertised timings have
    // been checked. The property transaction parser remains independent.
    pub(crate) fn settings_outputs(raw: &serde_json::Value) -> (Vec<Output>, Vec<Identity>) {
        use super::super::panel_refresh;
        let outputs = parse(raw);
        let confirmed = outputs.iter().filter_map(|out| {
            let panel = panel_refresh::unique_active_sway_output(raw.as_array()?, &out.id.0)?;
            if out.power != Some(true) { return None; }
            let (w,h,mhz) = out.mode?;
            if w > 32768 || h > 32768 || mhz > 1_000_000 { return None; }
            if out.id.0 == "DSI-1" && ((w,h) != (panel_refresh::ODIN3_NATIVE_WIDTH, panel_refresh::ODIN3_NATIVE_HEIGHT)
                || panel_refresh::OdinRefreshRate::from_mhz(mhz).is_none()) {
                return None;
            }
            if let Some(modes) = panel.get("modes")
                && !modes.as_array()?.iter().any(|mode|
                    mode["width"].as_u64() == Some(u64::from(w))
                    && mode["height"].as_u64() == Some(u64::from(h))
                    && mode["refresh"].as_u64() == Some(u64::from(mhz)))
            {
                return None;
            }
            Some(out.id.clone())
        }).collect();
        (outputs, confirmed)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn settings_snapshot() -> (Vec<Output>, Vec<Identity>) {
        dock_profile::sway_outputs().ok().as_ref().map(settings_outputs).unwrap_or_default()
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn snapshot() -> Vec<Output> {
        dock_profile::sway_outputs().ok().as_ref().map(parse).unwrap_or_default()
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn apply(id: &Identity, old: Property, new: Property) -> Result<(), &'static str> {
        if super::super::panel_refresh::validate_sway_output_name(&id.0).is_err()
            || !(id.0 == "DSI-1" || super::super::dock_profile::is_external_connector_name(&id.0))
        { return Err("Display identity is unavailable."); }
        if id.0 != "DSI-1" && id.1.iter().all(|s| s.trim().is_empty() || s == "Unknown") {
            return Err("External display identity is unavailable.");
        }
        if matches!(new, Property::Vrr(true)) && !snapshot().iter().any(|o| &o.id == id && o.vrr_capable) {
            return Err("VRR capability is not confirmed for this output.");
        }
        change(old, new, || {
            let all = snapshot();
            let mut matches = all.iter().filter(|out| &out.id == id);
            let current = matches.next()?;
            let value = old.read(current);
            if matches.next().is_some() { None } else { value }
        }, |property| {
            let (key,val) = match property {
                Property::Rotation(r) if ROTATIONS.contains(&r) => ("transform",r),
                Property::Vrr(v) => ("adaptive_sync",if v {"on"} else {"off"}),
                _ => return false,
            };
            sway(&["-r", "--", "output", &id.0, key, val]).is_some_and(|r|
                r.as_array().is_some_and(|a| a.len() == 1 && a[0]["success"].as_bool() == Some(true)))
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::cell::Cell;
        #[test]
        fn readout_distinguishes_unknown_from_supported_vrr_off() {
            let rows = parse(&serde_json::json!([
                {"name":"DSI-1","active":true,"transform":"90","scale":1.5,"current_mode":{"width":1080,"height":1920,"refresh":59940}},
                {"name":"DP-2","active":true,"adaptive_sync_status":"disabled"},
                {"name":"HDMI-A-1","active":false,"adaptive_sync_status":"enabled"}]));
            assert_eq!(rows.len(),2);
            assert_eq!(rows[0].mode,Some((1080,1920,59940)));
            assert_eq!(rows[0].rotation,Some("90")); assert_eq!(rows[0].vrr,None);
            assert_eq!(rows[1].vrr,Some(false));
            assert!(!rows[1].vrr_capable); // disabled is not capability evidence
        }
        #[test]
        fn w50_live_output_power_is_same_reply_and_unknown_is_not_true() {
            let rows = parse(&serde_json::json!([
                {"name":"DSI-1","active":true,"power":true},
                {"name":"DP-1","active":true,"power":false},
                {"name":"DP-2","active":true},
                {"name":"DP-3","active":true,"power":"true"},
                {"name":"DP-4","active":false,"power":true}
            ]));
            // Existing filtering remains exactly active supported outputs.
            assert_eq!(rows.len(), 4);
            assert_eq!(rows.iter().map(|row| row.power).collect::<Vec<_>>(),
                [Some(true), Some(false), None, None]);
        }
        #[test]
        fn w08_external_image_readback_uses_live_mode_scale_and_available_filter() {
            let fixture = |name: &str, serial: &str, scale: f64, filter: Option<&str>| {
                serde_json::json!({"name":name,"serial":serial,"active":true,
                    "current_mode":{"width":3840,"height":2160,"refresh":59940},
                    "scale":scale,"scale_filter":filter})
            };
            let auto = ActiveOutputPlan {
                mode_state: dock_profile::DockMode::Docked { connector_id: "DP-1".into() },
                connector_id: "DP-1".into(),
                display_mode: dock_profile::DisplayMode::new(3840,2160,60),
                scaling: ScalingMode::Auto,
                audio_sink: String::new(),
                auto_hdr_preserved: true,
            };
            let id = Identity("DP-1".into(), ["".into(), "".into(), "serial-A".into()]);
            let correct = fixture("DP-1", "serial-A", 2.0, Some("nearest"));
            let mut handheld = auto.clone();
            handheld.connector_id = "DSI-1".into();
            handheld.mode_state = dock_profile::DockMode::Handheld;
            let panel = parse(&serde_json::json!([fixture("DSI-1", "serial-A", 2.0, Some("nearest"))]));
            assert_eq!(panel[0].image_scale_for(&handheld), None);
            assert_eq!(panel[0].image_scale_for(&auto), None);
            for (sample, expected) in [
                (correct.clone(), Some(2.0)),
                (fixture("DP-1", "serial-A", 2.0, None), Some(2.0)),
                (fixture("DP-1", "serial-A", 2.0, Some("linear")), None),
                (fixture("DP-1", "serial-A", 1.0, Some("nearest")), None),
                (fixture("DP-1", "serial-B", 2.0, Some("nearest")), None),
                (fixture("DSI-1", "serial-A", 2.0, Some("nearest")), None),
            ] {
                let outputs = parse(&serde_json::json!([sample]));
                assert_eq!(unique_image_output(&outputs, &id).and_then(|o| o.image_scale_for(&auto)), expected);
            }
            let prior = parse(&serde_json::json!([fixture("DP-1", "serial-A", 1.0, Some("nearest"))]));
            let applied = parse(&serde_json::json!([correct.clone()]));
            assert!(applied[0].may_restore_image(&prior[0], &auto));
            assert!(prior[0].may_restore_image(&prior[0], &auto));
            let mut third_party = applied[0].clone();
            third_party.scale = Some(1.75);
            assert!(!third_party.may_restore_image(&prior[0], &auto));
            third_party = applied[0].clone();
            third_party.id.1[2] = "serial-B".into();
            assert!(!third_party.may_restore_image(&prior[0], &auto));
            third_party = applied[0].clone();
            third_party.mode = Some((3840, 2160, 60000));
            assert!(!third_party.may_restore_image(&prior[0], &auto));
            let outputs = parse(&serde_json::json!([correct, fixture("DP-1", "serial-B", 2.0, None)]));
            assert!(unique_image_output(&outputs, &id).is_none());
        }

        #[test]
        fn denied_receipt_after_mutation_restores_and_verifies_prior_value() {
            let old=Property::Rotation("90"); let new=Property::Rotation("normal");
            let value=Cell::new(old);
            let result=change(old,new,||Some(value.get()),|v|{value.set(v); v==old});
            assert_eq!(result,Err("Display change failed; previous setting restored."));
            assert_eq!(value.get(),old);
        }
        #[test]
        fn disappeared_display_is_never_written_and_unknown_result_is_not_success() {
            let old=Property::Vrr(false); let new=Property::Vrr(true);
            let writes=Cell::new(0);
            assert!(change(old,new,||None,|_|{writes.set(1);true}).is_err());
            assert_eq!(writes.get(),0);
            let mut observations=[Some(old),None].into_iter();
            assert!(change(old,new,||observations.next().flatten(),|_|{writes.set(writes.get()+1);true}).is_err());
            assert_eq!(writes.get(),1);
        }
    }
}

// ============================================================================
// Output-Scoped Managed Native G22 HDR Mapping Preferences (Phase 1)
// ============================================================================

/// Color settings store shared with `DisplayColorPersist` via field-level CAS,
/// preserving SDR `color_settings` and `night_mode` without modifying them.
pub(crate) const DISPLAY_HDR_MAPPING_FILENAME: &str = "display-color.json";
pub(crate) const HDR_MAPPING_SCHEMA_VERSION: u8 = 1;
pub(crate) const ODIN_INTERNAL_AUTO_SDR_CONNECTOR: &str = "DSI-1";
pub(crate) const ODIN_INTERNAL_AUTO_SDR_PIPELINE: &str = "odin-native-g22-auto-sdr";

/// Reviewed Phase-1 built-in native G22 Auto-HDR mapping IDs.
/// Arbitrary EV/mid/sat/shoulder vectors have no reviewed compositor/table
/// contract and remain strictly preview-only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ManagedHdrMappingId {
    #[default]
    Stock,
    SoftHighlights,
}

#[allow(dead_code)]
impl ManagedHdrMappingId {
    pub(crate) const fn wire_id(self) -> u8 {
        match self {
            Self::Stock => 0,
            Self::SoftHighlights => 1,
        }
    }

    pub(crate) const fn from_wire_id(id: u8) -> Option<Self> {
        match id {
            0 => Some(Self::Stock),
            1 => Some(Self::SoftHighlights),
            _ => None,
        }
    }

    /// Non-zero decimal profile argument for Sway's `G22_SET1` wire protocol.
    #[allow(dead_code)]
    pub(crate) const fn protocol_arg(self) -> u8 {
        self.wire_id() + 1
    }

    #[allow(dead_code)]
    pub(crate) const fn token(self) -> &'static str {
        match self {
            Self::Stock => "g22-auto:neutral",
            Self::SoftHighlights => "g22-auto:soft-highlights",
        }
    }

    #[allow(dead_code)]
    pub(crate) fn from_token(token: &str) -> Option<Self> {
        match token {
            "g22-auto:neutral" => Some(Self::Stock),
            "g22-auto:soft-highlights" => Some(Self::SoftHighlights),
            _ => None,
        }
    }

    #[allow(dead_code)]
    pub(crate) const fn steps(self) -> [usize; 4] {
        match self {
            Self::Stock => [8, 2, 4, 0],
            Self::SoftHighlights => [6, 2, 4, 7],
        }
    }

    /// Only exact reviewed Phase-1 presets map to a persistable/runtime ID.
    /// Any custom EV/mid/sat/shoulder slider combination returns `None`.
    pub(crate) const fn from_steps(steps: [usize; 4]) -> Option<Self> {
        match steps {
            [8, 2, 4, 0] => Some(Self::Stock),
            [6, 2, 4, 7] => Some(Self::SoftHighlights),
            _ => None,
        }
    }
}

/// Output identity key for persisted HDR mapping preferences.
/// Phase 1 admits ONLY the managed native Odin internal `DSI-1` `AUTO_SDR` path;
/// PQ outputs, external connectors, virtual displays, and unknown paths are no-ops.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct HdrOutputIdentity {
    pub connector: String,
    pub pipeline: String,
}

#[allow(dead_code)]
impl HdrOutputIdentity {
    pub(crate) fn odin_internal_auto_sdr() -> Self {
        Self {
            connector: ODIN_INTERNAL_AUTO_SDR_CONNECTOR.to_owned(),
            pipeline: ODIN_INTERNAL_AUTO_SDR_PIPELINE.to_owned(),
        }
    }

    #[cfg(test)]
    pub(crate) fn new(connector: &str, pipeline: &str) -> Self {
        Self {
            connector: connector.to_owned(),
            pipeline: pipeline.to_owned(),
        }
    }

    pub(crate) fn storage_key(&self) -> Option<String> {
        (self.connector == ODIN_INTERNAL_AUTO_SDR_CONNECTOR
            && self.pipeline == ODIN_INTERNAL_AUTO_SDR_PIPELINE)
            .then(|| format!("{}:{}", self.connector, self.pipeline))
    }

    pub(crate) fn is_managed_odin_internal_auto_sdr(&self) -> bool {
        self.storage_key().is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SavedHdrMapping {
    pub version: u8,
    pub mapping: ManagedHdrMappingId,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct HdrMappingPreferences {
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub hdr_mappings: std::collections::BTreeMap<String, SavedHdrMapping>,
}

#[allow(dead_code)]
impl HdrMappingPreferences {
    fn validate(&self) -> std::io::Result<()> {
        use std::io::{Error, ErrorKind};
        if self.hdr_mappings.len() > 16 {
            return Err(Error::new(ErrorKind::InvalidData, "too many HDR mapping entries"));
        }
        for (key, entry) in &self.hdr_mappings {
            if key.is_empty()
                || key.len() > 96
                || !key.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
                || entry.version != HDR_MAPPING_SCHEMA_VERSION
            {
                return Err(Error::new(ErrorKind::InvalidData, "invalid HDR mapping preference entry"));
            }
        }
        Ok(())
    }

    pub(crate) fn mapping_for(&self, identity: &HdrOutputIdentity) -> Option<ManagedHdrMappingId> {
        let key = identity.storage_key()?;
        Some(self.hdr_mappings.get(&key).map_or(ManagedHdrMappingId::Stock, |entry| entry.mapping))
    }

    fn with_mapping(&self, identity: &HdrOutputIdentity, mapping: ManagedHdrMappingId) -> Option<Self> {
        let key = identity.storage_key()?;
        let mut next = self.clone();
        if mapping == ManagedHdrMappingId::Stock {
            next.hdr_mappings.remove(&key);
        } else {
            next.hdr_mappings.insert(
                key,
                SavedHdrMapping { version: HDR_MAPPING_SCHEMA_VERSION, mapping },
            );
        }
        Some(next)
    }
}

/// Strictly read per-output HDR mapping preferences from an owner-private JSON file.
/// Missing file returns empty defaults (`Stock`); symlinks, oversized files,
/// non-object JSON, unknown fields, or unsupported versions fail closed.
#[allow(dead_code)]
pub(crate) fn read_hdr_mapping_preferences_at(path: &Path) -> std::io::Result<HdrMappingPreferences> {
    use std::io::{Error, ErrorKind, Read};
    let meta = match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(HdrMappingPreferences::default()),
        result => result?,
    };
    if !meta.is_file() || meta.len() > PREFERENCE_FILE_LIMIT {
        return Err(Error::new(ErrorKind::InvalidData, "invalid HDR mapping preference file"));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    std::fs::File::open(path)?.take(PREFERENCE_FILE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > PREFERENCE_FILE_LIMIT {
        return Err(Error::new(ErrorKind::InvalidData, "HDR mapping preference file exceeds limit"));
    }
    let raw: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|error| Error::new(ErrorKind::InvalidData, error))?;
    if !raw.is_object() {
        return Err(Error::new(ErrorKind::InvalidData, "HDR mapping preference document must be an object"));
    }
    let prefs: HdrMappingPreferences = serde_json::from_value(raw)
        .map_err(|error| Error::new(ErrorKind::InvalidData, error))?;
    prefs.validate()?;
    Ok(prefs)
}

#[allow(dead_code)]
pub(crate) fn read_hdr_mapping_preference_at(
    path: &Path,
    identity: &HdrOutputIdentity,
) -> std::io::Result<ManagedHdrMappingId> {
    if !identity.is_managed_odin_internal_auto_sdr() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "HDR mapping preference requires managed internal AUTO_SDR output identity",
        ));
    }
    let prefs = read_hdr_mapping_preferences_at(path)?;
    prefs.mapping_for(identity).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "unsupported HDR output identity")
    })
}

/// Atomically persist a reviewed built-in HDR mapping preference for `identity`
/// with CAS conflict rejection and verified readback. Never modifies SDR
/// `color_settings` or `night_mode`, and rejects unsupported output identities.
#[allow(dead_code)]
pub(crate) fn commit_hdr_mapping_preference_at(
    path: &Path,
    identity: &HdrOutputIdentity,
    expected: ManagedHdrMappingId,
    desired: ManagedHdrMappingId,
) -> std::io::Result<ManagedHdrMappingId> {
    use std::io::{Error, ErrorKind};
    if !identity.is_managed_odin_internal_auto_sdr() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "HDR mapping preference requires managed internal AUTO_SDR output identity",
        ));
    }
    let current = read_hdr_mapping_preferences_at(path)?;
    let observed_before = current
        .mapping_for(identity)
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "unsupported HDR output identity"))?;
    if observed_before != expected {
        return Err(Error::new(ErrorKind::WouldBlock, "HDR mapping preference changed"));
    }
    let next = current
        .with_mapping(identity, desired)
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "unsupported HDR output identity"))?;
    if next == current {
        return Ok(desired);
    }
    let merged = persist_preference_fields(path, &current, &next, HdrMappingPreferences::default())?;
    merged.validate()?;
    let readback = read_hdr_mapping_preference_at(path, identity)?;
    if readback != desired || merged.mapping_for(identity) != Some(desired) {
        return Err(Error::new(ErrorKind::InvalidData, "HDR mapping preference readback mismatch"));
    }
    Ok(readback)
}

#[allow(dead_code)]
pub(crate) fn read_hdr_mapping_preference(identity: &HdrOutputIdentity) -> std::io::Result<ManagedHdrMappingId> {
    let path = client::store::config_dir().join(DISPLAY_HDR_MAPPING_FILENAME);
    read_hdr_mapping_preference_at(&path, identity)
}

#[allow(dead_code)]
pub(crate) fn commit_hdr_mapping_preference(
    identity: &HdrOutputIdentity,
    expected: ManagedHdrMappingId,
    desired: ManagedHdrMappingId,
) -> std::io::Result<ManagedHdrMappingId> {
    let path = client::store::config_dir().join(DISPLAY_HDR_MAPPING_FILENAME);
    commit_hdr_mapping_preference_at(&path, identity, expected, desired)
}

#[cfg(test)]
mod hdr_mapping_preference_tests {
    use super::*;

    #[test]
    fn hdr_mapping_persists_by_output_identity_with_atomic_readback_and_preserves_sdr() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DISPLAY_HDR_MAPPING_FILENAME);
        let odin = HdrOutputIdentity::odin_internal_auto_sdr();

        // Seed realistic SDR color_settings and night_mode in display-color.json.
        let initial = serde_json::json!({
            "color_settings": {
                "preset": "custom",
                "vibrancy": 1.25,
                "temperature_k": 5800
            },
            "night_mode": {
                "enabled": true,
                "use_schedule": true,
                "schedule": { "start_minute": 1320, "end_minute": 420 },
                "color_temp_kelvin": 3500
            }
        });
        save_json_atomic_private(&path, &serde_json::to_string_pretty(&initial).unwrap()).unwrap();

        assert_eq!(read_hdr_mapping_preference_at(&path, &odin).unwrap(), ManagedHdrMappingId::Stock);
        assert_eq!(
            commit_hdr_mapping_preference_at(
                &path,
                &odin,
                ManagedHdrMappingId::Stock,
                ManagedHdrMappingId::SoftHighlights,
            )
            .unwrap(),
            ManagedHdrMappingId::SoftHighlights
        );

        // Reopen readback confirms SoftHighlights while SDR & Night Mode stay identical.
        assert_eq!(
            read_hdr_mapping_preference_at(&path, &odin).unwrap(),
            ManagedHdrMappingId::SoftHighlights
        );
        let doc: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(doc["color_settings"], initial["color_settings"]);
        assert_eq!(doc["night_mode"], initial["night_mode"]);
        assert_eq!(
            doc["hdr_mappings"]["DSI-1:odin-native-g22-auto-sdr"],
            serde_json::json!({ "version": 1, "mapping": "soft-highlights" })
        );

        // Stale CAS expected value is rejected without mutating disk.
        let err = commit_hdr_mapping_preference_at(
            &path,
            &odin,
            ManagedHdrMappingId::Stock,
            ManagedHdrMappingId::SoftHighlights,
        )
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);

        // Reverting to Stock clears the HDR entry and never touches SDR or Night Mode.
        assert_eq!(
            commit_hdr_mapping_preference_at(
                &path,
                &odin,
                ManagedHdrMappingId::SoftHighlights,
                ManagedHdrMappingId::Stock,
            )
            .unwrap(),
            ManagedHdrMappingId::Stock
        );
        assert_eq!(read_hdr_mapping_preference_at(&path, &odin).unwrap(), ManagedHdrMappingId::Stock);
        let reverted: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(reverted["color_settings"], initial["color_settings"]);
        assert_eq!(reverted["night_mode"], initial["night_mode"]);
        assert!(reverted.get("hdr_mappings").is_none());
    }

    #[test]
    fn hdr_mapping_rejects_external_pq_unknown_identities_and_corrupt_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DISPLAY_HDR_MAPPING_FILENAME);
        let odin = HdrOutputIdentity::odin_internal_auto_sdr();

        for unsupported in [
            HdrOutputIdentity::new("DP-1", ODIN_INTERNAL_AUTO_SDR_PIPELINE),
            HdrOutputIdentity::new("HDMI-A-1", ODIN_INTERNAL_AUTO_SDR_PIPELINE),
            HdrOutputIdentity::new("HEADLESS-1", ODIN_INTERNAL_AUTO_SDR_PIPELINE),
            HdrOutputIdentity::new("DSI-1", "standard-pq"),
            HdrOutputIdentity::new("DSI-1", "native-pq"),
            HdrOutputIdentity::new("DSI-1", "unknown"),
            HdrOutputIdentity::new("", ""),
        ] {
            assert!(!unsupported.is_managed_odin_internal_auto_sdr());
            assert_eq!(
                read_hdr_mapping_preference_at(&path, &unsupported).unwrap_err().kind(),
                std::io::ErrorKind::InvalidInput
            );
            assert_eq!(
                commit_hdr_mapping_preference_at(
                    &path,
                    &unsupported,
                    ManagedHdrMappingId::Stock,
                    ManagedHdrMappingId::SoftHighlights,
                )
                .unwrap_err()
                .kind(),
                std::io::ErrorKind::InvalidInput
            );
        }
        assert!(!path.exists(), "unsupported identities must never create or write files");

        // Custom EV vectors are strictly preview-only, never mapped to a reviewed ID.
        assert_eq!(ManagedHdrMappingId::from_steps([8, 2, 4, 0]), Some(ManagedHdrMappingId::Stock));
        assert_eq!(ManagedHdrMappingId::from_steps([6, 2, 4, 7]), Some(ManagedHdrMappingId::SoftHighlights));
        assert_eq!(ManagedHdrMappingId::from_steps([10, 2, 4, 7]), None);
        assert_eq!(ManagedHdrMappingId::from_steps([6, 3, 4, 7]), None);
        assert_eq!(ManagedHdrMappingId::from_steps([6, 2, 5, 7]), None);
        assert_eq!(ManagedHdrMappingId::from_steps([6, 2, 4, 12]), None);

        // Malformed, wrong-version, unknown-field, or custom-vector JSON fails closed without overwrite.
        for bad in [
            "{malformed",
            "[]",
            r#"{"hdr_mappings":{"DSI-1:odin-native-g22-auto-sdr":{"version":2,"mapping":"soft-highlights"}}}"#,
            r#"{"hdr_mappings":{"DSI-1:odin-native-g22-auto-sdr":{"version":1,"mapping":"custom-ev"}}}"#,
            r#"{"hdr_mappings":{"DSI-1:odin-native-g22-auto-sdr":{"version":1,"mapping":"soft-highlights","ev":0.5}}}"#,
        ] {
            std::fs::write(&path, bad).unwrap();
            assert_eq!(
                read_hdr_mapping_preference_at(&path, &odin).unwrap_err().kind(),
                std::io::ErrorKind::InvalidData,
                "{bad}"
            );
            assert!(
                commit_hdr_mapping_preference_at(
                    &path,
                    &odin,
                    ManagedHdrMappingId::Stock,
                    ManagedHdrMappingId::SoftHighlights,
                )
                .is_err(),
                "{bad}"
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
        }
    }
}

#[cfg(test)]
mod m56j_live_scale_tests {
    use super::*;

    #[test]
    fn live_refresh_keeps_verified_scale_until_a_real_document_resets_it() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let path = root.join("accessibility.json");
        let ctx = egui::Context::default();
        let read = |allow_first_use| {
            let (key, observed) = observe_scale_document(root, false)?;
            resolve_live_scale_observation(&ctx, key, observed, allow_first_use)
        };
        // The missing file on first paint is not created or mistaken for
        // a persisted post-save readback, even in the same egui frame.
        let mut live = read(true).unwrap();
        assert_eq!(live, AccessibilityConfig::default());
        assert!(!path.exists());
        assert_eq!(read(false).unwrap_err().kind(), std::io::ErrorKind::NotFound);
        std::fs::write(&path, r#"{"ui_text_scale_pct":145,"ui_view_scale":{"manual":1.35},"future":{"keep":7}}"#).unwrap();
        live = read(true).unwrap();
        let confirmed = live.clone();
        assert_eq!(confirmed.ui_text_scale_pct, 145);
        assert_eq!(confirmed.ui_view_scale, Some(ViewScalePreference::Manual(1.35)));
        std::fs::remove_file(&path).unwrap();
        for allow_first_use in [true, false] {
            assert_eq!(read(allow_first_use).unwrap_err().kind(), std::io::ErrorKind::NotFound);
            if let Ok(cfg) = read(allow_first_use) { live = cfg; }
            assert_eq!(live, confirmed);
        }
        for invalid in [b"{".as_slice(), b"x", b"{\"ui_text_scale_pct\":\"unset\"}"] {
            std::fs::write(&path, invalid).unwrap();
            assert_eq!(read(false).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
            if let Ok(cfg) = read(true) { live = cfg; }
            assert_eq!(live, confirmed);
        }
        std::fs::write(&path, br#"{"ui_text_scale_pct":100,"future":{"keep":7}}"#).unwrap();
        live = read(false).unwrap();
        assert_eq!(live.ui_text_scale_pct, 100);
        assert_eq!(live.ui_view_scale, None);
        assert_eq!(view_scale_preference(&live, 1.25), Some(ViewScalePreference::Manual(1.25)));
        let json: serde_json::Value = serde_json::from_str(&live.to_json_pretty().unwrap()).unwrap();
        assert_eq!(json["future"]["keep"], 7);
        // A valid legacy {} is an explicit document with defaults. Later
        // absence cannot masquerade as another successful read of those values.
        std::fs::write(&path, b"{}").unwrap();
        assert_eq!(read(false).unwrap(), AccessibilityConfig::default());
        std::fs::remove_file(&path).unwrap();
        assert_eq!(read(true).unwrap_err().kind(), std::io::ErrorKind::NotFound);
        let other = tempfile::tempdir().unwrap();
        let (key, value) = observe_scale_document(other.path(), false).unwrap();
        assert_eq!(resolve_live_scale_observation(&ctx, key, value, true).unwrap(), AccessibilityConfig::default());
    }
}
