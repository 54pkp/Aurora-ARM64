//! SteamOS System Info, Storage Health, and Odin 3 ARM64 Hardware Telemetry models.
//!
//! Pure data models, safe sysfs/uevent parsers, and `en` / `zh-CN` formatting helpers
//! for Steam Game Mode `Settings -> System` parity on Odin 3 ARM64.
//!
//! # Safety & Read-Only Guarantees
//! - All telemetry types in this module are strictly read-only.
//! - [`ReadOnlyNpuSummary`] reports status for `Odin3 NPU Power 0.1.1` / `vela-npu.service`
//!   with an enforced `writable == false` invariant; this module never writes to
//!   `/run/vela-npu/power/` and never starts, stops, or toggles `vela-npu.service`.

#![allow(dead_code)]

use i18n::Lang;

/// Maximum plausible handheld battery power draw in microwatts (250 W).
/// Guards against Qualcomm `qcom-battmgr` unsigned 32-bit wraparound sentinels
/// such as `4294967295` uW (~4294 W).
const MAX_PLAUSIBLE_POWER_UW: u64 = 250_000_000;

/// Maximum plausible instantaneous battery current in microamps (30 A).
const MAX_PLAUSIBLE_CURRENT_UA: u64 = 30_000_000;

/// Plausible battery pack voltage range in microvolts (1 V ..= 30 V).
const MIN_PLAUSIBLE_VOLTAGE_UV: u64 = 1_000_000;
const MAX_PLAUSIBLE_VOLTAGE_UV: u64 = 30_000_000;

/// Maximum plausible battery temperature range in tenths of degrees Celsius (-60.0 C ..= 150.0 C).
const MIN_BATTERY_TEMP_DECI_C: i16 = -600;
const MAX_BATTERY_TEMP_DECI_C: i16 = 1500;

/// Maximum plausible handheld battery capacity in microamp-hours (100 Ah).
/// Rejects Qualcomm `qcom-battmgr` unsigned 32-bit wraparound sentinels (`4294967295` uAh).
const MAX_PLAUSIBLE_CHARGE_UAH: u64 = 100_000_000;

/// Maximum plausible handheld battery energy in microwatt-hours (1000 Wh).
const MAX_PLAUSIBLE_ENERGY_UWH: u64 = 1_000_000_000;

/// Maximum plausible battery cycle count before treating as an uninitialized `u32::MAX` sentinel.
const MAX_PLAUSIBLE_CYCLE_COUNT: u32 = 50_000;

/// Minimum free space (512 MiB) below which a mounted drive is flagged as low-space.
const LOW_SPACE_THRESHOLD_BYTES: u64 = 512 * 1024 * 1024;

/// Plausible thermal zone reading range in millidegrees Celsius (0.0 C ..= 200.0 C).
const MIN_THERMAL_MILLICELSIUS: i64 = 0;
const MAX_THERMAL_MILLICELSIUS: i64 = 200_000;

/// Read-only identifier for the Odin 3 NPU power management daemon.
pub(crate) const ODIN3_NPU_SERVICE_NAME: &str = "vela-npu.service";

/// Read-only runtime directory for Odin 3 NPU power telemetry (never written by Aurora).
pub(crate) const ODIN3_NPU_RUNTIME_DIR: &str = "/run/vela-npu/power";

/// Display locale supported by the formatting helpers in this module.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DisplayLocale {
    #[default]
    En,
    ZhCn,
}

impl DisplayLocale {
    /// Convert from the workspace [`i18n::Lang`] enum.
    pub(crate) const fn from_lang(lang: Lang) -> Self {
        match lang {
            Lang::SimplifiedChinese => Self::ZhCn,
            Lang::English | Lang::Russian | Lang::French | Lang::Spanish => Self::En,
        }
    }

    /// Resolve the current UI language into a [`DisplayLocale`].
    pub(crate) fn current() -> Self {
        Self::from_lang(i18n::language())
    }
}

impl From<Lang> for DisplayLocale {
    fn from(lang: Lang) -> Self {
        Self::from_lang(lang)
    }
}

/// SteamOS / Aurora system update channel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum UpdateChannel {
    #[default]
    Stable,
    Beta,
    Preview,
}

impl UpdateChannel {
    /// Parse an update channel label case-insensitively.
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "stable" | "rel" | "release" => Some(Self::Stable),
            "beta" => Some(Self::Beta),
            "preview" | "main" | "nightly" => Some(Self::Preview),
            _ => None,
        }
    }

    /// Localized label in `en` or `zh-CN`.
    pub(crate) const fn label(self, locale: DisplayLocale) -> &'static str {
        match (self, locale) {
            (Self::Stable, DisplayLocale::En) => "Stable",
            (Self::Beta, DisplayLocale::En) => "Beta",
            (Self::Preview, DisplayLocale::En) => "Preview",
            (Self::Stable, DisplayLocale::ZhCn) => "稳定版",
            (Self::Beta, DisplayLocale::ZhCn) => "测试版",
            (Self::Preview, DisplayLocale::ZhCn) => "预览版",
        }
    }
}

/// High-level OS, graphics, translation-layer, and build summary for the
/// Steam Game Mode `Settings -> System` panel on Odin 3 ARM64.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct OdinSystemSummary {
    pub os_name: String,
    pub os_version: String,
    pub kernel_release: String,
    pub desktop_compositor: String,
    pub mesa_driver: String,
    pub fex_version: String,
    pub proton_default: String,
    pub aurora_build: String,
    pub update_channel: UpdateChannel,
}

impl OdinSystemSummary {
    /// Parse `os_name` and `os_version` from `/etc/os-release` text.
    ///
    /// Returns `(os_name, os_version)` preferring `NAME` (falling back to `PRETTY_NAME`)
    /// and `VERSION_ID` (falling back to `VERSION`).
    pub(crate) fn parse_os_release(content: &str) -> (Option<String>, Option<String>) {
        let mut name: Option<String> = None;
        let mut pretty_name: Option<String> = None;
        let mut version_id: Option<String> = None;
        let mut version: Option<String> = None;

        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((key, raw_val)) = trimmed.split_once('=') else {
                continue;
            };
            let val = raw_val.trim().trim_matches('"').trim_matches('\'').trim();
            if val.is_empty() {
                continue;
            }
            match key.trim() {
                "NAME" => name = Some(val.to_owned()),
                "PRETTY_NAME" => pretty_name = Some(val.to_owned()),
                "VERSION_ID" => version_id = Some(val.to_owned()),
                "VERSION" => version = Some(val.to_owned()),
                _ => {}
            }
        }

