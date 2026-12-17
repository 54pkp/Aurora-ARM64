//! Handheld power ergonomics for Big Picture / Steam Deck Game Mode:
//!
//! 1. **Accurate Battery & Charging Telemetry / ETA**: parses Linux / Qualcomm
//!    `/sys/class/power_supply/*` readings (`status`, `capacity`, `voltage_now`,
//!    `current_now`, `charge_now`/`energy_now`, `charge_full`/`energy_full`,
//!    `temp`, `power_now`), filters spurious full-battery power spikes (such as
//!    Qualcomm `qcom-battmgr` reporting `72 W` or `u32::MAX` when `Full`), and
//!    computes clean wattage + localized remaining time estimates (`zh-CN` / `en`).
//! 2. **Auto-Dim & Auto-Sleep Idle Policy**: separate AC vs Battery dim/sleep
//!    timeout presets (`Disabled` / `5m` / `10m` / `15m` / `30m`) with strict
//!    Steam Deck Game Mode inhibitors (active game, active download, media/trailer
//!    playback, and controller/touch/keyboard input).

#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

// ============================================================================
// Localization helper
// ============================================================================

/// Display locale for battery ETA and timeout labels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PolicyLocale {
    #[default]
    ZhCn,
    En,
}

impl PolicyLocale {
    /// Resolve locale from a BCP-47 language tag (e.g. `"zh-CN"`, `"en-US"`).
    pub(crate) fn from_lang_tag(tag: &str) -> Self {
        if tag.trim().to_ascii_lowercase().starts_with("zh") {
            Self::ZhCn
        } else {
            Self::En
        }
    }
}

// ============================================================================
// Part 1: Accurate Battery / Charging Telemetry & ETA
// ============================================================================

/// Maximum plausible battery power on a handheld (150 W in microwatts).
/// Readings above this threshold are treated as PMIC/driver glitches.
const MAX_PLAUSIBLE_POWER_UW: u64 = 150_000_000;
/// Minimum non-zero power (0.05 W in microwatts) below which wattage is treated as 0 W.
const MIN_SIGNIFICANT_POWER_UW: u64 = 50_000;
/// Minimum power (0.2 W in microwatts) required to compute a meaningful ETA.
const MIN_ETA_POWER_UW: u64 = 200_000;
/// Maximum plausible current (30 A in microamps).
const MAX_PLAUSIBLE_CURRENT_UA: u64 = 30_000_000;
/// Plausible pack voltage range (1.0 V ..= 30.0 V in microvolts).
const MIN_PLAUSIBLE_VOLTAGE_UV: u64 = 1_000_000;
const MAX_PLAUSIBLE_VOLTAGE_UV: u64 = 30_000_000;
/// Plausible ETA range (1 minute ..= 7 days in seconds).
const MAX_PLAUSIBLE_ETA_SECS: u64 = 7 * 24 * 3600;
/// Plausible battery temperature range in tenths of °C (-40.0 °C ..= 120.0 °C).
const MIN_PLAUSIBLE_TEMP_TENTHS_C: i32 = -400;
const MAX_PLAUSIBLE_TEMP_TENTHS_C: i32 = 1200;

/// Normalized Linux `power_supply/status` value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum BatteryStatus {
    Charging,
    Discharging,
    Full,
    NotCharging,
    #[default]
    Unknown,
}

impl BatteryStatus {
    /// Parse a Linux sysfs `status` string (case-insensitive).
    pub(crate) fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "charging" => Self::Charging,
            "discharging" => Self::Discharging,
            "full" => Self::Full,
            "not charging" => Self::NotCharging,
            _ => Self::Unknown,
        }
    }
}

/// Raw string readings from a single `/sys/class/power_supply/<dev>` directory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RawPowerSupply {
    pub status: Option<String>,
    pub capacity: Option<String>,
    pub voltage_now: Option<String>,
    pub current_now: Option<String>,
    pub power_now: Option<String>,
    pub charge_now: Option<String>,
    pub charge_full: Option<String>,
    pub energy_now: Option<String>,
    pub energy_full: Option<String>,
    pub temp: Option<String>,
    /// Optional external AC/USB adapter presence detected from sibling supplies.
    pub ac_online: Option<bool>,
}

impl RawPowerSupply {
    /// Construct from a map of sysfs attribute names (lowercase or `POWER_SUPPLY_*` uevent keys).
    pub(crate) fn from_map(map: &HashMap<String, String>) -> Self {
        let get = |lower: &str, uevent: &str| -> Option<String> {
            map.get(lower)
                .or_else(|| map.get(uevent))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        Self {
            status: get("status", "POWER_SUPPLY_STATUS"),
            capacity: get("capacity", "POWER_SUPPLY_CAPACITY"),
            voltage_now: get("voltage_now", "POWER_SUPPLY_VOLTAGE_NOW"),
            current_now: get("current_now", "POWER_SUPPLY_CURRENT_NOW"),
            power_now: get("power_now", "POWER_SUPPLY_POWER_NOW"),
            charge_now: get("charge_now", "POWER_SUPPLY_CHARGE_NOW"),
            charge_full: get("charge_full", "POWER_SUPPLY_CHARGE_FULL"),
            energy_now: get("energy_now", "POWER_SUPPLY_ENERGY_NOW"),
            energy_full: get("energy_full", "POWER_SUPPLY_ENERGY_FULL"),
            temp: get("temp", "POWER_SUPPLY_TEMP"),
            ac_online: None,
        }
    }
}

/// Clean, spike-filtered battery telemetry and ETA snapshot.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct BatteryTelemetry {
    /// Normalized charging state.
    pub status: BatteryStatus,
    /// Battery percentage `0..=100`.
    pub capacity_percent: Option<u8>,
    /// Whether external AC/USB power is connected.
    pub on_ac_power: bool,
    /// Clean non-negative power magnitude in watts (`0.0` when `Full` or `NotCharging`).
    pub power_watts: Option<f32>,
    /// Pack voltage in volts (e.g. `4.18` V or `7.72` V).
    pub voltage_volts: Option<f32>,
    /// Pack temperature in degrees Celsius (e.g. `34.5` °C).
    pub temperature_c: Option<f32>,
    /// Estimated remaining seconds until empty (discharging) or full (charging).
    pub eta_seconds: Option<u64>,
}

