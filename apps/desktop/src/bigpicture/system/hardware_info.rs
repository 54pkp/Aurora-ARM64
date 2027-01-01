//! SteamOS System Info, Storage Health, and Odin 3 ARM64 Hardware Telemetry models.
//!
//! Pure data models, safe sysfs/uevent parsers, and localized formatting helpers
//! for Steam Game Mode `Settings -> System` parity on Odin 3 ARM64.
//!
//! # Safety & Read-Only Guarantees
//! - All telemetry types in this module are strictly read-only.
//! - [`ReadOnlyNpuSummary`] reports status for `Odin3 NPU Power 0.1.1` / `vela-npu.service`
//!   with an enforced `writable == false` invariant; this module never writes to
//!   `/run/vela-npu/power/` and never starts, stops, or toggles `vela-npu.service`.

use crate::bigpicture::system::accessibility::{const_label, label_for};
use i18n::Lang;

/// Maximum plausible handheld battery power draw in microwatts (250 W).
/// Guards against Qualcomm `qcom-battmgr` unsigned 32-bit wraparound sentinels
/// such as `4294967295` uW (~4294 W).
const MAX_PLAUSIBLE_POWER_UW: u64 = 250_000_000;

/// Maximum plausible instantaneous battery current in microamps (30 A).
#[cfg(any(test, target_os = "linux"))]
const MAX_PLAUSIBLE_CURRENT_UA: u64 = 30_000_000;

/// Plausible battery pack voltage range in microvolts (1 V ..= 30 V).
#[cfg(any(test, target_os = "linux"))]
const MIN_PLAUSIBLE_VOLTAGE_UV: u64 = 1_000_000;
#[cfg(any(test, target_os = "linux"))]
const MAX_PLAUSIBLE_VOLTAGE_UV: u64 = 30_000_000;

/// Maximum plausible battery temperature range in tenths of degrees Celsius (-60.0 C ..= 150.0 C).
const MIN_BATTERY_TEMP_DECI_C: i16 = -600;
const MAX_BATTERY_TEMP_DECI_C: i16 = 1500;

/// Maximum plausible handheld battery capacity in microamp-hours (100 Ah).
const MAX_PLAUSIBLE_CHARGE_UAH: u64 = 100_000_000;

/// Maximum plausible handheld battery energy in microwatt-hours (1000 Wh).
const MAX_PLAUSIBLE_ENERGY_UWH: u64 = 1_000_000_000;

/// Maximum plausible battery cycle count before treating as an uninitialized `u32::MAX` sentinel.
#[cfg(any(test, target_os = "linux"))]
const MAX_PLAUSIBLE_CYCLE_COUNT: u32 = 50_000;

/// Minimum free space (512 MiB) below which a mounted drive is flagged as low-space.
const LOW_SPACE_THRESHOLD_BYTES: u64 = 512 * 1024 * 1024;

/// Plausible thermal zone reading range in millidegrees Celsius (0.0 C ..= 200.0 C).
#[cfg(any(test, target_os = "linux"))]
const MIN_THERMAL_MILLICELSIUS: i64 = 0;
#[cfg(any(test, target_os = "linux"))]
const MAX_THERMAL_MILLICELSIUS: i64 = 200_000;

/// Read-only identifier for the Odin 3 NPU power management daemon.
#[cfg(any(test, target_os = "linux"))]
pub(crate) const ODIN3_NPU_SERVICE_NAME: &str = "vela-npu.service";

/// Read-only runtime directory for Odin 3 NPU power telemetry (never written by Aurora).
#[cfg(any(test, target_os = "linux"))]
pub(crate) const ODIN3_NPU_RUNTIME_DIR: &str = "/run/vela-npu/power";

/// Display locale supported by the formatting helpers in this module.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DisplayLocale {
    #[default]
    En,
    ZhCn,
    Es,
    Fr,
    Ru,
}

impl DisplayLocale {
    /// Convert from the workspace [`i18n::Lang`] enum.
    pub(crate) const fn from_lang(lang: Lang) -> Self {
        match lang {
            Lang::English => Self::En,
            Lang::SimplifiedChinese => Self::ZhCn,
            Lang::Spanish => Self::Es,
            Lang::French => Self::Fr,
            Lang::Russian => Self::Ru,
        }
    }