        (name.or(pretty_name), version_id.or(version))
    }

    /// Format labeled rows suitable for the System Info settings section.
    pub(crate) fn format_rows(&self, locale: DisplayLocale) -> Vec<(&'static str, String)> {
        let unknown = match locale {
            DisplayLocale::En => "Unknown",
            DisplayLocale::ZhCn => "未知",
        };
        let value_or = |s: &str| {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                unknown.to_owned()
            } else {
                trimmed.to_owned()
            }
        };

        let os_display = match (self.os_name.trim().is_empty(), self.os_version.trim().is_empty()) {
            (false, false) => format!("{} {}", self.os_name.trim(), self.os_version.trim()),
            (false, true) => self.os_name.trim().to_owned(),
            (true, false) => self.os_version.trim().to_owned(),
            (true, true) => unknown.to_owned(),
        };

        match locale {
            DisplayLocale::En => vec![
                ("OS Version", os_display),
                ("Kernel", value_or(&self.kernel_release)),
                ("Compositor", value_or(&self.desktop_compositor)),
                ("Mesa Driver", value_or(&self.mesa_driver)),
                ("FEX-Emu", value_or(&self.fex_version)),
                ("Default Proton", value_or(&self.proton_default)),
                ("Aurora Build", value_or(&self.aurora_build)),
                ("Update Channel", self.update_channel.label(locale).to_owned()),
            ],
            DisplayLocale::ZhCn => vec![
                ("系统版本", os_display),
                ("内核版本", value_or(&self.kernel_release)),
                ("桌面合成器", value_or(&self.desktop_compositor)),
                ("Mesa 驱动", value_or(&self.mesa_driver)),
                ("FEX-Emu 版本", value_or(&self.fex_version)),
                ("默认 Proton", value_or(&self.proton_default)),
                ("Aurora 构建", value_or(&self.aurora_build)),
                ("更新通道", self.update_channel.label(locale).to_owned()),
            ],
        }
    }
}

/// Battery charge state reported by Linux `power_supply` sysfs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum BatteryStatus {
    Charging,
    Discharging,
    Full,
    NotCharging,
    #[default]
    Unknown,
}

impl BatteryStatus {
    /// Parse a `POWER_SUPPLY_STATUS` value case-insensitively.
    pub(crate) fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "charging" => Self::Charging,
            "discharging" => Self::Discharging,
            "full" => Self::Full,
            "not charging" => Self::NotCharging,
            _ => Self::Unknown,
        }
    }

    /// Localized label in `en` or `zh-CN`.
    pub(crate) const fn label(self, locale: DisplayLocale) -> &'static str {
        match (self, locale) {
            (Self::Charging, DisplayLocale::En) => "Charging",
            (Self::Discharging, DisplayLocale::En) => "Discharging",
            (Self::Full, DisplayLocale::En) => "Full",
            (Self::NotCharging, DisplayLocale::En) => "Not Charging",
            (Self::Unknown, DisplayLocale::En) => "Unknown",
            (Self::Charging, DisplayLocale::ZhCn) => "充电中",
            (Self::Discharging, DisplayLocale::ZhCn) => "放电中",
            (Self::Full, DisplayLocale::ZhCn) => "已充满",
            (Self::NotCharging, DisplayLocale::ZhCn) => "未在充电",
            (Self::Unknown, DisplayLocale::ZhCn) => "未知",
        }
    }
}

/// Detailed battery health and power telemetry parsed from `/sys/class/power_supply/*/uevent`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BatteryHealthTelemetry {
    /// Design capacity in microwatt-hours (`POWER_SUPPLY_ENERGY_FULL_DESIGN`).
    pub design_capacity_uwh: Option<u64>,
    /// Last full charge capacity in microwatt-hours (`POWER_SUPPLY_ENERGY_FULL`).
    pub full_capacity_uwh: Option<u64>,
    /// Remaining energy in microwatt-hours (`POWER_SUPPLY_ENERGY_NOW`).
    pub energy_now_uwh: Option<u64>,
    /// Instantaneous power draw in microwatts (`POWER_SUPPLY_POWER_NOW`).
    pub power_now_uw: Option<i64>,
    /// Battery charge cycle count (`POWER_SUPPLY_CYCLE_COUNT`).
    pub cycle_count: Option<u32>,
    /// Current battery status (`POWER_SUPPLY_STATUS`).
    pub status: BatteryStatus,
    /// Battery temperature in tenths of degrees Celsius (`POWER_SUPPLY_TEMP`).
    pub temperature_deci_c: Option<i16>,
}

impl BatteryHealthTelemetry {
    /// Battery health percentage (`full_capacity_uwh / design_capacity_uwh * 100`),
    /// rounded to the nearest integer and clamped to `0..=100`.
    ///
    /// Returns `None` if either capacity is unavailable or `design_capacity_uwh == 0`.
    pub(crate) fn health_percent(&self) -> Option<u8> {
        let design = self.design_capacity_uwh?;
        let full = self.full_capacity_uwh?;
        if design == 0 {
            return None;
        }
        let design_128 = u128::from(design);
        let full_128 = u128::from(full);
        let pct = (full_128.saturating_mul(100).saturating_add(design_128 / 2)) / design_128;
        Some(pct.min(100) as u8)
    }

    /// Instantaneous power draw magnitude in watts, rejecting driver wraparound
    /// sentinels (such as Qualcomm `qcom-battmgr` `u32::MAX`) and implausible values.
    pub(crate) fn watts(&self) -> Option<f32> {
        let raw_uw = self.power_now_uw?;
        let abs_uw = raw_uw.unsigned_abs();
        if abs_uw > MAX_PLAUSIBLE_POWER_UW {
            return None;
        }
        let w = (abs_uw as f64 / 1_000_000.0) as f32;
        w.is_finite().then_some(w)
    }

    /// Battery temperature in degrees Celsius, if within plausible sensor bounds.
    pub(crate) fn temperature_celsius(&self) -> Option<f32> {
        let deci = self.temperature_deci_c?;
        if !(MIN_BATTERY_TEMP_DECI_C..=MAX_BATTERY_TEMP_DECI_C).contains(&deci) {
            return None;
        }
        Some(f32::from(deci) / 10.0)
    }

    /// Remaining charge percentage derived from `energy_now_uwh / full_capacity_uwh`,
    /// clamped to `0..=100`.
    pub(crate) fn charge_percent(&self) -> Option<u8> {
        let full = self.full_capacity_uwh?;
        let now = self.energy_now_uwh?;
        if full == 0 {
            return None;
        }
        let full_128 = u128::from(full);
        let now_128 = u128::from(now);
        let pct = (now_128.saturating_mul(100).saturating_add(full_128 / 2)) / full_128;
        Some(pct.min(100) as u8)
    }