impl BatteryTelemetry {
    /// Parse and sanitize raw `/sys/class/power_supply/*` readings.
    ///
    /// Guarantees:
    /// - When `status == Full` (or `NotCharging` at full/passthrough), spurious PMIC
    ///   power spikes (e.g. `72 W` or `u32::MAX` wraparound) are filtered out and
    ///   `power_watts` reports `Some(0.0)` with `eta_seconds == None`.
    /// - Unreasonable power/current/voltage/temperature sentinels are discarded.
    pub(crate) fn from_raw(raw: &RawPowerSupply) -> Self {
        let status = raw
            .status
            .as_deref()
            .map(BatteryStatus::parse)
            .unwrap_or(BatteryStatus::Unknown);

        let capacity_percent = raw
            .capacity
            .as_deref()
            .and_then(|s| s.trim().parse::<u16>().ok())
            .filter(|&c| c <= 100)
            .map(|c| c as u8);

        let on_ac_power = raw.ac_online.unwrap_or_else(|| {
            matches!(
                status,
                BatteryStatus::Charging | BatteryStatus::Full | BatteryStatus::NotCharging
            )
        });

        let voltage_uv = raw
            .voltage_now
            .as_deref()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .filter(|&uv| (MIN_PLAUSIBLE_VOLTAGE_UV..=MAX_PLAUSIBLE_VOLTAGE_UV).contains(&uv));

        let voltage_volts = voltage_uv.map(|uv| (uv as f64 / 1_000_000.0) as f32);

        let temperature_c = raw
            .temp
            .as_deref()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .filter(|&t| (MIN_PLAUSIBLE_TEMP_TENTHS_C..=MAX_PLAUSIBLE_TEMP_TENTHS_C).contains(&t))
            .map(|t| t as f32 / 10.0);

        // Full and NotCharging states must never report spurious power spikes (e.g. 72 W on qcom-battmgr).
        if matches!(status, BatteryStatus::Full | BatteryStatus::NotCharging) {
            return Self {
                status,
                capacity_percent,
                on_ac_power,
                power_watts: Some(0.0),
                voltage_volts,
                temperature_c,
                eta_seconds: None,
            };
        }

        // Only compute active power & ETA when actively Charging or Discharging.
        if !matches!(status, BatteryStatus::Charging | BatteryStatus::Discharging) {
            return Self {
                status,
                capacity_percent,
                on_ac_power,
                power_watts: None,
                voltage_volts,
                temperature_c,
                eta_seconds: None,
            };
        }

        let current_ua = parse_plausible_current_ua(raw.current_now.as_deref());
        let power_uw = compute_plausible_power_uw(raw.power_now.as_deref(), current_ua, voltage_uv);

        let power_watts = power_uw.map(|uw| {
            if uw < MIN_SIGNIFICANT_POWER_UW {
                0.0
            } else {
                // Round to 0.1 W precision for clean UI display.
                let tenths = ((uw as f64 / 100_000.0).round()) as u64;
                tenths as f32 / 10.0
            }
        });

        let eta_seconds = compute_eta_seconds(
            status,
            raw,
            power_uw,
            current_ua,
            voltage_uv,
        );

        Self {
            status,
            capacity_percent,
            on_ac_power,
            power_watts,
            voltage_volts,
            temperature_c,
            eta_seconds,
        }
    }

    /// Format power wattage cleanly (`"0 W"` when zero/full, otherwise e.g. `"14.2 W"`).
    pub(crate) fn format_power(&self) -> Option<String> {
        let watts = self.power_watts?;
        if watts <= 0.05 {
            Some("0 W".to_string())
        } else {
            Some(format!("{watts:.1} W"))
        }
    }

    /// Format a localized status / ETA string for Quick Access and Power settings.
    ///
    /// Examples:
    /// - `Full`: `"已充满"` (zh-CN) / `"Full"` (en)
    /// - `Discharging`: `"预计可用 3 小时 20 分钟"` / `"Est. 3h 20m remaining"`
    /// - `Charging`: `"预计充满还需 45 分钟"` / `"Est. 45m until full"`
    pub(crate) fn format_eta(&self, locale: PolicyLocale) -> Option<String> {
        match self.status {
            BatteryStatus::Full => Some(match locale {
                PolicyLocale::ZhCn => "已充满".to_string(),
                PolicyLocale::En => "Full".to_string(),
            }),
            BatteryStatus::NotCharging => {
                let is_full = self.capacity_percent.is_some_and(|c| c >= 99);
                Some(match (locale, is_full) {
                    (PolicyLocale::ZhCn, true) => "已充满".to_string(),
                    (PolicyLocale::ZhCn, false) => "已接通电源".to_string(),
                    (PolicyLocale::En, true) => "Full".to_string(),
                    (PolicyLocale::En, false) => "Plugged in".to_string(),
                })
            }
            BatteryStatus::Discharging => {
                let secs = self.eta_seconds?;
                Some(format_duration_eta(secs, false, locale))
            }
            BatteryStatus::Charging => {
                let secs = self.eta_seconds?;
                Some(format_duration_eta(secs, true, locale))
            }
            BatteryStatus::Unknown => None,
        }
    }

    /// Corresponding power source for idle policy selection.
    pub(crate) fn power_source(&self) -> PowerSource {
        if self.on_ac_power {
            PowerSource::Ac
        } else {
            PowerSource::Battery
        }
    }
}

/// Parse `current_now` (µA), guarding against `u32::MAX` wraparound sentinels and
/// implausibly large currents. Sign is normalized via `unsigned_abs()` because
/// kernel drivers disagree on whether charging current is positive or negative.
fn parse_plausible_current_ua(raw: Option<&str>) -> Option<u64> {
    let val = raw?.trim().parse::<i64>().ok()?;
    let ua = val.unsigned_abs();
    if ua > MAX_PLAUSIBLE_CURRENT_UA {
        return None;
    }
    Some(ua)
}

/// Compute instantaneous power in microwatts from `power_now` (µW) or
/// `|current_now| (µA) * voltage_now (µV) / 1_000_000`.
fn compute_plausible_power_uw(
    raw_power_now: Option<&str>,
    current_ua: Option<u64>,
    voltage_uv: Option<u64>,
) -> Option<u64> {
    if let Some(raw_pw) = raw_power_now
        && let Ok(parsed) = raw_pw.trim().parse::<i64>()
    {
        let uw = parsed.unsigned_abs();
        if uw <= MAX_PLAUSIBLE_POWER_UW {
            return Some(uw);
        }
        // If power_now is a bogus spike, fall through to current * voltage.
    }

    let ua = current_ua?;
    let uv = voltage_uv?;
    let uw = (u128::from(ua) * u128::from(uv)) / 1_000_000;
    if uw > u128::from(MAX_PLAUSIBLE_POWER_UW) {
        return None;
    }
    u64::try_from(uw).ok()
}