    const fn lang(self) -> Lang {
        match self {
            Self::En => Lang::English,
            Self::ZhCn => Lang::SimplifiedChinese,
            Self::Es => Lang::Spanish,
            Self::Fr => Lang::French,
            Self::Ru => Lang::Russian,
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

/// The active UI uses the normal catalog formatter. Explicit preview/test locales
/// use the same keys without changing the process-wide language.
macro_rules! telemetry_text {
    ($lang:expr, t!($key:literal, $($name:ident = $value:expr),+ $(,)?)) => {{
        let lang = $lang;
        if lang == i18n::language() {
            i18n::t!($key, $($name = $value),+)
        } else {
            let template = $crate::bigpicture::system::accessibility::fixed_label(lang, $key);
            $crate::bigpicture::system::hardware_info::fill_telemetry_template(
                template, &[$((stringify!($name), ($value).to_string())),+],
            )
        }
    }};
}
pub(crate) use telemetry_text;

/// Substitute each catalog slot once. Inserted preset names and filesystem
/// strings are opaque data, even when they contain text such as "{state}".
pub(crate) fn fill_telemetry_template(template: &str, args: &[(&str, String)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut tail = template;
    while let Some((prefix, after)) = tail.split_once('{') {
        out.push_str(prefix);
        if let Some((name, rest)) = after.split_once('}') {
            if let Some((_, value)) = args.iter().find(|(key, _)| *key == name) {
                out.push_str(value);
                tail = rest;
                continue;
            }
        }
        out.push('{');
        tail = after;
    }
    out.push_str(tail);
    out
}

/// SteamOS / Aurora system update channel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum UpdateChannel {
    #[default]
    Unknown,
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

    /// Catalog label for the explicitly requested UI language.
    pub(crate) const fn label(self, locale: DisplayLocale) -> &'static str {
        match self {
            Self::Unknown => const_label!(locale.lang(), t!("Unknown")),
            Self::Stable => const_label!(locale.lang(), t!("Stable")),
            Self::Beta => const_label!(locale.lang(), t!("Beta")),
            Self::Preview => const_label!(locale.lang(), t!("Preview|update channel")),
        }
    }
}

/// High-level OS, graphics, translation-layer, and build summary for the
/// Steam Game Mode `Settings -> System` panel on Odin 3 ARM64.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct OdinSystemSummary {
    pub os_name: String,
    pub os_version: String,
    /// A fallback PRETTY_NAME is a complete label, not a product prefix.
    os_name_is_complete: bool,
    pub kernel_release: String,
    pub desktop_compositor: String,
    pub mesa_driver: String,
    pub fex_version: String,
    pub proton_default: String,
    pub aurora_build: String,
    pub update_channel: UpdateChannel,
}

/// Read one display value, not shell syntax. In particular do not allow a
/// malformed quoted field to replace a valid earlier identity or fallback.
#[cfg(any(test, target_os = "linux"))]
fn os_release_display_value(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let mut value = String::with_capacity(raw.len());
    if let Some(body) = raw.strip_prefix('"') {
        let mut chars = body.chars();
        loop {
            match chars.next()? {
                '"' if chars.as_str().is_empty() => break,
                '"' => return None,
                '\\' => {
                    let escaped = chars.next()?;
                    if !matches!(escaped, '"' | '\\' | '$' | '\x60') {
                        value.push('\\');
                    }
                    value.push(escaped);
                }
                ch => value.push(ch),
            }
        }
    } else if let Some(body) = raw.strip_prefix('\'') {
        let body = body.strip_suffix('\'')?;
        if body.contains('\'') {
            return None;
        }
        value.push_str(body);
    } else {
        value.push_str(raw);
    }

    let trimmed = value.trim();
    (!trimmed.is_empty() && !trimmed.chars().any(char::is_control)).then(|| trimmed.to_owned())
}

impl OdinSystemSummary {
    /// Parse `os_name` and `os_version` from `/etc/os-release` text.
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn read_os_release_identity(&mut self, content: &str) {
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
            let slot = match key.trim() {
                "NAME" => &mut name,
                "PRETTY_NAME" => &mut pretty_name,
                "VERSION_ID" => &mut version_id,
                "VERSION" => &mut version,
                _ => continue,
            };
            if let Some(value) = os_release_display_value(raw_val) {
                *slot = Some(value);
            }
        }

        self.os_name_is_complete = name.is_none() && pretty_name.is_some();
        self.os_name = name.or(pretty_name).unwrap_or_default();
        self.os_version = version_id.or(version).unwrap_or_default();
    }

    /// Return the device label and any boot readback that needs its own row.
    pub(crate) fn os_identity_details<'a>(&self, booted: Option<&'a str>) -> (String, Option<&'a str>) {
        let name = self.os_name.trim();
        let version = self.os_version.trim();
        let booted = booted.map(str::trim).filter(|value| !value.is_empty());
        if self.os_name_is_complete {
            return (name.to_owned(), booted);
        }
        if name.is_empty() && version.is_empty() {
            return (booted.unwrap_or_default().to_owned(), None);
        }

        // The installed readback's optional build follows a middle dot. Do not
        // join independently read versions unless the release matches exactly.
        let matching_boot = booted.filter(|value| {
            !version.is_empty()
                && value.split_once(" \u{00b7} ").map_or(*value, |(release, _)| release) == version
        });
        let display_version = matching_boot.unwrap_or(version);
        let device = match (name.is_empty(), display_version.is_empty()) {
            (true, _) => display_version.to_owned(),
            (_, true) => name.to_owned(),
            _ => format!("{name} {display_version}"),
        };
        (device, booted.filter(|_| matching_boot.is_none()))
    }

    /// Format labeled rows suitable for the System Info settings section.
    pub(crate) fn format_rows(&self, locale: DisplayLocale) -> Vec<(&'static str, String)> {
        let lang = locale.lang();
        let unknown = label_for!(lang, t!("Unknown"));
        let value_or = |s: &str| {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                unknown.to_owned()
            } else {
                trimmed.to_owned()
            }
        };

        // A missing override and older snapshots containing the English display text
        // both use the existing live translation. An installed tool name is data.
        let proton = match self.proton_default.trim() {
            "" | "Automatic" => label_for!(lang, t!("Automatic")).to_owned(),
            name => name.to_owned(),
        };
        let (os_display, _) = self.os_identity_details(None);
        let os_display = value_or(&os_display);

        vec![
            (label_for!(lang, t!("OS Version")), os_display),
            (label_for!(lang, t!("Kernel")), value_or(&self.kernel_release)),
            (label_for!(lang, t!("Compositor|system info")), value_or(&self.desktop_compositor)),
            (label_for!(lang, t!("Mesa Driver")), value_or(&self.mesa_driver)),
            (label_for!(lang, t!("FEX-Emu|system info")), value_or(&self.fex_version)),
            (label_for!(lang, t!("Default Proton")), proton),
            (label_for!(lang, t!("Aurora Build")), value_or(&self.aurora_build)),
            (label_for!(lang, t!("Update Channel")), self.update_channel.label(locale).to_owned()),
        ]
    }
}

/// Battery charge state reported by Linux `power_supply` sysfs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum BatteryStatus {
    #[cfg(any(test, target_os = "linux"))]
    Charging,
    #[cfg(any(test, target_os = "linux"))]
    Discharging,
    #[cfg(any(test, target_os = "linux"))]
    Full,
    #[cfg(any(test, target_os = "linux"))]
    NotCharging,
    #[default]
    Unknown,
}