    /// Format a single-line human-readable battery health summary in `en` or `zh-CN`.
    pub(crate) fn format_summary(&self, locale: DisplayLocale) -> String {
        let mut parts: Vec<String> = vec![self.status.label(locale).to_owned()];

        if let Some(health) = self.health_percent() {
            match locale {
                DisplayLocale::En => parts.push(format!("Health {health}%")),
                DisplayLocale::ZhCn => parts.push(format!("健康度 {health}%")),
            }
        }
        if let Some(w) = self.watts() {
            parts.push(format!("{w:.1} W"));
        }
        if let Some(cycles) = self.cycle_count {
            match locale {
                DisplayLocale::En => parts.push(format!("{cycles} cycles")),
                DisplayLocale::ZhCn => parts.push(format!("{cycles} 次循环")),
            }
        }
        if let Some(temp) = self.temperature_celsius() {
            parts.push(format!("{temp:.1} °C"));
        }

        parts.join(" · ")
    }
}

/// Safely parse a Linux `/sys/class/power_supply/*/uevent` file into [`BatteryHealthTelemetry`].
///
/// Supports both energy-reporting (`POWER_SUPPLY_ENERGY_*`, `POWER_SUPPLY_POWER_NOW`)
/// and charge-reporting (`POWER_SUPPLY_CHARGE_*`, `POWER_SUPPLY_CURRENT_NOW`,
/// `POWER_SUPPLY_VOLTAGE_*`) batteries such as Qualcomm `qcom-battmgr` on Odin 3 ARM64.
/// Malformed lines, overflow values, and out-of-range sentinels are ignored safely.
pub(crate) fn parse_power_supply_uevent(uevent: &str) -> BatteryHealthTelemetry {
    let mut telemetry = BatteryHealthTelemetry::default();

    let mut charge_full_design_uah: Option<u64> = None;
    let mut charge_full_uah: Option<u64> = None;
    let mut charge_now_uah: Option<u64> = None;
    let mut current_now_ua: Option<i64> = None;
    let mut voltage_min_design_uv: Option<u64> = None;
    let mut voltage_now_uv: Option<u64> = None;

    for line in uevent.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        let val = raw_val.trim();
        if val.is_empty() {
            continue;
        }

        match key {
            "POWER_SUPPLY_STATUS" => {
                telemetry.status = BatteryStatus::parse(val);
            }
            "POWER_SUPPLY_ENERGY_FULL_DESIGN" => {
                telemetry.design_capacity_uwh = parse_plausible_energy_uwh(val);
            }
            "POWER_SUPPLY_ENERGY_FULL" => {
                telemetry.full_capacity_uwh = parse_plausible_energy_uwh(val);
            }
            "POWER_SUPPLY_ENERGY_NOW" => {
                telemetry.energy_now_uwh = val
                    .parse::<u64>()
                    .ok()
                    .filter(|&v| v <= MAX_PLAUSIBLE_ENERGY_UWH);
            }
            "POWER_SUPPLY_POWER_NOW" => {
                telemetry.power_now_uw = val
                    .parse::<i64>()
                    .ok()
                    .filter(|pw| pw.unsigned_abs() <= MAX_PLAUSIBLE_POWER_UW);
            }
            "POWER_SUPPLY_CYCLE_COUNT" => {
                telemetry.cycle_count = val
                    .parse::<u32>()
                    .ok()
                    .filter(|&c| c <= MAX_PLAUSIBLE_CYCLE_COUNT);
            }
            "POWER_SUPPLY_TEMP" => {
                telemetry.temperature_deci_c = val
                    .parse::<i16>()
                    .ok()
                    .filter(|deci| (MIN_BATTERY_TEMP_DECI_C..=MAX_BATTERY_TEMP_DECI_C).contains(deci));
            }
            "POWER_SUPPLY_CHARGE_FULL_DESIGN" => {
                charge_full_design_uah = parse_plausible_charge_uah(val);
            }
            "POWER_SUPPLY_CHARGE_FULL" => {
                charge_full_uah = parse_plausible_charge_uah(val);
            }
            "POWER_SUPPLY_CHARGE_NOW" => {
                charge_now_uah = val
                    .parse::<u64>()
                    .ok()
                    .filter(|&v| v <= MAX_PLAUSIBLE_CHARGE_UAH);
            }
            "POWER_SUPPLY_CURRENT_NOW" => {
                current_now_ua = val
                    .parse::<i64>()
                    .ok()
                    .filter(|ua| ua.unsigned_abs() <= MAX_PLAUSIBLE_CURRENT_UA);
            }
            "POWER_SUPPLY_VOLTAGE_MIN_DESIGN" => {
                voltage_min_design_uv = parse_plausible_voltage_uv(val);
            }
            "POWER_SUPPLY_VOLTAGE_NOW" => {
                voltage_now_uv = parse_plausible_voltage_uv(val);
            }
            _ => {}
        }
    }

    // Fallback: derive uWh from uAh * nominal voltage when ENERGY_* keys are absent.
    let nominal_uv = voltage_min_design_uv.or(voltage_now_uv);
    if let Some(uv) = nominal_uv {
        if telemetry.design_capacity_uwh.is_none() {
            telemetry.design_capacity_uwh =
                charge_full_design_uah.and_then(|uah| uah_uv_to_uwh(uah, uv));
        }
        if telemetry.full_capacity_uwh.is_none() {
            telemetry.full_capacity_uwh = charge_full_uah.and_then(|uah| uah_uv_to_uwh(uah, uv));
        }
        if telemetry.energy_now_uwh.is_none() {
            telemetry.energy_now_uwh = charge_now_uah.and_then(|uah| uah_uv_to_uwh(uah, uv));
        }
    }

    // Fallback: derive uW from CURRENT_NOW * VOLTAGE_NOW when POWER_NOW is absent.
    if telemetry.power_now_uw.is_none() {
        let fallback_uw = current_now_ua
            .zip(voltage_now_uv.or(voltage_min_design_uv))
            .and_then(|(ua, uv)| {
                let abs_uw = (u128::from(ua.unsigned_abs()) * u128::from(uv)) / 1_000_000;
                if abs_uw <= u128::from(MAX_PLAUSIBLE_POWER_UW) {
                    let signed = if ua < 0 { -(abs_uw as i64) } else { abs_uw as i64 };
                    Some(signed)
                } else {
                    None
                }
            });
        telemetry.power_now_uw = fallback_uw;
    }

    telemetry
}