/// Compute remaining time in seconds until empty (`Discharging`) or full (`Charging`).
fn compute_eta_seconds(
    status: BatteryStatus,
    raw: &RawPowerSupply,
    power_uw: Option<u64>,
    current_ua: Option<u64>,
    voltage_uv: Option<u64>,
) -> Option<u64> {
    let energy_now = parse_positive_u64(raw.energy_now.as_deref());
    let energy_full = parse_positive_u64(raw.energy_full.as_deref());
    let charge_now = parse_positive_u64(raw.charge_now.as_deref());
    let charge_full = parse_positive_u64(raw.charge_full.as_deref());

    let secs = match status {
        BatteryStatus::Discharging => {
            if let (Some(e_now), Some(p_uw)) = (energy_now, power_uw)
                && p_uw >= MIN_ETA_POWER_UW
            {
                Some((u128::from(e_now) * 3600) / u128::from(p_uw))
            } else if let (Some(c_now), Some(i_ua)) = (charge_now, current_ua)
                && i_ua > 0
                && power_uw.is_none_or(|p| p >= MIN_ETA_POWER_UW)
            {
                Some((u128::from(c_now) * 3600) / u128::from(i_ua))
            } else if let (Some(c_now), Some(v_uv), Some(p_uw)) =
                (charge_now, voltage_uv, power_uw)
                && p_uw >= MIN_ETA_POWER_UW
            {
                let e_now_uwh = (u128::from(c_now) * u128::from(v_uv)) / 1_000_000;
                Some((e_now_uwh * 3600) / u128::from(p_uw))
            } else {
                None
            }
        }
        BatteryStatus::Charging => {
            if let (Some(e_now), Some(e_full), Some(p_uw)) = (energy_now, energy_full, power_uw)
                && e_full > e_now
                && p_uw >= MIN_ETA_POWER_UW
            {
                let rem_uwh = e_full - e_now;
                Some((u128::from(rem_uwh) * 3600) / u128::from(p_uw))
            } else if let (Some(c_now), Some(c_full), Some(i_ua)) =
                (charge_now, charge_full, current_ua)
                && c_full > c_now
                && i_ua > 0
                && power_uw.is_none_or(|p| p >= MIN_ETA_POWER_UW)
            {
                let rem_uah = c_full - c_now;
                Some((u128::from(rem_uah) * 3600) / u128::from(i_ua))
            } else if let (Some(c_now), Some(c_full), Some(v_uv), Some(p_uw)) =
                (charge_now, charge_full, voltage_uv, power_uw)
                && c_full > c_now
                && p_uw >= MIN_ETA_POWER_UW
            {
                let rem_uwh = (u128::from(c_full - c_now) * u128::from(v_uv)) / 1_000_000;
                Some((rem_uwh * 3600) / u128::from(p_uw))
            } else {
                None
            }
        }
        _ => None,
    }?;

    let secs = u64::try_from(secs).ok()?;
    if secs == 0 || secs > MAX_PLAUSIBLE_ETA_SECS {
        return None;
    }
    Some(secs)
}

fn parse_positive_u64(raw: Option<&str>) -> Option<u64> {
    raw?.trim().parse::<u64>().ok().filter(|&v| v > 0)
}

fn format_duration_eta(secs: u64, charging: bool, locale: PolicyLocale) -> String {
    let total_mins = ((secs + 30) / 60).max(1);
    let hours = total_mins / 60;
    let mins = total_mins % 60;

    match (locale, charging, hours, mins) {
        (PolicyLocale::ZhCn, false, 0, m) => format!("预计可用 {m} 分钟"),
        (PolicyLocale::ZhCn, false, h, 0) => format!("预计可用 {h} 小时"),
        (PolicyLocale::ZhCn, false, h, m) => format!("预计可用 {h} 小时 {m} 分钟"),
        (PolicyLocale::ZhCn, true, 0, m) => format!("预计充满还需 {m} 分钟"),
        (PolicyLocale::ZhCn, true, h, 0) => format!("预计充满还需 {h} 小时"),
        (PolicyLocale::ZhCn, true, h, m) => format!("预计充满还需 {h} 小时 {m} 分钟"),
        (PolicyLocale::En, false, 0, m) => format!("Est. {m}m remaining"),
        (PolicyLocale::En, false, h, 0) => format!("Est. {h}h remaining"),
        (PolicyLocale::En, false, h, m) => format!("Est. {h}h {m}m remaining"),
        (PolicyLocale::En, true, 0, m) => format!("Est. {m}m until full"),
        (PolicyLocale::En, true, h, 0) => format!("Est. {h}h until full"),
        (PolicyLocale::En, true, h, m) => format!("Est. {h}h {m}m until full"),
    }
}

/// Read a small UTF-8 sysfs attribute file (trimmed, capped at 256 bytes).
fn read_sysfs_attr(dir: &Path, name: &str) -> Option<String> {
    use std::io::Read;
    let file = std::fs::File::open(dir.join(name)).ok()?;
    let mut buf = Vec::with_capacity(64);
    file.take(256).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8(buf).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Scan a Linux `/sys/class/power_supply`-compatible directory and return sanitized
/// telemetry for the primary system battery.
pub(crate) fn read_battery_telemetry_from_dir(power_supply_root: &Path) -> Option<BatteryTelemetry> {
    let entries = std::fs::read_dir(power_supply_root).ok()?;
    let mut ac_online: Option<bool> = None;
    let mut best_battery: Option<(u8, RawPowerSupply)> = None;

    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let kind = read_sysfs_attr(&dir, "type")
            .unwrap_or_default()
            .to_ascii_lowercase();

        match kind.as_str() {
            "mains" | "usb" | "usb_pd" | "usb_c" | "usb_dcp" | "usb_cdp" => {
                if let Some(online) = read_sysfs_attr(&dir, "online") {
                    if online == "1" {
                        ac_online = Some(true);
                    } else if ac_online.is_none() {
                        ac_online = Some(false);
                    }
                }
            }
            "battery" => {
                // Skip peripheral batteries (gamepads, styluses, Bluetooth headsets).
                if let Some(scope) = read_sysfs_attr(&dir, "scope")
                    && scope.eq_ignore_ascii_case("device")
                {
                    continue;
                }
                // Skip absent battery slots.
                if let Some(present) = read_sysfs_attr(&dir, "present")
                    && present == "0"
                {
                    continue;
                }

                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                let priority = if name == "battery" || name.contains("qcom-battmgr") {
                    3
                } else if name.starts_with("bat") {
                    2
                } else {
                    1
                };

                let raw = RawPowerSupply {
                    status: read_sysfs_attr(&dir, "status"),
                    capacity: read_sysfs_attr(&dir, "capacity"),
                    voltage_now: read_sysfs_attr(&dir, "voltage_now"),
                    current_now: read_sysfs_attr(&dir, "current_now"),
                    power_now: read_sysfs_attr(&dir, "power_now"),
                    charge_now: read_sysfs_attr(&dir, "charge_now"),
                    charge_full: read_sysfs_attr(&dir, "charge_full"),
                    energy_now: read_sysfs_attr(&dir, "energy_now"),
                    energy_full: read_sysfs_attr(&dir, "energy_full"),
                    temp: read_sysfs_attr(&dir, "temp"),
                    ac_online: None,
                };

                if best_battery.as_ref().is_none_or(|(p, _)| priority > *p) {
                    best_battery = Some((priority, raw));
                }
            }
            _ => {}
        }
    }

    let (_, mut raw) = best_battery?;
    raw.ac_online = ac_online;
    Some(BatteryTelemetry::from_raw(&raw))
}