impl BatteryStatus {
    /// Parse a `POWER_SUPPLY_STATUS` value case-insensitively.
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "charging" => Self::Charging,
            "discharging" => Self::Discharging,
            "full" => Self::Full,
            "not charging" => Self::NotCharging,
            _ => Self::Unknown,
        }
    }

    /// Catalog label for the explicitly requested UI language.
    pub(crate) const fn label(self, locale: DisplayLocale) -> &'static str {
        match self {
            #[cfg(any(test, target_os = "linux"))]
            Self::Charging => const_label!(locale.lang(), t!("Charging")),
            #[cfg(any(test, target_os = "linux"))]
            Self::Discharging => const_label!(locale.lang(), t!("Discharging|battery status")),
            #[cfg(any(test, target_os = "linux"))]
            Self::Full => const_label!(locale.lang(), t!("Full|battery status")),
            #[cfg(any(test, target_os = "linux"))]
            Self::NotCharging => const_label!(locale.lang(), t!("Not Charging")),
            Self::Unknown => const_label!(locale.lang(), t!("Unknown")),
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
    /// Same-sample (full, design) capacity in microamp-hours when both are reported.
    pub(crate) full_and_design_charge_uah: Option<(u64, u64)>,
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
    /// Battery health from a complete same-unit capacity pair, preferring energy.
    /// Rounded to the nearest integer and clamped to `0..=100`.
    pub(crate) fn health_percent(&self) -> Option<u8> {
        fn valid_pair((full, design): (u64, u64), max: u64) -> bool {
            (1..=max).contains(&full) && (1..=max).contains(&design)
        }

        let (full, design) = self
            .full_capacity_uwh
            .zip(self.design_capacity_uwh)
            .filter(|&pair| valid_pair(pair, MAX_PLAUSIBLE_ENERGY_UWH))
            .or_else(|| {
                self.full_and_design_charge_uah
                    .filter(|&pair| valid_pair(pair, MAX_PLAUSIBLE_CHARGE_UAH))
            })?;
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

    /// Format a single-line human-readable battery health summary in the requested UI language.
    pub(crate) fn format_summary(&self, locale: DisplayLocale) -> String {
        let mut parts: Vec<String> = vec![self.status.label(locale).to_owned()];

        if let Some(health) = self.health_percent() {
            parts.push(telemetry_text!(locale.lang(), t!("Health {health}%", health = health)));
        }
        if let Some(w) = self.watts() {
            parts.push(format!("{w:.1}\u{00a0}W"));
        }
        if let Some(cycles) = self.cycle_count {
            parts.push(telemetry_text!(locale.lang(), t!("{cycles} cycles", cycles = cycles)));
        }
        if let Some(temp) = self.temperature_celsius() {
            parts.push(format!("{temp:.1}\u{00a0}°C"));
        }

        parts.join(" · ")
    }
}

/// Safely parse a Linux `/sys/class/power_supply/*/uevent` file into [`BatteryHealthTelemetry`].
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn parse_power_supply_uevent(uevent: &str) -> BatteryHealthTelemetry {
    let mut telemetry = BatteryHealthTelemetry::default();

    let mut charge_full_design_uah: Option<u64> = None;
    let mut charge_full_uah: Option<u64> = None;
    let mut current_now_ua: Option<i64> = None;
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
            "POWER_SUPPLY_CURRENT_NOW" => {
                current_now_ua = val
                    .parse::<i64>()
                    .ok()
                    .filter(|ua| ua.unsigned_abs() <= MAX_PLAUSIBLE_CURRENT_UA);
            }
            "POWER_SUPPLY_VOLTAGE_NOW" => {
                voltage_now_uv = parse_plausible_voltage_uv(val);
            }
            _ => {}
        }
    }

    // Keep the charge pair in its original units. A one-sided reported energy
    // reading must not be paired with capacity inferred from a live voltage.
    telemetry.full_and_design_charge_uah = charge_full_uah.zip(charge_full_design_uah);

    // Fallback: derive uW only from two instantaneous samples. A battery's
    // design voltage is not a measurement of its voltage under load.
    if telemetry.power_now_uw.is_none() {
        let fallback_uw = current_now_ua
            .zip(voltage_now_uv)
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

#[cfg(any(test, target_os = "linux"))]
fn parse_plausible_energy_uwh(raw: &str) -> Option<u64> {
    raw.parse::<u64>()
        .ok()
        .filter(|&v| v > 0 && v <= MAX_PLAUSIBLE_ENERGY_UWH)
}

#[cfg(any(test, target_os = "linux"))]
fn parse_plausible_charge_uah(raw: &str) -> Option<u64> {
    raw.parse::<u64>()
        .ok()
        .filter(|&v| v > 0 && v <= MAX_PLAUSIBLE_CHARGE_UAH)
}

#[cfg(any(test, target_os = "linux"))]
fn parse_plausible_voltage_uv(raw: &str) -> Option<u64> {
    raw.parse::<u64>()
        .ok()
        .filter(|v| (MIN_PLAUSIBLE_VOLTAGE_UV..=MAX_PLAUSIBLE_VOLTAGE_UV).contains(v))
}

/// Safely parse a Linux sysfs thermal zone temperature in millidegrees Celsius
/// (e.g. `"45200"` -> `Some(45.2)`).
#[cfg(any(test, target_os = "linux"))]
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
    /// Catalog label for the explicitly requested UI language.
    pub(crate) const fn label(self, locale: DisplayLocale) -> &'static str {
        match self {
            Self::InternalStorage => const_label!(locale.lang(), t!("Internal Storage")),
            Self::MicroSd => const_label!(locale.lang(), t!("microSD Card")),
            Self::ExternalUsb => const_label!(locale.lang(), t!("External USB")),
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
    /// Catalog label for the explicitly requested UI language.
    pub(crate) const fn label(self, locale: DisplayLocale) -> &'static str {
        match self {
            Self::Healthy => const_label!(locale.lang(), t!("Healthy")),
            Self::HighUsage => const_label!(locale.lang(), t!("High Usage")),
            Self::LowSpace => const_label!(locale.lang(), t!("Low Space")),
            Self::Unavailable => const_label!(locale.lang(), t!("Unavailable")),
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
    #[allow(dead_code)] // Populated by settings.rs struct literal.
    pub label: String,
    #[allow(dead_code)] // Populated by settings.rs struct literal.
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
            return format!("{status} · {kind}");
        };
        let avail = format_bytes_human(self.available_bytes.min(self.total_bytes));
        let fs_part = if fs.is_empty() {
            String::new()
        } else {
            format!(" · {fs}")
        };
        let pct = format!("{pct:.0}");
        telemetry_text!(locale.lang(), t!("{status} · {kind}{fs_part} · {pct}% used ({avail} free)",
            status = status, kind = kind, fs_part = fs_part, pct = pct, avail = avail))
    }
}