fn parse_plausible_energy_uwh(raw: &str) -> Option<u64> {
    raw.parse::<u64>()
        .ok()
        .filter(|&v| v > 0 && v <= MAX_PLAUSIBLE_ENERGY_UWH)
}

fn parse_plausible_charge_uah(raw: &str) -> Option<u64> {
    raw.parse::<u64>()
        .ok()
        .filter(|&v| v > 0 && v <= MAX_PLAUSIBLE_CHARGE_UAH)
}

fn parse_plausible_voltage_uv(raw: &str) -> Option<u64> {
    raw.parse::<u64>()
        .ok()
        .filter(|v| (MIN_PLAUSIBLE_VOLTAGE_UV..=MAX_PLAUSIBLE_VOLTAGE_UV).contains(v))
}

fn uah_uv_to_uwh(uah: u64, uv: u64) -> Option<u64> {
    let uwh = (u128::from(uah) * u128::from(uv)) / 1_000_000;
    u64::try_from(uwh).ok()
}

/// Single Linux thermal zone reading (e.g. `thermal_zone0` / SoC / GPU / Battery).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ThermalZoneReading {
    pub zone_name: String,
    pub label: String,
    pub temp_celsius: f32,
}

impl ThermalZoneReading {
    /// Construct a [`ThermalZoneReading`] by parsing a raw sysfs millicelsius string.
    pub(crate) fn from_sysfs_millicelsius(
        zone_name: impl Into<String>,
        label: impl Into<String>,
        raw_millicelsius: &str,
    ) -> Option<Self> {
        let temp_celsius = parse_thermal_millicelsius(raw_millicelsius)?;
        Some(Self {
            zone_name: zone_name.into(),
            label: label.into(),
            temp_celsius,
        })
    }

    /// Format the thermal zone reading in `en` or `zh-CN`.
    pub(crate) fn format_reading(&self, locale: DisplayLocale) -> String {
        let display_name = if self.label.trim().is_empty() {
            self.zone_name.trim()
        } else {
            self.label.trim()
        };
        match locale {
            DisplayLocale::En => format!("{display_name}: {:.1} °C", self.temp_celsius),
            DisplayLocale::ZhCn => format!("{display_name}：{:.1} °C", self.temp_celsius),
        }
    }
}

/// Safely parse a Linux sysfs thermal zone temperature in millidegrees Celsius
/// (e.g. `"45200"` -> `Some(45.2)`).
///
/// Rejects empty strings, non-integers (including `"NaN"` / `"inf"`), negative
/// values (such as uninitialized `-273000` sensor sentinels), and overflow or
/// implausibly high readings above `200.0 °C`.
pub(crate) fn parse_thermal_millicelsius(raw: &str) -> Option<f32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let millicelsius = trimmed.parse::<i64>().ok()?;
    if !(MIN_THERMAL_MILLICELSIUS..=MAX_THERMAL_MILLICELSIUS).contains(&millicelsius) {
        return None;
    }
    let celsius = (millicelsius as f64 / 1000.0) as f32;
    if !celsius.is_finite() || !(0.0..=200.0).contains(&celsius) {
        return None;
    }
    Some(celsius)
}

/// Physical storage medium classification for SteamOS Storage Health display.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum StorageKind {
    #[default]
    InternalStorage,
    MicroSd,
    ExternalUsb,
}

impl StorageKind {
    /// Localized label in `en` or `zh-CN`.
    pub(crate) const fn label(self, locale: DisplayLocale) -> &'static str {
        match (self, locale) {
            (Self::InternalStorage, DisplayLocale::En) => "Internal Storage",
            (Self::MicroSd, DisplayLocale::En) => "microSD Card",
            (Self::ExternalUsb, DisplayLocale::En) => "External USB",
            (Self::InternalStorage, DisplayLocale::ZhCn) => "内部存储",
            (Self::MicroSd, DisplayLocale::ZhCn) => "microSD 卡",
            (Self::ExternalUsb, DisplayLocale::ZhCn) => "外接 USB 存储",
        }
    }
}

/// Read-only storage drive health tier derived from capacity and free headroom.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DriveHealthLevel {
    Healthy,
    HighUsage,
    LowSpace,
    #[default]
    Unavailable,
}

impl DriveHealthLevel {
    /// Localized status label in `en` or `zh-CN`.
    pub(crate) const fn label(self, locale: DisplayLocale) -> &'static str {
        match (self, locale) {
            (Self::Healthy, DisplayLocale::En) => "Healthy",
            (Self::HighUsage, DisplayLocale::En) => "High Usage",
            (Self::LowSpace, DisplayLocale::En) => "Low Space",
            (Self::Unavailable, DisplayLocale::En) => "Unavailable",
            (Self::Healthy, DisplayLocale::ZhCn) => "健康",
            (Self::HighUsage, DisplayLocale::ZhCn) => "空间紧张",
            (Self::LowSpace, DisplayLocale::ZhCn) => "空间不足",
            (Self::Unavailable, DisplayLocale::ZhCn) => "不可用",
        }
    }
}

/// Classify a library or mount path into a [`StorageKind`] without performing any I/O.
pub(crate) fn classify_storage_kind(path: &std::path::Path) -> StorageKind {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if lower.contains("mmcblk")
        || lower.contains("sdcard")
        || lower.contains("sd_card")
        || lower.contains("/run/media/")
        || lower.contains("/mnt/sd")
        || lower.contains("/media/")
    {
        if lower.contains("usb") {
            StorageKind::ExternalUsb
        } else {
            StorageKind::MicroSd
        }
    } else if lower.contains("usb") {
        StorageKind::ExternalUsb
    } else {
        StorageKind::InternalStorage
    }
}

/// Parse the filesystem type for the longest matching mount point in `/proc/mounts` content.
pub(crate) fn parse_proc_mounts_fs(proc_mounts: &str, target: &std::path::Path) -> Option<String> {
    let target_str = target.to_string_lossy();
    let mut best_len = 0usize;
    let mut best_fs: Option<String> = None;
    for line in proc_mounts.lines() {
        let mut parts = line.split_whitespace();
        let Some(_dev) = parts.next() else { continue };
        let Some(mount_raw) = parts.next() else { continue };
        let Some(fs_type) = parts.next() else { continue };
        let mount = mount_raw.replace("\\040", " ");
        let matches = if mount == "/" {
            target_str.starts_with('/')
        } else {
            target_str == mount
                || target_str
                    .strip_prefix(&mount)
                    .is_some_and(|rest| rest.starts_with('/'))
        };
        if matches && mount.len() >= best_len {
            best_len = mount.len();
            best_fs = Some(fs_type.to_owned());
        }
    }
    best_fs
}