/// Read live battery telemetry from `/sys/class/power_supply` on Linux.
pub(crate) fn read_system_battery_telemetry() -> Option<BatteryTelemetry> {
    #[cfg(target_os = "linux")]
    {
        read_battery_telemetry_from_dir(Path::new("/sys/class/power_supply"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

// ============================================================================
// Part 2: Handheld Auto-Dim & Auto-Sleep Idle Timer Policy
// ============================================================================

/// Current power source used to select between Battery and AC idle thresholds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum PowerSource {
    #[default]
    Battery,
    Ac,
}

/// Steam Deck Game Mode timeout preset for screen dim or system sleep.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) enum IdleTimeout {
    #[default]
    Disabled,
    Minutes5,
    Minutes10,
    Minutes15,
    Minutes30,
}

impl IdleTimeout {
    /// Ordered list of selectable presets for settings UI dropdowns/steppers.
    pub(crate) const ALL: [Self; 5] = [
        Self::Disabled,
        Self::Minutes5,
        Self::Minutes10,
        Self::Minutes15,
        Self::Minutes30,
    ];

    /// Timeout duration in seconds, or `None` when `Disabled`.
    pub(crate) const fn as_secs(self) -> Option<u64> {
        match self {
            Self::Disabled => None,
            Self::Minutes5 => Some(5 * 60),
            Self::Minutes10 => Some(10 * 60),
            Self::Minutes15 => Some(15 * 60),
            Self::Minutes30 => Some(30 * 60),
        }
    }

    /// Timeout as a `Duration`, or `None` when `Disabled`.
    pub(crate) const fn as_duration(self) -> Option<Duration> {
        match self.as_secs() {
            Some(secs) => Some(Duration::from_secs(secs)),
            None => None,
        }
    }

    /// Localized preset label.
    pub(crate) const fn label(self, locale: PolicyLocale) -> &'static str {
        match (locale, self) {
            (PolicyLocale::ZhCn, Self::Disabled) => "关闭",
            (PolicyLocale::ZhCn, Self::Minutes5) => "5 分钟",
            (PolicyLocale::ZhCn, Self::Minutes10) => "10 分钟",
            (PolicyLocale::ZhCn, Self::Minutes15) => "15 分钟",
            (PolicyLocale::ZhCn, Self::Minutes30) => "30 分钟",
            (PolicyLocale::En, Self::Disabled) => "Disabled",
            (PolicyLocale::En, Self::Minutes5) => "5 min",
            (PolicyLocale::En, Self::Minutes10) => "10 min",
            (PolicyLocale::En, Self::Minutes15) => "15 min",
            (PolicyLocale::En, Self::Minutes30) => "30 min",
        }
    }
}

/// Dim & sleep timeout pair for a single power profile (Battery or AC).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PowerProfileTimeouts {
    pub dim_after: IdleTimeout,
    pub sleep_after: IdleTimeout,
}

/// Complete handheld auto-dim & auto-sleep policy configuration with separate
/// Battery and AC thresholds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct IdlePolicyConfig {
    pub on_battery: PowerProfileTimeouts,
    pub on_ac: PowerProfileTimeouts,
}

impl Default for IdlePolicyConfig {
    fn default() -> Self {
        Self {
            on_battery: PowerProfileTimeouts {
                dim_after: IdleTimeout::Minutes5,
                sleep_after: IdleTimeout::Minutes15,
            },
            on_ac: PowerProfileTimeouts {
                dim_after: IdleTimeout::Minutes15,
                sleep_after: IdleTimeout::Minutes30,
            },
        }
    }
}

impl IdlePolicyConfig {
    /// Return the timeout profile for the given power source.
    pub(crate) const fn profile(&self, source: PowerSource) -> PowerProfileTimeouts {
        match source {
            PowerSource::Battery => self.on_battery,
            PowerSource::Ac => self.on_ac,
        }
    }
}

/// Input channel that resets the idle timer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InputSource {
    Controller,
    Touch,
    Keyboard,
    Pointer,
}

/// Active Steam Deck Game Mode inhibitors that prevent auto-dim / auto-sleep.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct IdleInhibitors {
    /// A game or non-Steam app is currently running.
    pub game_running: bool,
    /// A game download/update is actively transferring data.
    pub download_active: bool,
    /// A store trailer or in-app media video is currently playing.
    pub media_playing: bool,
}

impl IdleInhibitors {
    /// True if any inhibitor is currently active.
    pub(crate) const fn any(self) -> bool {
        self.game_running || self.download_active || self.media_playing
    }
}

/// Action recommended by the idle timer policy on each tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum IdleAction {
    #[default]
    None,
    DimScreen,
    Suspend,
}

/// Stateful handheld idle timer enforcing AC vs Battery thresholds and Game Mode inhibitors.
#[derive(Clone, Debug)]
pub(crate) struct IdleTimerPolicy {
    config: IdlePolicyConfig,
    last_activity: Instant,
    last_input_source: Option<InputSource>,
    current_action: IdleAction,
}

impl IdleTimerPolicy {
    /// Create a new idle timer initialized at `now`.
    pub(crate) fn new(config: IdlePolicyConfig, now: Instant) -> Self {
        Self {
            config,
            last_activity: now,
            last_input_source: None,
            current_action: IdleAction::None,
        }
    }

    /// Current policy configuration.
    pub(crate) const fn config(&self) -> IdlePolicyConfig {
        self.config
    }

    /// Update the policy configuration (takes effect on the next `evaluate` call).
    pub(crate) fn set_config(&mut self, config: IdlePolicyConfig) {
        self.config = config;
    }

    /// Last observed user input source, if any.
    pub(crate) const fn last_input_source(&self) -> Option<InputSource> {
        self.last_input_source
    }

    /// Most recently evaluated idle action.
    pub(crate) const fn current_action(&self) -> IdleAction {
        self.current_action
    }

    /// Record controller, touch, keyboard, or pointer activity, resetting the idle timer.
    pub(crate) fn record_input(&mut self, source: InputSource, now: Instant) {
        self.last_activity = now;
        self.last_input_source = Some(source);
        self.current_action = IdleAction::None;
    }

    /// Reset the idle timer (e.g. after waking from suspend).
    pub(crate) fn on_resume_from_suspend(&mut self, now: Instant) {
        self.last_activity = now;
        self.current_action = IdleAction::None;
    }