/// Format a byte count into a human-readable SI size string (`MB`, `GB`, or `TB`).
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
    // Missing or unrecognized status is not an observation of an inactive unit.
    service_active: Option<bool>,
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
            service_active: None,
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
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn new(
        active: bool,
        preset_label: impl Into<String>,
        hmx_temp_c: Option<f32>,
        hvx_temp_c: Option<f32>,
        ddr_temp_c: Option<f32>,
    ) -> Self {
        Self {
            service_active: Some(active),
            preset_label: preset_label.into(),
            hmx_temp_c: sanitize_temp_c(hmx_temp_c),
            hvx_temp_c: sanitize_temp_c(hvx_temp_c),
            ddr_temp_c: sanitize_temp_c(ddr_temp_c),
            writable: false,
        }
    }

    /// Parse read-only telemetry strings without performing any writes.
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn parse_read_only(
        service_state: &str,
        preset_label: &str,
        hmx_millicelsius: Option<&str>,
        hvx_millicelsius: Option<&str>,
        ddr_millicelsius: Option<&str>,
    ) -> Self {
        let state = service_state.trim();
        if !state.eq_ignore_ascii_case("active") {
            // Runtime files can outlive the service or disappear independently.
            // Only publish their payload with an affirmative current state.
            return Self {
                service_active: state.eq_ignore_ascii_case("inactive").then_some(false),
                ..Self::default()
            };
        }
        Self::new(
            true,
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

    /// Format a read-only NPU status summary in the requested UI language.
    pub(crate) fn format_summary(&self, locale: DisplayLocale) -> String {
        let lang = locale.lang();
        let state = match self.service_active {
            Some(true) => label_for!(lang, t!("Active|NPU service state")),
            Some(false) => label_for!(lang, t!("Inactive|NPU service state")),
            None => label_for!(lang, t!("Unknown")),
        };
        let preset = if self.preset_label.trim().is_empty() {
            label_for!(lang, t!("Unknown"))
        } else {
            self.preset_label.trim()
        };

        let mut temps: Vec<String> = Vec::new();
        if let Some(t) = self.hmx_temp_c {
            temps.push(format!("HMX {t:.1}\u{00a0}°C"));
        }
        if let Some(t) = self.hvx_temp_c {
            temps.push(format!("HVX {t:.1}\u{00a0}°C"));
        }
        if let Some(t) = self.ddr_temp_c {
            temps.push(format!("DDR {t:.1}\u{00a0}°C"));
        }

        let temps_suffix = if temps.is_empty() {
            String::new()
        } else {
            format!(" · {}", temps.join(" / "))
        };

        telemetry_text!(lang, t!("Odin3 NPU Power ({state}, {preset}, Read-Only){temps_suffix}",
            state = state, preset = preset, temps_suffix = temps_suffix))
    }
}

#[cfg(any(test, target_os = "linux"))]
fn sanitize_temp_c(temp: Option<f32>) -> Option<f32> {
    temp.filter(|t| t.is_finite() && (0.0..=200.0).contains(t))
}

/// Last observed read-only system battery limit and tachometer samples. Unknown is
/// distinct from an explicitly disabled limit or a stationary fan.
#[cfg(target_os = "linux")]
#[derive(Clone, Default)]
pub(crate) struct PowerSensorReadback {
    pub charge_limit_pct: Option<u8>,
    pub fan_rpms: Vec<u32>,
}

#[cfg(any(test, target_os = "linux"))]
fn parse_fan_rpm(value: &str) -> Option<u32> {
    value.trim().parse::<u32>().ok().filter(|rpm| *rpm <= 100_000)
}

#[cfg(target_os = "linux")]
fn sensor_text(path: &std::path::Path) -> Option<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW).open(path).ok()?;
    if !file.metadata().ok()?.is_file() { return None; }
    let mut text = String::new();
    file.take(65).read_to_string(&mut text).ok()?;
    (text.len() <= 64).then_some(text)
}

// Bound both CPU identity and the number of reads. The supported handheld
// has eight cores; an unexpected larger topology is unknown, not truncated.
#[cfg(any(test, target_os = "linux"))]
const HUD_CPU_CLOCK_MAX_CPUS: u32 = 32;

#[cfg(any(test, target_os = "linux"))]
fn online_cpu_mask(raw: &str) -> Option<u32> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 64 { return None; }
    let index = |part: &str| -> Option<u32> {
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        part.parse::<u32>().ok().filter(|&cpu| cpu < HUD_CPU_CLOCK_MAX_CPUS)
    };
    let mut mask = 0u32;
    for part in raw.split(',') {
        let (first, last) = match part.split_once('-') {
            Some((first, last)) => (index(first)?, index(last)?),
            None => { let cpu = index(part)?; (cpu, cpu) }
        };
        if first > last { return None; }
        for cpu in first..=last {
            let bit = 1u32 << cpu;
            if mask & bit != 0 { return None; }
            mask |= bit;
        }
    }
    (mask != 0).then_some(mask)
}

#[cfg(any(test, target_os = "linux"))]
fn measured_cpu_khz(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 16 || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    // Kernel cpuinfo_cur_freq is kHz. Zero/offline and sentinel or clearly
    // wrong units are unknown, not a physically observed active CPU speed.
    raw.parse::<u64>().ok()
        .filter(|khz| (1_000..=10_000_000).contains(khz))
        .and_then(|khz| khz.checked_mul(1_000))
}