/// Mounted storage volume summary for SteamOS Storage Health.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct StorageMountSummary {
    pub label: String,
    pub mount_point: String,
    pub kind: StorageKind,
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub filesystem: String,
}

impl StorageMountSummary {
    /// Bytes currently used on the mount (`total_bytes.saturating_sub(available_bytes)`).
    pub(crate) const fn used_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.available_bytes)
    }

    /// Storage usage percentage in `0.0..=100.0`, or `None` when `total_bytes == 0`.
    pub(crate) fn usage_percent(&self) -> Option<f32> {
        if self.total_bytes == 0 {
            return None;
        }
        let used = self.used_bytes();
        let pct = (used as f64 / self.total_bytes as f64) * 100.0;
        Some(pct.clamp(0.0, 100.0) as f32)
    }

    /// Derive a read-only [`DriveHealthLevel`] from mount capacity and free headroom.
    pub(crate) fn health_level(&self) -> DriveHealthLevel {
        let Some(pct) = self.usage_percent() else {
            return DriveHealthLevel::Unavailable;
        };
        if self.available_bytes < LOW_SPACE_THRESHOLD_BYTES || pct >= 95.0 {
            DriveHealthLevel::LowSpace
        } else if pct >= 85.0 {
            DriveHealthLevel::HighUsage
        } else {
            DriveHealthLevel::Healthy
        }
    }

    /// Format a compact read-only drive health badge suitable for `Settings -> Storage`.
    pub(crate) fn format_drive_health_badge(&self, locale: DisplayLocale) -> String {
        let level = self.health_level();
        let status = level.label(locale);
        let kind = self.kind.label(locale);
        let fs = self.filesystem.trim();
        let Some(pct) = self.usage_percent() else {
            return match locale {
                DisplayLocale::En => format!("{status} · {kind}"),
                DisplayLocale::ZhCn => format!("{status} · {kind}"),
            };
        };
        let avail = format_bytes_human(self.available_bytes.min(self.total_bytes));
        let fs_part = if fs.is_empty() {
            String::new()
        } else {
            format!(" · {fs}")
        };
        match locale {
            DisplayLocale::En => {
                format!("{status} · {kind}{fs_part} · {pct:.0}% used ({avail} free)")
            }
            DisplayLocale::ZhCn => {
                format!("{status} · {kind}{fs_part} · 已用 {pct:.0}%（可用 {avail}）")
            }
        }
    }

    /// Format a storage mount summary in `en` or `zh-CN`.
    pub(crate) fn format_summary(&self, locale: DisplayLocale) -> String {
        let name = if self.label.trim().is_empty() {
            self.kind.label(locale)
        } else {
            self.label.trim()
        };
        let used_str = format_bytes_human(self.used_bytes());
        let total_str = format_bytes_human(self.total_bytes);
        let avail_str = format_bytes_human(self.available_bytes.min(self.total_bytes));
        let fs = if self.filesystem.trim().is_empty() {
            "unknown"
        } else {
            self.filesystem.trim()
        };

        match (self.usage_percent(), locale) {
            (Some(pct), DisplayLocale::En) => {
                format!("{name} ({fs}): {used_str} / {total_str} ({pct:.1}% used, {avail_str} free)")
            }
            (None, DisplayLocale::En) => {
                format!("{name} ({fs}): Unavailable")
            }
            (Some(pct), DisplayLocale::ZhCn) => {
                format!("{name}（{fs}）：已用 {used_str} / {total_str}（{pct:.1}%，可用 {avail_str}）")
            }
            (None, DisplayLocale::ZhCn) => {
                format!("{name}（{fs}）：不可用")
            }
        }
    }
}

/// Format a byte count into a human-readable SI size string (`MB`, `GB`, or `TB`).
///
/// Uses decimal SI units (`1 GB = 10^9 B`, `1 TB = 10^12 B`) to match storage
/// device capacity labels and SteamOS Storage settings.
pub(crate) fn format_bytes_human(bytes: u64) -> String {
    const MB: f64 = 1_000_000.0;
    const GB: f64 = 1_000_000_000.0;
    const TB: f64 = 1_000_000_000_000.0;

    let b = bytes as f64;
    if b >= TB {
        format!("{:.2} TB", b / TB)
    } else if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if bytes >= 1_000_000 {
        format!("{:.0} MB", b / MB)
    } else if bytes == 0 {
        "0 MB".to_owned()
    } else {
        format!("{:.2} MB", b / MB)
    }
}

/// Strictly read-only status summary for `Odin3 NPU Power 0.1.1` / `vela-npu.service`.
///
/// # Invariant
/// `writable` is ALWAYS `false` and [`Self::is_read_only`] is ALWAYS `true`.
/// Aurora never writes to `/run/vela-npu/power/` and never toggles `vela-npu.service`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ReadOnlyNpuSummary {
    pub active: bool,
    pub preset_label: String,
    pub hmx_temp_c: Option<f32>,
    pub hvx_temp_c: Option<f32>,
    pub ddr_temp_c: Option<f32>,
    /// Private field enforcing the strictly read-only invariant (`false` always).
    writable: bool,
}

impl Default for ReadOnlyNpuSummary {
    fn default() -> Self {
        Self {
            active: false,
            preset_label: String::new(),
            hmx_temp_c: None,
            hvx_temp_c: None,
            ddr_temp_c: None,
            writable: false,
        }
    }
}

impl ReadOnlyNpuSummary {
    /// Create a strictly read-only NPU summary.
    ///
    /// Invalid temperatures (NaN, infinite, negative, or above `200.0 °C`) are
    /// sanitized to `None`. `writable` is unconditionally `false`.
    pub(crate) fn new(
        active: bool,
        preset_label: impl Into<String>,
        hmx_temp_c: Option<f32>,
        hvx_temp_c: Option<f32>,
        ddr_temp_c: Option<f32>,
    ) -> Self {
        Self {
            active,
            preset_label: preset_label.into(),
            hmx_temp_c: sanitize_temp_c(hmx_temp_c),
            hvx_temp_c: sanitize_temp_c(hvx_temp_c),
            ddr_temp_c: sanitize_temp_c(ddr_temp_c),
            writable: false,
        }
    }