    /// Elapsed idle duration since the last activity or inhibitor reset.
    pub(crate) fn idle_duration(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.last_activity)
    }

    /// Evaluate the idle policy at `now` given the current `power_source` and `inhibitors`.
    ///
    /// Any active inhibitor (`game_running`, `download_active`, `media_playing`) resets
    /// the idle timer and returns `IdleAction::None` so the handheld neither dims nor
    /// suspends during gameplay, downloads, or media playback — and begins a fresh
    /// countdown once the inhibitor clears.
    pub(crate) fn evaluate(
        &mut self,
        now: Instant,
        power_source: PowerSource,
        inhibitors: IdleInhibitors,
    ) -> IdleAction {
        if inhibitors.any() {
            self.last_activity = now;
            self.current_action = IdleAction::None;
            return IdleAction::None;
        }

        let elapsed = now.saturating_duration_since(self.last_activity);
        let profile = self.config.profile(power_source);

        let action = if profile
            .sleep_after
            .as_duration()
            .is_some_and(|d| elapsed >= d)
        {
            IdleAction::Suspend
        } else if profile
            .dim_after
            .as_duration()
            .is_some_and(|d| elapsed >= d)
        {
            IdleAction::DimScreen
        } else {
            IdleAction::None
        };

        self.current_action = action;
        action
    }

    /// Time remaining until the next idle state transition (`DimScreen` or `Suspend`),
    /// useful for scheduling idle UI repaints without busy polling.
    pub(crate) fn next_transition_in(
        &self,
        now: Instant,
        power_source: PowerSource,
        inhibitors: IdleInhibitors,
    ) -> Option<Duration> {
        if inhibitors.any() {
            return None;
        }
        let elapsed = now.saturating_duration_since(self.last_activity);
        let profile = self.config.profile(power_source);

        let mut next: Option<Duration> = None;
        for threshold in [profile.dim_after.as_duration(), profile.sleep_after.as_duration()]
            .into_iter()
            .flatten()
        {
            if threshold > elapsed {
                let rem = threshold - elapsed;
                next = Some(match next {
                    Some(cur) => cur.min(rem),
                    None => rem,
                });
            }
        }
        next
    }
}

// ============================================================================
// Part 3: Hardware Battery Charge Limit Policy & Read-Only Kernel Probe
// ============================================================================

/// Minimum selectable battery charge limit percentage in Settings -> Power.
pub(crate) const CHARGE_LIMIT_MIN_PCT: u8 = 60;
/// Maximum selectable battery charge limit percentage (100% = full charge).
pub(crate) const CHARGE_LIMIT_MAX_PCT: u8 = 100;
/// Default battery charge limit percentage when enabled (`80%`).
pub(crate) const CHARGE_LIMIT_DEFAULT_PCT: u8 = 80;

/// Clamp a requested battery charge limit threshold to `60..=100%`.
pub(crate) const fn clamp_charge_limit_pct(pct: u8) -> u8 {
    if pct < CHARGE_LIMIT_MIN_PCT {
        CHARGE_LIMIT_MIN_PCT
    } else if pct > CHARGE_LIMIT_MAX_PCT {
        CHARGE_LIMIT_MAX_PCT
    } else {
        pct
    }
}

/// User-facing battery charge limit policy (`60%..=100%`, default `80%`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ChargeLimitPolicy {
    pub enabled: bool,
    pub threshold_pct: u8,
}

impl Default for ChargeLimitPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            threshold_pct: CHARGE_LIMIT_DEFAULT_PCT,
        }
    }
}

impl ChargeLimitPolicy {
    /// Return a sanitized copy with `threshold_pct` clamped to `60..=100`.
    pub(crate) const fn sanitized(self) -> Self {
        Self {
            enabled: self.enabled,
            threshold_pct: clamp_charge_limit_pct(self.threshold_pct),
        }
    }

    /// Update the threshold percentage, clamping cleanly to `60..=100`.
    pub(crate) fn set_threshold_pct(&mut self, pct: u8) {
        self.threshold_pct = clamp_charge_limit_pct(pct);
    }

    /// Convert to `com.steampowered.SteamOSManager1.SetMaxChargeLevel(i32)` value
    /// (`0` when disabled or `100%`, otherwise `60..=99`).
    pub(crate) const fn effective_dbus_level(self) -> i32 {
        if !self.enabled {
            return 0;
        }
        let clamped = clamp_charge_limit_pct(self.threshold_pct);
        if clamped >= CHARGE_LIMIT_MAX_PCT {
            0
        } else {
            clamped as i32
        }
    }
}

/// Read-only hardware capability snapshot for `charge_control_end_threshold`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChargeLimitSupport {
    pub supported: bool,
    pub current_threshold_pct: Option<u8>,
    pub supply_name: Option<String>,
}

impl ChargeLimitSupport {
    pub(crate) const fn unsupported() -> Self {
        Self {
            supported: false,
            current_threshold_pct: None,
            supply_name: None,
        }
    }
}

/// Probe a `/sys/class/power_supply`-compatible directory strictly read-only for
/// `charge_control_end_threshold`. Rejects `/run/vela-npu/power` unconditionally.
pub(crate) fn probe_charge_limit_from_dir(power_supply_root: &Path) -> ChargeLimitSupport {
    let probe = super::armada_power::probe_charge_control_from_dir(power_supply_root);
    ChargeLimitSupport {
        supported: probe.supported,
        current_threshold_pct: probe.current_threshold_pct.map(clamp_charge_limit_pct),
        supply_name: probe.supply_name,
    }
}