/// Range of actual instantaneous per-core observations in one bounded read
/// window, for the entire observed online set, not an average or policy OPP.
/// The caller may supply a synthetic reader; no other sysfs paths are read.
#[cfg(any(test, target_os = "linux"))]
fn cpu_clock_range_from(
    mut read: impl FnMut(&std::path::Path) -> Option<String>,
) -> Option<(u64, u64)> {
    let root = std::path::Path::new("/sys/devices/system/cpu");
    let online = root.join("online");
    let before = online_cpu_mask(&read(&online)?)?;
    let mut range: Option<(u64, u64)> = None;
    for cpu in 0..HUD_CPU_CLOCK_MAX_CPUS {
        if before & (1u32 << cpu) == 0 { continue; }
        let actual = root.join(format!("cpu{cpu}")).join("cpufreq").join("cpuinfo_cur_freq");
        // Do not substitute scaling_cur_freq (which can be a requested
        // policy value), scaling_{min,max}_freq, cpuinfo_max_freq or /proc.
        let hz = measured_cpu_khz(&read(&actual)?)?;
        range = Some(range.map_or((hz, hz), |(min, max)| (min.min(hz), max.max(hz))));
    }
    // A different hotplug set or an unreadable online bitmap must discard
    // the candidate. Never recycle the old cluster range into this sample.
    (online_cpu_mask(&read(&online)?)? == before).then_some(range).flatten()
}

/// Only the existing physical telemetry worker calls this fixed bounded
/// read-only collector. No UI IO, subprocess, policy query or hardware write.
#[cfg(target_os = "linux")]
pub(crate) fn measured_cpu_clock_hz() -> Option<(u64, u64)> {
    cpu_clock_range_from(sensor_text)
}

/// Called by a background settings worker. Fixed read-only sysfs attributes only;
/// never inspect PWM controls, invoke a subprocess or write to a fan/charger.
#[cfg(target_os = "linux")]
pub(crate) fn power_sensor_readback() -> PowerSensorReadback {
    let mut readback = PowerSensorReadback::default();
    let mut limits = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") {
        for entry in entries.flatten().take(64) {
            let dir = entry.path();
            if sensor_text(&dir.join("type")).as_deref().map(str::trim) != Some("Battery") { continue; }
            let scope = sensor_text(&dir.join("scope"));
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let system = match scope.as_deref().map(str::trim) {
                Some("System") => true,
                None | Some("Unknown") => name == "battery" || name == "bat0",
                _ => false,
            };
            if !system || sensor_text(&dir.join("present")).is_some_and(|s| s.trim() != "1") { continue; }
            if let Some(limit) = sensor_text(&dir.join("charge_control_end_threshold"))
                .and_then(|v| v.trim().parse::<u8>().ok()).filter(|v| *v <= 100) {
                limits.push(limit);
            }
        }
    }
    // An ambiguous two-pack readback is not evidence for a particular charger.
    if let [only] = limits.as_slice() { readback.charge_limit_pct = Some(*only); }
    readback.fan_rpms = fan_sensor_readback().rpms;
    readback
}

/// Power settings preserve the bounded list of readable tachometers. Scalar
/// consumers also need to distinguish a complete unique channel from the only
/// readable channel in a partial or ambiguous scan.
#[cfg(target_os = "linux")]
pub(crate) struct FanSensorReadback {
    pub(crate) rpms: Vec<u32>,
    pub(crate) candidates: usize,
    pub(crate) complete: bool,
}