    /// Parse read-only telemetry strings (for example from read-only inspection of
    /// `vela-npu.service` status and thermal sensors) without performing any writes.
    pub(crate) fn parse_read_only(
        service_state: &str,
        preset_label: &str,
        hmx_millicelsius: Option<&str>,
        hvx_millicelsius: Option<&str>,
        ddr_millicelsius: Option<&str>,
    ) -> Self {
        let active = service_state.trim().eq_ignore_ascii_case("active");
        Self::new(
            active,
            preset_label.trim(),
            hmx_millicelsius.and_then(parse_thermal_millicelsius),
            hvx_millicelsius.and_then(parse_thermal_millicelsius),
            ddr_millicelsius.and_then(parse_thermal_millicelsius),
        )
    }

    /// Always returns `false`: Odin 3 NPU Power 0.1.1 is strictly read-only in Aurora.
    pub(crate) const fn writable(&self) -> bool {
        self.writable
    }

    /// Read-only invariant check; always returns `true`.
    pub(crate) const fn is_read_only(&self) -> bool {
        !self.writable
    }

    /// Format a read-only NPU status summary in `en` or `zh-CN`.
    pub(crate) fn format_summary(&self, locale: DisplayLocale) -> String {
        let state = match (self.active, locale) {
            (true, DisplayLocale::En) => "Active",
            (false, DisplayLocale::En) => "Inactive",
            (true, DisplayLocale::ZhCn) => "运行中",
            (false, DisplayLocale::ZhCn) => "未运行",
        };
        let preset = if self.preset_label.trim().is_empty() {
            match locale {
                DisplayLocale::En => "Unknown",
                DisplayLocale::ZhCn => "未知",
            }
        } else {
            self.preset_label.trim()
        };

        let mut temps: Vec<String> = Vec::new();
        if let Some(t) = self.hmx_temp_c {
            temps.push(format!("HMX {t:.1} °C"));
        }
        if let Some(t) = self.hvx_temp_c {
            temps.push(format!("HVX {t:.1} °C"));
        }
        if let Some(t) = self.ddr_temp_c {
            temps.push(format!("DDR {t:.1} °C"));
        }

        let temps_suffix = if temps.is_empty() {
            String::new()
        } else {
            format!(" · {}", temps.join(" / "))
        };

        match locale {
            DisplayLocale::En => {
                format!("Odin3 NPU Power ({state}, {preset}, Read-Only){temps_suffix}")
            }
            DisplayLocale::ZhCn => {
                format!("Odin3 NPU 功耗（{state}，{preset}，只读）{temps_suffix}")
            }
        }
    }
}