/// Probe `/sys/class/power_supply` read-only on Linux for battery charge-limit support.
pub(crate) fn probe_system_charge_limit() -> ChargeLimitSupport {
    let probe = super::armada_power::probe_system_charge_control();
    ChargeLimitSupport {
        supported: probe.supported,
        current_threshold_pct: probe.current_threshold_pct.map(clamp_charge_limit_pct),
        supply_name: probe.supply_name,
    }
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_map(pairs: &[(&str, &str)]) -> RawPowerSupply {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        RawPowerSupply::from_map(&map)
    }

    // ---- Battery telemetry & full-battery spike filtering ----

    #[test]
    fn full_battery_filters_spurious_72w_spike() {
        // Qualcomm qcom-battmgr can report bogus 72 W (e.g. 9 V * 8 A or 72_000_000 µW) when Full.
        let raw = raw_map(&[
            ("status", "Full"),
            ("capacity", "100"),
            ("voltage_now", "9000000"),
            ("current_now", "8000000"),
            ("power_now", "72000000"),
            ("charge_now", "8000000"),
            ("charge_full", "8000000"),
            ("temp", "312"),
        ]);

        let t = BatteryTelemetry::from_raw(&raw);
        assert_eq!(t.status, BatteryStatus::Full);
        assert_eq!(t.capacity_percent, Some(100));
        assert!(t.on_ac_power);
        assert_eq!(t.power_watts, Some(0.0));
        assert_eq!(t.format_power().as_deref(), Some("0 W"));
        assert_eq!(t.eta_seconds, None);
        assert_eq!(t.format_eta(PolicyLocale::ZhCn).as_deref(), Some("已充满"));
        assert_eq!(t.format_eta(PolicyLocale::En).as_deref(), Some("Full"));
        assert_eq!(t.temperature_c, Some(31.2));
    }

    #[test]
    fn full_battery_filters_u32_wraparound_spike() {
        let raw = raw_map(&[
            ("status", "Full"),
            ("capacity", "100"),
            ("power_now", "4294967295"),
            ("current_now", "-4294967295"),
        ]);
        let t = BatteryTelemetry::from_raw(&raw);
        assert_eq!(t.power_watts, Some(0.0));
        assert_eq!(t.format_power().as_deref(), Some("0 W"));
        assert_eq!(t.eta_seconds, None);
    }

    #[test]
    fn not_charging_reports_zero_watts_and_clean_label() {
        let raw_full = raw_map(&[
            ("status", "Not charging"),
            ("capacity", "100"),
            ("power_now", "65000000"),
        ]);
        let t_full = BatteryTelemetry::from_raw(&raw_full);
        assert_eq!(t_full.power_watts, Some(0.0));
        assert_eq!(t_full.format_power().as_deref(), Some("0 W"));
        assert_eq!(t_full.format_eta(PolicyLocale::ZhCn).as_deref(), Some("已充满"));
        assert_eq!(t_full.format_eta(PolicyLocale::En).as_deref(), Some("Full"));

        let raw_limit = raw_map(&[
            ("status", "Not charging"),
            ("capacity", "80"),
            ("power_now", "45000000"),
        ]);
        let t_limit = BatteryTelemetry::from_raw(&raw_limit);
        assert_eq!(t_limit.power_watts, Some(0.0));
        assert_eq!(t_limit.format_eta(PolicyLocale::ZhCn).as_deref(), Some("已接通电源"));
        assert_eq!(t_limit.format_eta(PolicyLocale::En).as_deref(), Some("Plugged in"));
    }

    #[test]
    fn discharging_computes_watts_and_eta_from_charge_and_current() {
        // 3.85 V * 2.0 A = 7.7 W; 6,000,000 µAh / 2,000,000 µA = 3.0 h = 10800 s.
        // Negative current_now sign convention (common on Qualcomm).
        let raw = raw_map(&[
            ("status", "Discharging"),
            ("capacity", "75"),
            ("voltage_now", "3850000"),
            ("current_now", "-2000000"),
            ("charge_now", "6000000"),
            ("charge_full", "8000000"),
            ("temp", "345"),
        ]);
        let t = BatteryTelemetry::from_raw(&raw);
        assert_eq!(t.status, BatteryStatus::Discharging);
        assert!(!t.on_ac_power);
        assert_eq!(t.power_watts, Some(7.7));
        assert_eq!(t.format_power().as_deref(), Some("7.7 W"));
        assert_eq!(t.eta_seconds, Some(10_800));
        assert_eq!(t.format_eta(PolicyLocale::ZhCn).as_deref(), Some("预计可用 3 小时"));
        assert_eq!(t.format_eta(PolicyLocale::En).as_deref(), Some("Est. 3h remaining"));
        assert_eq!(t.temperature_c, Some(34.5));
    }

    #[test]
    fn discharging_computes_eta_from_energy_and_formats_hours_and_minutes() {
        // 30 Wh / 12 W = 2.5 h = 2h 30m = 9000 s.
        let raw = raw_map(&[
            ("status", "Discharging"),
            ("capacity", "60"),
            ("energy_now", "30000000"),
            ("energy_full", "50000000"),
            ("power_now", "12000000"),
        ]);
        let t = BatteryTelemetry::from_raw(&raw);
        assert_eq!(t.power_watts, Some(12.0));
        assert_eq!(t.eta_seconds, Some(9_000));
        assert_eq!(
            t.format_eta(PolicyLocale::ZhCn).as_deref(),
            Some("预计可用 2 小时 30 分钟")
        );
        assert_eq!(
            t.format_eta(PolicyLocale::En).as_deref(),
            Some("Est. 2h 30m remaining")
        );
    }

    #[test]
    fn charging_computes_eta_minutes_only_in_zh_and_en() {
        // Remaining charge: 8,000,000 - 6,500,000 = 1,500,000 µAh; current = 3,000,000 µA -> 0.5h = 30m.
        let raw = raw_map(&[
            ("status", "Charging"),
            ("capacity", "81"),
            ("voltage_now", "4200000"),
            ("current_now", "3000000"),
            ("charge_now", "6500000"),
            ("charge_full", "8000000"),
        ]);
        let t = BatteryTelemetry::from_raw(&raw);
        assert_eq!(t.status, BatteryStatus::Charging);
        assert!(t.on_ac_power);
        assert_eq!(t.power_watts, Some(12.6));
        assert_eq!(t.eta_seconds, Some(1_800));
        assert_eq!(
            t.format_eta(PolicyLocale::ZhCn).as_deref(),
            Some("预计充满还需 30 分钟")
        );
        assert_eq!(
            t.format_eta(PolicyLocale::En).as_deref(),
            Some("Est. 30m until full")
        );
    }

    #[test]
    fn charging_computes_eta_hours_and_minutes_from_energy() {
        // Remaining: 25 Wh at 20 W = 1.25 h = 1h 15m.
        let raw = raw_map(&[
            ("status", "Charging"),
            ("capacity", "50"),
            ("energy_now", "25000000"),
            ("energy_full", "50000000"),
            ("power_now", "20000000"),
        ]);
        let t = BatteryTelemetry::from_raw(&raw);
        assert_eq!(t.power_watts, Some(20.0));
        assert_eq!(
            t.format_eta(PolicyLocale::ZhCn).as_deref(),
            Some("预计充满还需 1 小时 15 分钟")
        );
        assert_eq!(
            t.format_eta(PolicyLocale::En).as_deref(),
            Some("Est. 1h 15m until full")
        );
    }

    #[test]
    fn absurd_power_spike_while_charging_falls_back_to_voltage_times_current() {
        // Bogus 4294 W in power_now, but valid 4.2 V * 2.5 A = 10.5 W in voltage/current.
        let raw = raw_map(&[
            ("status", "Charging"),
            ("capacity", "40"),
            ("power_now", "4294967295"),
            ("voltage_now", "4200000"),
            ("current_now", "2500000"),
        ]);
        let t = BatteryTelemetry::from_raw(&raw);
        assert_eq!(t.power_watts, Some(10.5));
    }

    #[test]
    fn sentinel_temperature_is_filtered_out() {
        let raw = raw_map(&[
            ("status", "Discharging"),
            ("capacity", "50"),
            ("temp", "9999"),
        ]);
        let t = BatteryTelemetry::from_raw(&raw);
        assert_eq!(t.temperature_c, None);
    }

    #[test]
    fn sysfs_directory_scanner_ignores_peripheral_and_reads_ac_online() {
        let dir = tempfile::tempdir().expect("tempdir");

        // Peripheral gamepad battery (scope=Device) should be ignored.
        let pad = dir.path().join("ps-controller-battery-aa");
        std::fs::create_dir_all(&pad).unwrap();
        std::fs::write(pad.join("type"), "Battery\n").unwrap();
        std::fs::write(pad.join("scope"), "Device\n").unwrap();
        std::fs::write(pad.join("status"), "Discharging\n").unwrap();
        std::fs::write(pad.join("capacity"), "10\n").unwrap();

        // USB-C AC supply online=1.
        let usb = dir.path().join("qcom-battmgr-usb");
        std::fs::create_dir_all(&usb).unwrap();
        std::fs::write(usb.join("type"), "USB\n").unwrap();
        std::fs::write(usb.join("online"), "1\n").unwrap();

        // Main Qualcomm battery.
        let bat = dir.path().join("qcom-battmgr-bat");
        std::fs::create_dir_all(&bat).unwrap();
        std::fs::write(bat.join("type"), "Battery\n").unwrap();
        std::fs::write(bat.join("present"), "1\n").unwrap();
        std::fs::write(bat.join("status"), "Full\n").unwrap();
        std::fs::write(bat.join("capacity"), "100\n").unwrap();
        std::fs::write(bat.join("power_now"), "72000000\n").unwrap();

        let t = read_battery_telemetry_from_dir(dir.path()).expect("telemetry");
        assert_eq!(t.capacity_percent, Some(100));
        assert!(t.on_ac_power);
        assert_eq!(t.power_source(), PowerSource::Ac);
        assert_eq!(t.power_watts, Some(0.0));
        assert_eq!(t.format_power().as_deref(), Some("0 W"));
    }

    // ---- Auto-dim & auto-sleep idle timer policy ----

    #[test]
    fn battery_vs_ac_thresholds_fire_independently() {
        let t0 = Instant::now();
        let cfg = IdlePolicyConfig {
            on_battery: PowerProfileTimeouts {
                dim_after: IdleTimeout::Minutes5,
                sleep_after: IdleTimeout::Minutes10,
            },
            on_ac: PowerProfileTimeouts {
                dim_after: IdleTimeout::Minutes15,
                sleep_after: IdleTimeout::Minutes30,
            },
        };
        let mut policy = IdleTimerPolicy::new(cfg, t0);
        let none = IdleInhibitors::default();

        // At 4m59s on battery -> None.
        assert_eq!(
            policy.evaluate(t0 + Duration::from_secs(299), PowerSource::Battery, none),
            IdleAction::None
        );
        // At 5m00s on battery -> DimScreen.
        assert_eq!(
            policy.evaluate(t0 + Duration::from_secs(300), PowerSource::Battery, none),
            IdleAction::DimScreen
        );
        // Same 5m00s elapsed, but plugged into AC (dim=15m) -> None.
        assert_eq!(
            policy.evaluate(t0 + Duration::from_secs(300), PowerSource::Ac, none),
            IdleAction::None
        );
        // At 10m00s on battery -> Suspend.
        assert_eq!(
            policy.evaluate(t0 + Duration::from_secs(600), PowerSource::Battery, none),
            IdleAction::Suspend
        );
        // At 15m00s on AC -> DimScreen.
        assert_eq!(
            policy.evaluate(t0 + Duration::from_secs(900), PowerSource::Ac, none),
            IdleAction::DimScreen
        );
        // At 30m00s on AC -> Suspend.
        assert_eq!(
            policy.evaluate(t0 + Duration::from_secs(1800), PowerSource::Ac, none),
            IdleAction::Suspend
        );
    }

    #[test]
    fn disabled_timeouts_never_trigger_dim_or_sleep() {
        let t0 = Instant::now();
        let cfg = IdlePolicyConfig {
            on_battery: PowerProfileTimeouts {
                dim_after: IdleTimeout::Disabled,
                sleep_after: IdleTimeout::Disabled,
            },
            on_ac: PowerProfileTimeouts {
                dim_after: IdleTimeout::Minutes5,
                sleep_after: IdleTimeout::Disabled,
            },
        };
        let mut policy = IdleTimerPolicy::new(cfg, t0);
        let none = IdleInhibitors::default();

        // Even after 2 hours on battery, Disabled -> None.
        assert_eq!(
            policy.evaluate(t0 + Duration::from_secs(7200), PowerSource::Battery, none),
            IdleAction::None
        );
        assert_eq!(
            policy.next_transition_in(t0 + Duration::from_secs(7200), PowerSource::Battery, none),
            None
        );

        // On AC: dims at 5m, but never suspends even after 2 hours.
        assert_eq!(
            policy.evaluate(t0 + Duration::from_secs(7200), PowerSource::Ac, none),
            IdleAction::DimScreen
        );
    }

    #[test]
    fn game_download_and_media_inhibitors_reset_timer_and_prevent_sleep() {
        let t0 = Instant::now();
        let cfg = IdlePolicyConfig {
            on_battery: PowerProfileTimeouts {
                dim_after: IdleTimeout::Minutes5,
                sleep_after: IdleTimeout::Minutes10,
            },
            on_ac: IdlePolicyConfig::default().on_ac,
        };

        let cases = [
            IdleInhibitors {
                game_running: true,
                ..Default::default()
            },
            IdleInhibitors {
                download_active: true,
                ..Default::default()
            },
            IdleInhibitors {
                media_playing: true,
                ..Default::default()
            },
        ];

        for inh in cases {
            let mut policy = IdleTimerPolicy::new(cfg, t0);

            // Far past sleep threshold while inhibitor is active -> None, timer reset.
            let t1 = t0 + Duration::from_secs(3600);
            assert_eq!(
                policy.evaluate(t1, PowerSource::Battery, inh),
                IdleAction::None
            );
            assert_eq!(policy.idle_duration(t1), Duration::ZERO);

            // Once inhibitor clears, countdown starts fresh from t1 (does not immediately sleep).
            let t2 = t1 + Duration::from_secs(60);
            assert_eq!(
                policy.evaluate(t2, PowerSource::Battery, IdleInhibitors::default()),
                IdleAction::None
            );

            // 5 minutes after inhibitor clears -> DimScreen.
            let t3 = t1 + Duration::from_secs(300);
            assert_eq!(
                policy.evaluate(t3, PowerSource::Battery, IdleInhibitors::default()),
                IdleAction::DimScreen
            );

            // 10 minutes after inhibitor clears -> Suspend.
            let t4 = t1 + Duration::from_secs(600);
            assert_eq!(
                policy.evaluate(t4, PowerSource::Battery, IdleInhibitors::default()),
                IdleAction::Suspend
            );
        }
    }

    #[test]
    fn controller_touch_and_keyboard_input_reset_idle_timer() {
        let t0 = Instant::now();
        let mut policy = IdleTimerPolicy::new(IdlePolicyConfig::default(), t0);
        let none = IdleInhibitors::default();

        // Advance to DimScreen (5m on battery).
        let t_dim = t0 + Duration::from_secs(300);
        assert_eq!(
            policy.evaluate(t_dim, PowerSource::Battery, none),
            IdleAction::DimScreen
        );

        for (idx, source) in [
            InputSource::Controller,
            InputSource::Touch,
            InputSource::Keyboard,
            InputSource::Pointer,
        ]
        .into_iter()
        .enumerate()
        {
            let t_input = t_dim + Duration::from_secs((idx as u64 + 1) * 400);
            policy.record_input(source, t_input);
            assert_eq!(policy.last_input_source(), Some(source));
            assert_eq!(policy.current_action(), IdleAction::None);
            assert_eq!(
                policy.evaluate(t_input + Duration::from_secs(299), PowerSource::Battery, none),
                IdleAction::None
            );
        }
    }

    #[test]
    fn resume_from_suspend_resets_timer_and_next_transition_is_accurate() {
        let t0 = Instant::now();
        let mut policy = IdleTimerPolicy::new(IdlePolicyConfig::default(), t0);
        let none = IdleInhibitors::default();

        // Trigger suspend at 15m on battery.
        let t_sleep = t0 + Duration::from_secs(900);
        assert_eq!(
            policy.evaluate(t_sleep, PowerSource::Battery, none),
            IdleAction::Suspend
        );

        // Resume 20 minutes later.
        let t_wake = t_sleep + Duration::from_secs(1200);
        policy.on_resume_from_suspend(t_wake);
        assert_eq!(
            policy.evaluate(t_wake + Duration::from_secs(10), PowerSource::Battery, none),
            IdleAction::None
        );
        // Next transition should be dim_after (300s) - 10s = 290s.
        assert_eq!(
            policy.next_transition_in(t_wake + Duration::from_secs(10), PowerSource::Battery, none),
            Some(Duration::from_secs(290))
        );
    }

    #[test]
    fn idle_policy_config_serde_roundtrip() {
        let cfg = IdlePolicyConfig {
            on_battery: PowerProfileTimeouts {
                dim_after: IdleTimeout::Minutes5,
                sleep_after: IdleTimeout::Minutes10,
            },
            on_ac: PowerProfileTimeouts {
                dim_after: IdleTimeout::Minutes15,
                sleep_after: IdleTimeout::Disabled,
            },
        };
        let json = serde_json::to_string(&cfg).expect("serialize");
        let parsed: IdlePolicyConfig = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn locale_tag_and_preset_labels() {
        assert_eq!(PolicyLocale::from_lang_tag("zh-CN"), PolicyLocale::ZhCn);
        assert_eq!(PolicyLocale::from_lang_tag("en-US"), PolicyLocale::En);
        assert_eq!(IdleTimeout::Disabled.label(PolicyLocale::ZhCn), "关闭");
        assert_eq!(IdleTimeout::Minutes15.label(PolicyLocale::En), "15 min");
    }

    #[test]
    fn charge_limit_policy_clamps_60_to_100_and_defaults_to_80() {
        let mut pol = ChargeLimitPolicy::default();
        assert!(!pol.enabled);
        assert_eq!(pol.threshold_pct, 80);
        assert_eq!(pol.effective_dbus_level(), 0);

        pol.enabled = true;
        assert_eq!(pol.effective_dbus_level(), 80);

        pol.set_threshold_pct(25);
        assert_eq!(pol.threshold_pct, CHARGE_LIMIT_MIN_PCT);
        assert_eq!(pol.effective_dbus_level(), 60);

        pol.set_threshold_pct(150);
        assert_eq!(pol.threshold_pct, CHARGE_LIMIT_MAX_PCT);
        assert_eq!(pol.effective_dbus_level(), 0);

        let sanitized = ChargeLimitPolicy {
            enabled: true,
            threshold_pct: 10,
        }
        .sanitized();
        assert_eq!(sanitized.threshold_pct, 60);
    }

    #[test]
    fn charge_limit_probe_handles_supported_unsupported_and_forbids_npu_path() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!("aurora-charge-limit-test-{unique}"));

        // 1. Unsupported kernel (battery present, but no charge_control_end_threshold).
        let bat_dir = root.join("qcom-battmgr-bat");
        std::fs::create_dir_all(&bat_dir).expect("create fake battery dir");
        std::fs::write(bat_dir.join("type"), "Battery\n").expect("write type");
        std::fs::write(bat_dir.join("present"), "1\n").expect("write present");
        let unsupported = probe_charge_limit_from_dir(&root);
        assert!(!unsupported.supported);
        assert_eq!(unsupported.current_threshold_pct, None);

        // Peripheral battery with attribute must be ignored.
        let pad_dir = root.join("hid-gamepad-bat");
        std::fs::create_dir_all(&pad_dir).expect("create fake pad dir");
        std::fs::write(pad_dir.join("type"), "Battery\n").expect("write pad type");
        std::fs::write(pad_dir.join("scope"), "Device\n").expect("write pad scope");
        std::fs::write(pad_dir.join("charge_control_end_threshold"), "85\n")
            .expect("write pad threshold");
        assert!(!probe_charge_limit_from_dir(&root).supported);

        // 2. Supported kernel: primary battery exposes charge_control_end_threshold.
        std::fs::write(bat_dir.join("charge_control_end_threshold"), "80\n")
            .expect("write threshold");
        let supported = probe_charge_limit_from_dir(&root);
        assert!(supported.supported);
        assert_eq!(supported.current_threshold_pct, Some(80));
        assert_eq!(supported.supply_name.as_deref(), Some("qcom-battmgr-bat"));

        // 3. Zero NPU path invariant: /run/vela-npu/power is strictly rejected.
        let npu_probe = probe_charge_limit_from_dir(Path::new("/run/vela-npu/power"));
        assert!(!npu_probe.supported);
        assert_eq!(npu_probe.current_threshold_pct, None);
        assert_eq!(npu_probe.supply_name, None);

        let _ = std::fs::remove_dir_all(&root);
    }
}