/// Reuse the existing fixed read-only hwmon scope without reading charge state.
#[cfg(target_os = "linux")]
pub(crate) fn fan_sensor_readback() -> FanSensorReadback {
    let mut samples = Vec::new();
    let mut candidates = 0;
    let incomplete = std::cell::Cell::new(false);
    if let Ok(entries) = std::fs::read_dir("/sys/class/hwmon") {
        let entries = entries.filter_map(|entry| entry.map_err(|_| incomplete.set(true)).ok());
        for (entry_index, entry) in entries.take(64).enumerate() {
            // At the existing cap there is no proof the scan was exhaustive;
            // do not look beyond the cap to get that proof for a scalar.
            if entry_index == 63 { incomplete.set(true); }
            let name = entry.file_name();
            let Some(device) = name.to_str().and_then(|n| n.strip_prefix("hwmon")).and_then(|n| n.parse::<u16>().ok()) else { continue };
            let Ok(channels) = std::fs::read_dir(entry.path()) else {
                incomplete.set(true);
                continue;
            };
            let channels = channels.filter_map(|entry| entry.map_err(|_| incomplete.set(true)).ok());
            for (channel_index, channel) in channels.take(128).enumerate() {
                if channel_index == 127 { incomplete.set(true); }
                let name = channel.file_name();
                let Some(index) = name.to_str().and_then(|n| n.strip_prefix("fan"))
                    .and_then(|n| n.strip_suffix("_input")).and_then(|n| n.parse::<u16>().ok())
                    .filter(|n| *n > 0) else { continue };
                candidates += 1;
                if let Some(rpm) = sensor_text(&channel.path()).and_then(|s| parse_fan_rpm(&s)) {
                    samples.push((device, index, rpm));
                }
            }
        }
    } else {
        incomplete.set(true);
    }
    samples.sort_unstable();
    FanSensorReadback {
        rpms: samples.into_iter().take(8).map(|(_, _, rpm)| rpm).collect(),
        candidates,
        complete: !incomplete.get(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn npu_readback_retires_stale_files_until_current_active_state() {
        let old = ReadOnlyNpuSummary::parse_read_only(
            "active\n", "old-preset", Some("42000"), Some("41000"), Some("40000"),
        );
        let en = DisplayLocale::En;
        let old_text = old.format_summary(en);
        assert!(old_text.contains("Active, old-preset") && old_text.contains("HMX 42.0"));

        for raw in ["", "  ", "unknown", "failed", "activating", "deactivating"] {
            let fresh = ReadOnlyNpuSummary::parse_read_only(
                raw, "old-preset", Some("42000"), Some("41000"), Some("40000"),
            );
            assert!(!fresh.writable() && fresh.is_read_only());
            let text = fresh.format_summary(en);
            assert!(
                text.contains("(Unknown, Unknown, Read-Only)"),
                "{raw:?}: {text}"
            );
            assert!(!text.contains("old-preset") && !text.contains("HMX"), "{text}");
        }
        assert!(ReadOnlyNpuSummary::default().format_summary(en).contains("(Unknown,"));

        let idle = ReadOnlyNpuSummary::parse_read_only(
            " InAcTiVe\n", "old-preset", Some("42000"), Some("41000"), Some("40000"),
        );
        assert!(idle.format_summary(en).contains("(Inactive, Unknown, Read-Only)"));
        assert_eq!(idle.hmx_temp_c, None);

        let recovered = ReadOnlyNpuSummary::parse_read_only(
            " ACTIVE\n", "new-preset", Some("0"), Some(""), None,
        );
        assert_eq!(recovered.hmx_temp_c, Some(0.0));
        assert_eq!(recovered.hvx_temp_c, None);
        assert_eq!(recovered.ddr_temp_c, None);
        let text = recovered.format_summary(en);
        assert!(text.contains("(Active, new-preset, Read-Only)") && text.contains("HMX 0.0"));
        assert!(!text.contains("HVX") && !text.contains("DDR") && !text.contains("old-preset"));
    }

    #[test]
    fn tachometer_zeros_are_measurements_and_sentinels_are_unknown() {
        assert_eq!(parse_fan_rpm("0\n"), Some(0));
        assert_eq!(parse_fan_rpm("3200"), Some(3200));
        for bad in ["", "-1", "nan", "4294967295"] { assert_eq!(parse_fan_rpm(bad), None); }
    }

    #[test]
    fn w52_cpu_frequency_reads_actual_online_cores_only_and_rejects_policy_fallback() {
        let root = std::path::Path::new("/sys/devices/system/cpu");
        let mut visited = Vec::new();
        let measured = cpu_clock_range_from(|path| {
            visited.push(path.to_owned());
            if path == root.join("online") { return Some("0-1,6-7\n".to_owned()); }
            assert_eq!(path.file_name()?.to_str()?, "cpuinfo_cur_freq");
            let cpu = path.parent()?.parent()?.file_name()?.to_str()?;
            Some(match cpu {
                "cpu0" => "300000",
                "cpu1" => "408000",
                "cpu6" => "3456789",
                "cpu7" => "3300000",
                _ => panic!("offline or unbounded CPU read"),
            }.to_owned())
        });
        assert_eq!(measured, Some((300_000_000, 3_456_789_000)));
        assert_eq!(visited.len(), 6);
        assert_eq!(visited.first(), visited.last());
        let mut read_online = 0;
        assert_eq!(cpu_clock_range_from(|path| {
            if path == root.join("online") {
                read_online += 1;
                return Some(if read_online == 1 { "0-1" } else { "0" }.to_owned());
            }
            assert_eq!(path.file_name()?.to_str()?, "cpuinfo_cur_freq");
            Some("1200000".to_owned())
        }), None, "hotplug changed during the observation");
        assert_eq!(read_online, 2);
        let mut actual_reads = 0;
        assert_eq!(cpu_clock_range_from(|path| {
            if path == root.join("online") { return Some("0,7".to_owned()); }
            assert_eq!(path.file_name()?.to_str()?, "cpuinfo_cur_freq", "never fall back to a policy value");
            actual_reads += 1;
            (actual_reads == 1).then(|| "800000".to_owned())
        }), None, "one readable core is not the full online range");
        assert_eq!(actual_reads, 2);
        assert_eq!(cpu_clock_range_from(|path| {
            Some(if path == root.join("online") { "3" } else { "1200125" }.to_owned())
        }), Some((1_200_125_000, 1_200_125_000)));
    }

    #[test]
    fn w52_cpu_frequency_parsers_reject_malformed_topology_and_driver_sentinels() {
        assert_eq!(online_cpu_mask("0-3,7\n"), Some(0b1000_1111));
        for bad in ["", "32", "3-1", "0-7,7", "0,,1", "+1", "0-99", "0, 1", "0-1-2"] {
            assert_eq!(online_cpu_mask(bad), None, "{bad}");
        }
        assert_eq!(measured_cpu_khz("1234567\n"), Some(1_234_567_000));
        for bad in ["", "0", "-1", "999", "4294967295", "2400000000", "800 MHz", "123\n456"] {
            assert_eq!(measured_cpu_khz(bad), None, "{bad}");
        }
    }

    #[test]
    fn uevent_parses_energy_and_charge_batteries() {
        let sample = "\
POWER_SUPPLY_STATUS=Discharging
POWER_SUPPLY_ENERGY_FULL_DESIGN=50000000
POWER_SUPPLY_ENERGY_FULL=46000000
POWER_SUPPLY_CHARGE_FULL_DESIGN=5000000
POWER_SUPPLY_CHARGE_FULL=3900000
POWER_SUPPLY_POWER_NOW=12500000
POWER_SUPPLY_CYCLE_COUNT=42
POWER_SUPPLY_TEMP=345
";
        let tel = parse_power_supply_uevent(sample);
        assert_eq!(tel.status, BatteryStatus::Discharging);
        assert_eq!(tel.full_capacity_uwh, Some(46_000_000));
        assert_eq!(tel.design_capacity_uwh, Some(50_000_000));
        assert_eq!(tel.full_and_design_charge_uah, Some((3_900_000, 5_000_000)));
        assert_eq!(tel.health_percent(), Some(92));
        assert!((tel.watts().unwrap() - 12.5).abs() < 0.01);
        assert_eq!(tel.cycle_count, Some(42));
        assert!((tel.temperature_celsius().unwrap() - 34.5).abs() < 0.01);
        assert!(tel.format_summary(DisplayLocale::En).contains("Health 92%"));
        assert!(tel.format_summary(DisplayLocale::ZhCn).contains("健康度 92%"));
    }

    #[test]
    fn w52_battery_health_charge_pair_is_independent_of_voltage_and_partial_energy() {
        const CHARGE: &str =
            "POWER_SUPPLY_CHARGE_FULL=4600000\nPOWER_SUPPLY_CHARGE_FULL_DESIGN=5000000\n";
        for (energy, reported_full, reported_design) in [
            ("", None, None),
            ("POWER_SUPPLY_ENERGY_FULL=45000000\n", Some(45_000_000), None),
            ("POWER_SUPPLY_ENERGY_FULL_DESIGN=51000000\n", None, Some(51_000_000)),
        ] {
            for voltage in [
                "",
                "POWER_SUPPLY_VOLTAGE_NOW=0\n",
                "POWER_SUPPLY_VOLTAGE_NOW=4294967295\n",
                "POWER_SUPPLY_VOLTAGE_NOW=3700000\n",
                "POWER_SUPPLY_VOLTAGE_MIN_DESIGN=3500000\nPOWER_SUPPLY_VOLTAGE_NOW=4200000\n",
            ] {
                let tel = parse_power_supply_uevent(&format!("{CHARGE}{energy}{voltage}"));
                assert_eq!(tel.health_percent(), Some(92), "{energy}{voltage}");
                assert_eq!(tel.full_capacity_uwh, reported_full);
                assert_eq!(tel.design_capacity_uwh, reported_design);
                assert_eq!(tel.power_now_uw, None, "voltage alone is not power");
            }
        }
    }

    #[test]
    fn w52_battery_health_requires_a_complete_positive_pair() {
        for bad in ["0", "-1", "4294967295", "18446744073709551615", "invalid"] {
            let energy = format!(
                "POWER_SUPPLY_ENERGY_FULL_DESIGN=50000000\nPOWER_SUPPLY_ENERGY_FULL={bad}\n"
            );
            let charge = format!(
                "POWER_SUPPLY_CHARGE_FULL=4600000\nPOWER_SUPPLY_CHARGE_FULL_DESIGN={bad}\n"
            );
            let mixed = parse_power_supply_uevent(&format!(
                "{energy}{charge}POWER_SUPPLY_VOLTAGE_NOW=4000000\n"
            ));
            assert_eq!(mixed.health_percent(), None, "{bad}");
            assert_eq!(mixed.full_capacity_uwh, None);
            assert_eq!(mixed.design_capacity_uwh, Some(50_000_000));
            assert_eq!(mixed.full_and_design_charge_uah, None);

            let valid_charge = parse_power_supply_uevent(&format!(
                "{energy}POWER_SUPPLY_CHARGE_FULL=4600000\nPOWER_SUPPLY_CHARGE_FULL_DESIGN=5000000\n"
            ));
            assert_eq!(valid_charge.health_percent(), Some(92), "{bad}");
        }

        for partial in [
            "POWER_SUPPLY_ENERGY_FULL=46000000\nPOWER_SUPPLY_CHARGE_FULL_DESIGN=5000000\n",
            "POWER_SUPPLY_ENERGY_FULL_DESIGN=50000000\nPOWER_SUPPLY_CHARGE_FULL=4600000\n",
        ] {
            let tel = parse_power_supply_uevent(&format!(
                "{partial}POWER_SUPPLY_VOLTAGE_NOW=4000000\n"
            ));
            assert_eq!(tel.health_percent(), None, "{partial}");
        }
    }

    #[test]
    fn os_release_pretty_name_without_valid_name_is_a_complete_device_label() {
        let mut summary = OdinSystemSummary::default();
        summary.read_os_release_identity("NAME=\"\"\nPRETTY_NAME=\"Example OS 24.04 LTS\"\nVERSION_ID=\"24.04\"\n");
        assert!(summary.os_name_is_complete);
        assert_eq!(summary.os_identity_details(None), ("Example OS 24.04 LTS".into(), None));
        for booted in ["24.04", "26.04", "24.04 \u{00b7} image.1"] {
            assert_eq!(summary.os_identity_details(Some(booted)), ("Example OS 24.04 LTS".into(), Some(booted)));
        }

        summary.read_os_release_identity("NAME=\" \"\nPRETTY_NAME=\"\u{0007}\"\nVERSION_ID=\"\"\n");
        assert!(!summary.os_name_is_complete);
        assert_eq!(summary.os_identity_details(None), (String::new(), None));
        assert_eq!(summary.os_identity_details(Some(" 26.04 ")), ("26.04".into(), None));

        summary.read_os_release_identity("NAME=\"Example OS\"\nVERSION_ID=\"24.04\"\n");
        assert!(!summary.os_name_is_complete);
        assert_eq!(summary.os_identity_details(None), ("Example OS 24.04".into(), None));
        assert_eq!(
            summary.os_identity_details(Some("24.04 \u{00b7} image.1")),
            ("Example OS 24.04 \u{00b7} image.1".into(), None)
        );
        assert_eq!(
            summary.os_identity_details(Some("24.040 \u{00b7} unrelated")),
            ("Example OS 24.04".into(), Some("24.040 \u{00b7} unrelated"))
        );
        summary.read_os_release_identity("NAME=\"Example OS\"\n");
        assert_eq!(summary.os_identity_details(Some("26.04")), ("Example OS".into(), Some("26.04")));
    }

    #[test]
    fn instantaneous_battery_power_needs_measured_voltage_unless_reported() {
        const DESIGN_ONLY: &str = concat!(
            "POWER_SUPPLY_STATUS=Discharging\n",
            "POWER_SUPPLY_CURRENT_NOW=-1500000\n",
            "POWER_SUPPLY_VOLTAGE_MIN_DESIGN=3500000\n",
        );
        assert_eq!(parse_power_supply_uevent(DESIGN_ONLY).watts(), None);
        let unloaded = format!("{DESIGN_ONLY}POWER_SUPPLY_VOLTAGE_NOW=0\n");
        assert_eq!(parse_power_supply_uevent(&unloaded).watts(), None);
        let measured = format!("{DESIGN_ONLY}POWER_SUPPLY_VOLTAGE_NOW=4000000\n");
        let reported_zero = format!("{measured}POWER_SUPPLY_POWER_NOW=0\n");
        let telemetry = parse_power_supply_uevent(&measured);
        assert_eq!(telemetry.power_now_uw, Some(-6_000_000));
        assert_eq!(telemetry.watts(), Some(6.0));
        assert_eq!(telemetry.health_percent(), None);
        assert_eq!(telemetry.full_capacity_uwh, None);
        assert_eq!(telemetry.design_capacity_uwh, None);
        let zero = parse_power_supply_uevent(&reported_zero);
        assert_eq!(zero.power_now_uw, Some(0));
        assert_eq!(zero.watts(), Some(0.0));
    }

    #[test]
    fn os_release_storage_and_read_only_npu_summary() {
        let mut summary = OdinSystemSummary::default();
        summary.read_os_release_identity("NAME=\"Ubuntu\"\nVERSION_ID=\"24.04\"\n");
        assert_eq!(summary.os_name, "Ubuntu");
        assert_eq!(summary.os_version, "24.04");

        let mount = StorageMountSummary {
            label: "SD".into(),
            mount_point: "/run/media/mmcblk0p1".into(),
            kind: classify_storage_kind(std::path::Path::new("/run/media/mmcblk0p1")),
            total_bytes: 512_000_000_000,
            available_bytes: 256_000_000_000,
            filesystem: "btrfs".into(),
        };
        assert_eq!(mount.kind, StorageKind::MicroSd);
        assert_eq!(mount.health_level(), DriveHealthLevel::Healthy);
        assert!(mount.format_drive_health_badge(DisplayLocale::En).contains("Healthy"));

        let npu = ReadOnlyNpuSummary::parse_read_only(
            "active",
            "balanced",
            Some("42500"),
            Some("41000"),
            Some("39000"),
        );
        assert!(npu.is_read_only());
        assert!(!npu.writable());
        assert!(npu.format_summary(DisplayLocale::En).contains("Read-Only"));
        assert!(npu.format_summary(DisplayLocale::ZhCn).contains("只读"));
    }

    #[test]
    fn requested_locales_preserve_telemetry_and_raw_identifiers() {
        let mut system = OdinSystemSummary::default();
        let battery = BatteryHealthTelemetry {
            design_capacity_uwh: Some(100), full_capacity_uwh: Some(92),
            cycle_count: Some(37), status: BatteryStatus::Discharging, ..Default::default()
        };
        let charge_battery = parse_power_supply_uevent(concat!(
            "POWER_SUPPLY_CHARGE_FULL=4600000\n",
            "POWER_SUPPLY_CHARGE_FULL_DESIGN=5000000\n",
            "POWER_SUPPLY_CYCLE_COUNT=37\n",
            "POWER_SUPPLY_STATUS=Discharging\n",
        ));
        let mount = StorageMountSummary {
            kind: StorageKind::MicroSd, total_bytes: 2_000_000_000,
            available_bytes: 1_000_000_000, filesystem: "fs-{pct}".into(), ..Default::default()
        };
        let npu = ReadOnlyNpuSummary::new(true, "{state}/{temps_suffix}", Some(37.0), None, None);
        let cases = [
            (Lang::English, "OS Version", "Automatic", "Health 92%", "37 cycles", "microSD Card", "Read-Only"),
            (Lang::SimplifiedChinese, "系统版本", "自动", "健康度 92%", "37 次循环", "microSD 卡", "只读"),
            (Lang::Spanish, "Versión del sistema", "Automática", "Salud: 92%", "Ciclos: 37", "Tarjeta microSD", "solo lectura"),
            (Lang::French, "Version du système", "Automatique", "État de santé : 92 %", "Cycles : 37", "Carte microSD", "lecture seule"),
            (Lang::Russian, "Версия системы", "Автоматически", "Состояние: 92%", "Циклов: 37", "Карта microSD", "только чтение"),
        ];
        for (lang, os, automatic, health, cycles, sd, read_only) in cases {
            let locale = DisplayLocale::from_lang(lang);
            assert_eq!(locale.lang(), lang);
            system.proton_default.clear();
            let rows = system.format_rows(locale);
            assert_eq!(rows.len(), 8);
            assert_eq!(rows[0].0, os);
            assert_eq!(rows[5].1, automatic);
            system.proton_default = "GE-Proton-{name}".into();
            assert_eq!(system.format_rows(locale)[5].1, "GE-Proton-{name}");

            for sample in [battery, charge_battery] {
                let line = sample.format_summary(locale);
                assert!(line.contains(health) && line.contains(cycles), "{lang:?}: {line}");
            }
            let badge = mount.format_drive_health_badge(locale);
            for part in [sd, "50", "1.0 GB", "fs-{pct}"] {
                assert!(badge.contains(part), "{lang:?}: {badge}");
            }
            let summary = npu.format_summary(locale);
            for part in [read_only, "{state}/{temps_suffix}", "HMX 37.0\u{00a0}°C"] {
                assert!(summary.contains(part), "{lang:?}: {summary}");
            }
            assert!(!summary.contains("HVX") && !summary.contains("DDR"));
            assert!(npu.is_read_only() && !npu.writable());
        }
    }

    #[test]
    fn m49c_os_identity_displays_escaped_names_without_corrupting_boot_readback() {
        let mut system = OdinSystemSummary::default();
        system.read_os_release_identity(concat!(
            "NAME=\"Aurora \\\"Lab\\\" \\\\ Edition\"\n",
            "VERSION_ID=\"52.7\"\n",
        ));
        assert_eq!(system.os_identity_details(Some("52.7 · image.2")),
            ("Aurora \"Lab\" \\ Edition 52.7 · image.2".into(), None));
        assert_eq!(system.os_identity_details(Some("52.70 · image.3")),
            ("Aurora \"Lab\" \\ Edition 52.7".into(), Some("52.70 · image.3")));
        for locale in [DisplayLocale::En, DisplayLocale::ZhCn, DisplayLocale::Fr] {
            assert_eq!(system.format_rows(locale)[0].1, "Aurora \"Lab\" \\ Edition 52.7");
        }

        system.read_os_release_identity(concat!(
            "NAME=\"broken\n",
            "PRETTY_NAME='Aurora 52 LTS'\n",
            "VERSION_ID=52\n",
            "VERSION_ID=\"unfinished\\\"\n",
        ));
        assert_eq!(system.os_version, "52");
        assert_eq!(system.os_identity_details(Some("52 · image.1")),
            ("Aurora 52 LTS".into(), Some("52 · image.1")));
        system.read_os_release_identity(concat!(
            "NAME=\"\u{0007}\"\n",
            "PRETTY_NAME='broken\"\n",
            "VERSION_ID=\"\"\n",
        ));
        assert_eq!(system.os_identity_details(None), (String::new(), None));
        for locale in [DisplayLocale::En, DisplayLocale::ZhCn, DisplayLocale::Fr] {
            assert_eq!(system.format_rows(locale)[0].1, label_for!(locale.lang(), t!("Unknown")));
        }
    }

}