fn sanitize_temp_c(temp: Option<f32>) -> Option<f32> {
    temp.filter(|t| t.is_finite() && (0.0..=200.0).contains(t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uevent_parses_energy_based_battery() {
        let sample = "\
POWER_SUPPLY_NAME=BAT0
POWER_SUPPLY_STATUS=Discharging
POWER_SUPPLY_ENERGY_FULL_DESIGN=50000000
POWER_SUPPLY_ENERGY_FULL=46000000
POWER_SUPPLY_ENERGY_NOW=23000000
POWER_SUPPLY_POWER_NOW=12500000
POWER_SUPPLY_CYCLE_COUNT=42
POWER_SUPPLY_TEMP=345
";
        let tel = parse_power_supply_uevent(sample);
        assert_eq!(tel.status, BatteryStatus::Discharging);
        assert_eq!(tel.design_capacity_uwh, Some(50_000_000));
        assert_eq!(tel.full_capacity_uwh, Some(46_000_000));
        assert_eq!(tel.energy_now_uwh, Some(23_000_000));
        assert_eq!(tel.power_now_uw, Some(12_500_000));
        assert_eq!(tel.cycle_count, Some(42));
        assert_eq!(tel.temperature_deci_c, Some(345));
        assert_eq!(tel.health_percent(), Some(92));
        assert_eq!(tel.charge_percent(), Some(50));
        assert!((tel.watts().unwrap() - 12.5).abs() < 0.001);
        assert!((tel.temperature_celsius().unwrap() - 34.5).abs() < 0.001);

        let en = tel.format_summary(DisplayLocale::En);
        assert!(en.contains("Discharging"));
        assert!(en.contains("Health 92%"));
        assert!(en.contains("12.5 W"));
        assert!(en.contains("42 cycles"));
        assert!(en.contains("34.5 °C"));

        let zh = tel.format_summary(DisplayLocale::ZhCn);
        assert!(zh.contains("放电中"));
        assert!(zh.contains("健康度 92%"));
        assert!(zh.contains("42 次循环"));
    }

    #[test]
    fn uevent_parses_charge_based_qcom_battmgr_fallback() {
        let sample = "\
POWER_SUPPLY_STATUS=Charging
POWER_SUPPLY_CHARGE_FULL_DESIGN=8000000
POWER_SUPPLY_CHARGE_FULL=7600000
POWER_SUPPLY_CHARGE_NOW=3800000
POWER_SUPPLY_VOLTAGE_MIN_DESIGN=3850000
POWER_SUPPLY_VOLTAGE_NOW=4000000
POWER_SUPPLY_CURRENT_NOW=-2500000
POWER_SUPPLY_CYCLE_COUNT=18
POWER_SUPPLY_TEMP=312
";
        let tel = parse_power_supply_uevent(sample);
        assert_eq!(tel.status, BatteryStatus::Charging);
        // 8_000_000 uAh * 3.85 V = 30_800_000 uWh
        assert_eq!(tel.design_capacity_uwh, Some(30_800_000));
        // 7_600_000 uAh * 3.85 V = 29_260_000 uWh
        assert_eq!(tel.full_capacity_uwh, Some(29_260_000));
        assert_eq!(tel.health_percent(), Some(95));
        // |-2.5 A| * 4.0 V = 10.0 W
        assert!((tel.watts().unwrap() - 10.0).abs() < 0.001);
        assert_eq!(tel.cycle_count, Some(18));
    }

    #[test]
    fn uevent_rejects_malformed_lines_and_sentinels() {
        let sample = "\
# comment
MALFORMED_LINE_WITHOUT_EQUALS
POWER_SUPPLY_STATUS=Not Charging
POWER_SUPPLY_ENERGY_FULL_DESIGN=0
POWER_SUPPLY_ENERGY_FULL=abc
POWER_SUPPLY_POWER_NOW=4294967295
POWER_SUPPLY_TEMP=9999
POWER_SUPPLY_CYCLE_COUNT=-5
";
        let tel = parse_power_supply_uevent(sample);
        assert_eq!(tel.status, BatteryStatus::NotCharging);
        assert_eq!(tel.design_capacity_uwh, None);
        assert_eq!(tel.full_capacity_uwh, None);
        assert_eq!(tel.power_now_uw, None);
        assert_eq!(tel.watts(), None);
        assert_eq!(tel.temperature_deci_c, None);
        assert_eq!(tel.temperature_celsius(), None);
        assert_eq!(tel.cycle_count, None);
        assert_eq!(tel.health_percent(), None);
    }

    #[test]
    fn battery_health_clamps_and_handles_edge_cases() {
        // Above 100% (new cell over-spec) clamps to 100%.
        let over_spec = BatteryHealthTelemetry {
            design_capacity_uwh: Some(40_000_000),
            full_capacity_uwh: Some(42_500_000),
            ..Default::default()
        };
        assert_eq!(over_spec.health_percent(), Some(100));

        // Zero design capacity must not divide by zero.
        let zero_design = BatteryHealthTelemetry {
            design_capacity_uwh: Some(0),
            full_capacity_uwh: Some(10_000_000),
            ..Default::default()
        };
        assert_eq!(zero_design.health_percent(), None);

        // Zero full capacity -> 0%.
        let dead = BatteryHealthTelemetry {
            design_capacity_uwh: Some(40_000_000),
            full_capacity_uwh: Some(0),
            ..Default::default()
        };
        assert_eq!(dead.health_percent(), Some(0));

        // Large values do not overflow u64 multiplication.
        let huge = BatteryHealthTelemetry {
            design_capacity_uwh: Some(u64::MAX),
            full_capacity_uwh: Some(u64::MAX / 2),
            ..Default::default()
        };
        assert_eq!(huge.health_percent(), Some(50));

        // Negative power_now_uw returns magnitude; i64::MIN is rejected safely.
        let neg_power = BatteryHealthTelemetry {
            power_now_uw: Some(-15_250_000),
            ..Default::default()
        };
        assert!((neg_power.watts().unwrap() - 15.25).abs() < 0.001);

        let min_i64_power = BatteryHealthTelemetry {
            power_now_uw: Some(i64::MIN),
            ..Default::default()
        };
        assert_eq!(min_i64_power.watts(), None);
    }

    #[test]
    fn thermal_millicelsius_parsing_and_edge_cases() {
        assert!((parse_thermal_millicelsius("45200").unwrap() - 45.2).abs() < 0.001);
        assert!((parse_thermal_millicelsius("  0 \n").unwrap() - 0.0).abs() < 0.001);
        assert!((parse_thermal_millicelsius("200000").unwrap() - 200.0).abs() < 0.001);

        // Reject bogus negative, NaN, inf, non-numeric, and overflow readings.
        assert_eq!(parse_thermal_millicelsius("-1"), None);
        assert_eq!(parse_thermal_millicelsius("-273000"), None);
        assert_eq!(parse_thermal_millicelsius("NaN"), None);
        assert_eq!(parse_thermal_millicelsius("inf"), None);
        assert_eq!(parse_thermal_millicelsius("45.2"), None);
        assert_eq!(parse_thermal_millicelsius(""), None);
        assert_eq!(parse_thermal_millicelsius("200001"), None);
        assert_eq!(parse_thermal_millicelsius("2147483647"), None);
        assert_eq!(parse_thermal_millicelsius("999999999999999999999999"), None);

        let reading =
            ThermalZoneReading::from_sysfs_millicelsius("thermal_zone0", "SoC", "62400").unwrap();
        assert_eq!(reading.zone_name, "thermal_zone0");
        assert_eq!(reading.format_reading(DisplayLocale::En), "SoC: 62.4 °C");
        assert_eq!(reading.format_reading(DisplayLocale::ZhCn), "SoC：62.4 °C");
    }

    #[test]
    fn storage_usage_math_and_human_formatting() {
        assert_eq!(format_bytes_human(0), "0 MB");
        assert_eq!(format_bytes_human(512_000_000), "512 MB");
        assert_eq!(format_bytes_human(1_500_000_000), "1.5 GB");
        assert_eq!(format_bytes_human(512_000_000_000), "512.0 GB");
        assert_eq!(format_bytes_human(1_000_000_000_000), "1.00 TB");
        assert_eq!(format_bytes_human(2_500_000_000_000), "2.50 TB");

        let mount = StorageMountSummary {
            label: "Internal NVMe".into(),
            mount_point: "/".into(),
            kind: StorageKind::InternalStorage,
            total_bytes: 512_000_000_000,
            available_bytes: 384_000_000_000,
            filesystem: "ext4".into(),
        };
        assert_eq!(mount.used_bytes(), 128_000_000_000);
        assert!((mount.usage_percent().unwrap() - 25.0).abs() < 0.01);

        let en = mount.format_summary(DisplayLocale::En);
        assert!(en.contains("128.0 GB / 512.0 GB"));
        assert!(en.contains("25.0%"));
        let zh = mount.format_summary(DisplayLocale::ZhCn);
        assert!(zh.contains("已用 128.0 GB / 512.0 GB"));
        assert!(zh.contains("可用 384.0 GB"));

        // Zero total capacity returns None rather than NaN/Inf.
        let zero = StorageMountSummary::default();
        assert_eq!(zero.usage_percent(), None);

        // Available > total saturates cleanly to 0% used.
        let weird = StorageMountSummary {
            total_bytes: 100_000_000_000,
            available_bytes: 120_000_000_000,
            ..Default::default()
        };
        assert_eq!(weird.used_bytes(), 0);
        assert_eq!(weird.usage_percent(), Some(0.0));
    }

    #[test]
    fn read_only_npu_invariant_is_enforced() {
        let default_npu = ReadOnlyNpuSummary::default();
        assert!(!default_npu.writable());
        assert!(!default_npu.writable);
        assert!(default_npu.is_read_only());

        let constructed = ReadOnlyNpuSummary::new(
            true,
            "Balanced",
            Some(54.2),
            Some(f32::NAN),
            Some(-10.0),
        );
        assert!(!constructed.writable());
        assert!(!constructed.writable);
        assert!(constructed.is_read_only());
        assert_eq!(constructed.hmx_temp_c, Some(54.2));
        assert_eq!(constructed.hvx_temp_c, None);
        assert_eq!(constructed.ddr_temp_c, None);

        let parsed = ReadOnlyNpuSummary::parse_read_only(
            "active\n",
            "Performance",
            Some("58500"),
            Some("56100"),
            Some("49000"),
        );
        assert!(parsed.active);
        assert!(!parsed.writable());
        assert!(parsed.is_read_only());
        assert_eq!(parsed.preset_label, "Performance");

        let en = parsed.format_summary(DisplayLocale::En);
        assert!(en.contains("Read-Only"));
        assert!(en.contains("HMX 58.5 °C"));
        assert!(en.contains("HVX 56.1 °C"));
        assert!(en.contains("DDR 49.0 °C"));

        let zh = parsed.format_summary(DisplayLocale::ZhCn);
        assert!(zh.contains("只读"));
        assert!(zh.contains("运行中"));
        assert!(zh.contains("HMX 58.5 °C"));
    }

    #[test]
    fn system_summary_os_release_and_bilingual_formatting() {
        let os_release = "\
NAME=\"SteamOS\"
VERSION_ID=\"3.7\"
PRETTY_NAME=\"SteamOS 3.7 (Odin 3)\"
";
        let (name, ver) = OdinSystemSummary::parse_os_release(os_release);
        assert_eq!(name.as_deref(), Some("SteamOS"));
        assert_eq!(ver.as_deref(), Some("3.7"));

        assert_eq!(UpdateChannel::parse("Stable"), Some(UpdateChannel::Stable));
        assert_eq!(UpdateChannel::parse("BETA"), Some(UpdateChannel::Beta));
        assert_eq!(UpdateChannel::parse("preview"), Some(UpdateChannel::Preview));
        assert_eq!(UpdateChannel::parse("invalid"), None);

        let summary = OdinSystemSummary {
            os_name: "SteamOS".into(),
            os_version: "3.7".into(),
            kernel_release: "6.12.1-odin3".into(),
            desktop_compositor: "Gamescope".into(),
            mesa_driver: "Turnip 25.0".into(),
            fex_version: "FEX-2501".into(),
            proton_default: "Proton 9.0".into(),
            aurora_build: "1.0.0-rc7".into(),
            update_channel: UpdateChannel::Preview,
        };

        let en_rows = summary.format_rows(DisplayLocale::En);
        assert_eq!(en_rows[0], ("OS Version", "SteamOS 3.7".into()));
        assert_eq!(en_rows[7], ("Update Channel", "Preview".into()));

        let zh_rows = summary.format_rows(DisplayLocale::ZhCn);
        assert_eq!(zh_rows[0], ("系统版本", "SteamOS 3.7".into()));
        assert_eq!(zh_rows[7], ("更新通道", "预览版".into()));

        assert_eq!(DisplayLocale::from(Lang::SimplifiedChinese), DisplayLocale::ZhCn);
        assert_eq!(DisplayLocale::from(Lang::English), DisplayLocale::En);
        assert_eq!(StorageKind::MicroSd.label(DisplayLocale::ZhCn), "microSD 卡");
        assert_eq!(StorageKind::ExternalUsb.label(DisplayLocale::En), "External USB");
    }

    #[test]
    fn qcom_battmgr_u32_wraparound_sentinels_are_rejected() {
        let wrap = "\
POWER_SUPPLY_STATUS=Discharging
POWER_SUPPLY_POWER_NOW=4294967295
POWER_SUPPLY_CURRENT_NOW=4294967295
POWER_SUPPLY_VOLTAGE_NOW=4294967295
POWER_SUPPLY_CHARGE_FULL_DESIGN=4294967295
POWER_SUPPLY_CHARGE_FULL=4294967295
POWER_SUPPLY_CHARGE_NOW=4294967295
POWER_SUPPLY_CYCLE_COUNT=4294967295
POWER_SUPPLY_TEMP=4294967295
";
        let tel = parse_power_supply_uevent(wrap);
        assert_eq!(tel.status, BatteryStatus::Discharging);
        assert_eq!(tel.power_now_uw, None);
        assert_eq!(tel.watts(), None);
        assert_eq!(tel.design_capacity_uwh, None);
        assert_eq!(tel.full_capacity_uwh, None);
        assert_eq!(tel.energy_now_uwh, None);
        assert_eq!(tel.cycle_count, None);
        assert_eq!(tel.temperature_deci_c, None);
        assert_eq!(tel.health_percent(), None);
        assert_eq!(tel.charge_percent(), None);
    }

    #[test]
    fn drive_health_classification_and_formatting() {
        let healthy = StorageMountSummary {
            label: "Internal".into(),
            mount_point: "/home/odin/.local/share/Steam".into(),
            kind: classify_storage_kind(std::path::Path::new("/home/odin/.local/share/Steam")),
            total_bytes: 512_000_000_000,
            available_bytes: 320_000_000_000,
            filesystem: "ext4".into(),
        };
        assert_eq!(healthy.kind, StorageKind::InternalStorage);
        assert_eq!(healthy.health_level(), DriveHealthLevel::Healthy);
        let en_badge = healthy.format_drive_health_badge(DisplayLocale::En);
        assert!(en_badge.contains("Healthy"));
        assert!(en_badge.contains("ext4"));
        let zh_badge = healthy.format_drive_health_badge(DisplayLocale::ZhCn);
        assert!(zh_badge.contains("健康"));

        let high = StorageMountSummary {
            kind: classify_storage_kind(std::path::Path::new("/run/media/mmcblk0p1/SteamLibrary")),
            total_bytes: 100_000_000_000,
            available_bytes: 10_000_000_000,
            filesystem: "btrfs".into(),
            ..Default::default()
        };
        assert_eq!(high.kind, StorageKind::MicroSd);
        assert_eq!(high.health_level(), DriveHealthLevel::HighUsage);

        let low = StorageMountSummary {
            kind: StorageKind::MicroSd,
            total_bytes: 100_000_000_000,
            available_bytes: 128 * 1024 * 1024,
            filesystem: "exfat".into(),
            ..Default::default()
        };
        assert_eq!(low.health_level(), DriveHealthLevel::LowSpace);

        let unavail = StorageMountSummary::default();
        assert_eq!(unavail.health_level(), DriveHealthLevel::Unavailable);

        let mounts = "\
/dev/nvme0n1p2 / ext4 rw,relatime 0 0
/dev/mmcblk0p1 /run/media/mmcblk0p1 btrfs rw,noatime 0 0
";
        assert_eq!(
            parse_proc_mounts_fs(mounts, std::path::Path::new("/home/odin/.local/share/Steam")).as_deref(),
            Some("ext4")
        );
        assert_eq!(
            parse_proc_mounts_fs(mounts, std::path::Path::new("/run/media/mmcblk0p1/SteamLibrary")).as_deref(),
            Some("btrfs")
        );
    }
}
