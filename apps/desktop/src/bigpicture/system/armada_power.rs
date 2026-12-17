#![allow(dead_code)]
//! Stage 2 real-hardware power bridge for Odin 3 Armada (`org.armada.Power`),
//! SteamOS Manager (`com.steampowered.SteamOSManager1`), and `/run/vpower/*`.
//!
//! This module is intentionally pure and portable across Linux ARM64 and Windows:
//! - Validated, zero-shell-interpolation [`ArgvCommand`] builders for `busctl --system`.
//! - Pure parsers for `busctl get-property` replies and `/run/vpower/*` files.
//! - Compile-time and runtime safety guards forbidding any write to
//!   [`FORBIDDEN_NPU_PREFIX`] (`/run/vela-npu/power`).

use std::fmt;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

/// Executable used for validated system D-Bus property/method calls.
pub const BUSCTL_PROGRAM: &str = "busctl";

/// Armada power D-Bus service name (accessible to group `wheel` on Odin 3).
pub const ARMADA_SERVICE: &str = "org.armada.Power";
/// Armada power D-Bus object path.
pub const ARMADA_OBJECT_PATH: &str = "/org/armada/Power";
/// Armada power D-Bus interface name.
pub const ARMADA_INTERFACE: &str = "org.armada.Power1";

/// SteamOS Manager D-Bus service name.
pub const STEAMOS_MANAGER_SERVICE: &str = "com.steampowered.SteamOSManager1";
/// SteamOS Manager D-Bus object path.
pub const STEAMOS_MANAGER_OBJECT_PATH: &str = "/com/steampowered/SteamOSManager1";
/// SteamOS Manager D-Bus interface name.
pub const STEAMOS_MANAGER_INTERFACE: &str = "com.steampowered.SteamOSManager1";

/// Live UPower bridge directory exposed on Odin 3.
pub const VPOWER_DIR: &str = "/run/vpower";

/// Hard read-only NPU power directory prefix. Writing anywhere under this
/// prefix is strictly forbidden (keep `Odin3 NPU Power 0.1.1` read-only).
pub const FORBIDDEN_NPU_PREFIX: &str = "/run/vela-npu/power";

/// Minimum supported manual GPU clock frequency on Odin 3 (MHz).
pub const GPU_CLOCK_MIN_MHZ: u32 = 160;
/// Maximum supported manual GPU clock frequency on Odin 3 (MHz).
pub const GPU_CLOCK_MAX_MHZ: u32 = 1100;

/// Minimum active battery charge-limit percentage for `SetMaxChargeLevel`.
pub const CHARGE_LIMIT_MIN_PERCENT: i32 = 50;
/// Maximum battery charge-limit percentage (100% / effectively unlimited).
pub const CHARGE_LIMIT_MAX_PERCENT: i32 = 100;
/// Sentinel value disabling battery charge limiting in `SetMaxChargeLevel`.
pub const CHARGE_LIMIT_DISABLED: i32 = 0;

/// Linux sysfs root directory for read-only battery charge-control probing.
pub const SYSFS_POWER_SUPPLY_DIR: &str = "/sys/class/power_supply";
/// Standard Linux kernel battery charge-limit threshold attribute (read-only probe).
pub const CHARGE_CONTROL_END_THRESHOLD_ATTR: &str = "charge_control_end_threshold";
/// Handheld UI minimum hardware battery charge limit percentage (`60%`).
pub const HARDWARE_CHARGE_LIMIT_MIN_PCT: u8 = 60;
/// Handheld UI maximum hardware battery charge limit percentage (`100%`).
pub const HARDWARE_CHARGE_LIMIT_MAX_PCT: u8 = 100;
/// Handheld UI default hardware battery charge limit percentage (`80%`).
pub const HARDWARE_CHARGE_LIMIT_DEFAULT_PCT: u8 = 80;

/// Cap for reading small `/run/vpower/*` text files.
const MAX_VPOWER_FILE_BYTES: usize = 256;

const fn bytes_start_with(haystack: &[u8], prefix: &[u8]) -> bool {
    if haystack.len() < prefix.len() {
        return false;
    }
    let mut i = 0;
    while i < prefix.len() {
        if haystack[i] != prefix[i] {
            return false;
        }
        i += 1;
    }
    true
}

// Compile-time invariants ensuring our constants never point at the forbidden NPU prefix.
const _: () = {
    assert!(!FORBIDDEN_NPU_PREFIX.is_empty());
    assert!(bytes_start_with(
        FORBIDDEN_NPU_PREFIX.as_bytes(),
        b"/run/vela-npu/power"
    ));
    assert!(!bytes_start_with(
        VPOWER_DIR.as_bytes(),
        FORBIDDEN_NPU_PREFIX.as_bytes()
    ));
    assert!(!bytes_start_with(
        ARMADA_OBJECT_PATH.as_bytes(),
        FORBIDDEN_NPU_PREFIX.as_bytes()
    ));
    assert!(!bytes_start_with(
        STEAMOS_MANAGER_OBJECT_PATH.as_bytes(),
        FORBIDDEN_NPU_PREFIX.as_bytes()
    ));
    assert!(!bytes_start_with(
        SYSFS_POWER_SUPPLY_DIR.as_bytes(),
        FORBIDDEN_NPU_PREFIX.as_bytes()
    ));
    assert!(GPU_CLOCK_MIN_MHZ < GPU_CLOCK_MAX_MHZ);
    assert!(CHARGE_LIMIT_MIN_PERCENT < CHARGE_LIMIT_MAX_PERCENT);
    assert!(HARDWARE_CHARGE_LIMIT_MIN_PCT < HARDWARE_CHARGE_LIMIT_MAX_PCT);
};

/// Errors produced by Armada power command validation, parsing, or safety guards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArmadaPowerError {
    /// Attempted to write to or target a path under [`FORBIDDEN_NPU_PREFIX`].
    ForbiddenNpuWrite { path: String },
    /// Invalid or unsafe argv command (empty program, shell binary, or control chars).
    InvalidCommand { reason: String },
    /// Malformed `busctl get-property` output.
    BusctlParse { expected: &'static str, raw: String },
    /// Unknown D-Bus enum token.
    UnknownEnumValue { kind: &'static str, value: String },
}

impl fmt::Display for ArmadaPowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ForbiddenNpuWrite { path } => {
                write!(
                    f,
                    "write forbidden under read-only NPU power prefix ({FORBIDDEN_NPU_PREFIX}): {path}"
                )
            }
            Self::InvalidCommand { reason } => write!(f, "invalid argv command: {reason}"),
            Self::BusctlParse { expected, raw } => {
                write!(f, "failed to parse busctl {expected} from {raw:?}")
            }
            Self::UnknownEnumValue { kind, value } => {
                write!(f, "unknown {kind} value: {value:?}")
            }
        }
    }
}

impl std::error::Error for ArmadaPowerError {}

/// Lexically normalize a path string into `/` separated POSIX-like form so
/// traversal tricks (e.g. `/run/vela-npu/foo/../power/limit` or backslashes)
/// cannot evade the [`FORBIDDEN_NPU_PREFIX`] guard.
fn normalize_posix_lexical(raw: &str) -> String {
    let slash_norm = raw.replace('\\', "/");
    let absolute = slash_norm.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();

    for segment in slash_norm.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }

    if absolute {
        format!("/{}", parts.join("/"))
    } else {
        parts.join("/")
    }
}

/// Returns `true` if `path` refers to [`FORBIDDEN_NPU_PREFIX`] or any entry inside it.
pub fn is_forbidden_npu_path(path: &Path) -> bool {
    let mut reconstructed = String::new();
    let mut has_root = false;
    for comp in path.components() {
        match comp {
            Component::RootDir => {
                has_root = true;
                reconstructed.push('/');
            }
            Component::Prefix(p) => {
                reconstructed.push_str(&p.as_os_str().to_string_lossy());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if !reconstructed.ends_with('/') && !reconstructed.is_empty() {
                    reconstructed.push('/');
                }
                reconstructed.push_str("..");
            }
            Component::Normal(s) => {
                if !reconstructed.ends_with('/') && !reconstructed.is_empty() {
                    reconstructed.push('/');
                }
                reconstructed.push_str(&s.to_string_lossy());
            }
        }
    }
    let raw = if has_root || !reconstructed.is_empty() {
        reconstructed
    } else {
        path.to_string_lossy().into_owned()
    };
    is_forbidden_npu_str(&raw)
}

/// Returns `true` if a raw path/argument string targets [`FORBIDDEN_NPU_PREFIX`].
pub fn is_forbidden_npu_str(raw: &str) -> bool {
    let norm = normalize_posix_lexical(raw.trim()).to_ascii_lowercase();
    let prefix = FORBIDDEN_NPU_PREFIX
        .trim_end_matches('/')
        .to_ascii_lowercase();
    if norm == prefix {
        return true;
    }
    if let Some(rest) = norm.strip_prefix(prefix.as_str()) {
        if is_npu_path_boundary(rest) {
            return true;
        }
    }
    // Also catch embedded references such as `--path=/run/vela-npu/power/foo`
    // or quoted `"/run/vela-npu/power"` while avoiding false positives on
    // sibling names like `power_status`.
    let mut search = norm.as_str();
    while let Some(idx) = search.find(prefix.as_str()) {
        let after = &search[idx + prefix.len()..];
        if is_npu_path_boundary(after) {
            return true;
        }
        search = after;
    }
    false
}

fn is_npu_path_boundary(after: &str) -> bool {
    match after.chars().next() {
        None => true,
        Some(c) => {
            c == '/'
                || c.is_ascii_whitespace()
                || matches!(c, '"' | '\'' | ':' | '=' | ';' | ',' | ')' | ']')
        }
    }
}

/// Runtime safety guard that MUST be checked before any filesystem write
/// related to Odin 3 power management.
pub fn assert_path_writable_not_npu(path: &Path) -> Result<(), ArmadaPowerError> {
    if is_forbidden_npu_path(path) {
        return Err(ArmadaPowerError::ForbiddenNpuWrite {
            path: path.to_string_lossy().into_owned(),
        });
    }
    Ok(())
}

/// Armada `org.armada.Power1.Profile` power profile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ArmadaPowerProfile {
    Eco,
    #[default]
    Balanced,
    Performance,
}

impl ArmadaPowerProfile {
    pub const ALL: [Self; 3] = [Self::Eco, Self::Balanced, Self::Performance];

    pub const fn as_dbus_str(self) -> &'static str {
        match self {
            Self::Eco => "Eco",
            Self::Balanced => "Balanced",
            Self::Performance => "Performance",
        }
    }

    pub fn parse_dbus(value: &str) -> Result<Self, ArmadaPowerError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "eco" => Ok(Self::Eco),
            "balanced" => Ok(Self::Balanced),
            "performance" => Ok(Self::Performance),
            other => Err(ArmadaPowerError::UnknownEnumValue {
                kind: "ArmadaPowerProfile",
                value: other.to_string(),
            }),
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Eco => "Eco",
            Self::Balanced => "Balanced",
            Self::Performance => "Performance",
        }
    }

    pub const fn label_zh_cn(self) -> &'static str {
        match self {
            Self::Eco => "节能",
            Self::Balanced => "平衡",
            Self::Performance => "性能",
        }
    }

    pub const fn label(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.label_zh_cn(),
            _ => self.label_en(),
        }
    }
}

/// Armada `org.armada.Power1.CpuScalingGovernor` value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CpuGovernor {
    Conservative,
    Ondemand,
    Userspace,
    Performance,
    #[default]
    Schedutil,
}

impl CpuGovernor {
    pub const ALL: [Self; 5] = [
        Self::Conservative,
        Self::Ondemand,
        Self::Userspace,
        Self::Performance,
        Self::Schedutil,
    ];

    pub const fn as_dbus_str(self) -> &'static str {
        match self {
            Self::Conservative => "conservative",
            Self::Ondemand => "ondemand",
            Self::Userspace => "userspace",
            Self::Performance => "performance",
            Self::Schedutil => "schedutil",
        }
    }

    pub fn parse_dbus(value: &str) -> Result<Self, ArmadaPowerError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "conservative" => Ok(Self::Conservative),
            "ondemand" => Ok(Self::Ondemand),
            "userspace" => Ok(Self::Userspace),
            "performance" => Ok(Self::Performance),
            "schedutil" => Ok(Self::Schedutil),
            other => Err(ArmadaPowerError::UnknownEnumValue {
                kind: "CpuGovernor",
                value: other.to_string(),
            }),
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Conservative => "Conservative",
            Self::Ondemand => "On-Demand",
            Self::Userspace => "Userspace",
            Self::Performance => "Performance",
            Self::Schedutil => "Schedutil",
        }
    }

    pub const fn label_zh_cn(self) -> &'static str {
        match self {
            Self::Conservative => "保守",
            Self::Ondemand => "按需",
            Self::Userspace => "用户态",
            Self::Performance => "高性能",
            Self::Schedutil => "调度动态",
        }
    }

    pub const fn label(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.label_zh_cn(),
            _ => self.label_en(),
        }
    }
}

/// Clamp a manual GPU clock frequency to the verified Odin 3 range (`160..=1100` MHz).
pub const fn clamp_gpu_clock_mhz(mhz: u32) -> u32 {
    if mhz < GPU_CLOCK_MIN_MHZ {
        GPU_CLOCK_MIN_MHZ
    } else if mhz > GPU_CLOCK_MAX_MHZ {
        GPU_CLOCK_MAX_MHZ
    } else {
        mhz
    }
}

/// Armada `org.armada.Power1.GpuPerformanceLevel` + `ManualGpuClock`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum GpuPerfLevel {
    #[default]
    Auto,
    Manual { mhz: u32 },
}

impl GpuPerfLevel {
    /// Construct a manual GPU clock level clamped to `160..=1100` MHz.
    pub const fn manual(mhz: u32) -> Self {
        Self::Manual {
            mhz: clamp_gpu_clock_mhz(mhz),
        }
    }

    /// Return a normalized copy with manual MHz clamped to `160..=1100`.
    pub const fn clamped(self) -> Self {
        match self {
            Self::Auto => Self::Auto,
            Self::Manual { mhz } => Self::Manual {
                mhz: clamp_gpu_clock_mhz(mhz),
            },
        }
    }

    pub const fn as_dbus_level_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Manual { .. } => "manual",
        }
    }

    pub const fn manual_mhz(self) -> Option<u32> {
        match self {
            Self::Auto => None,
            Self::Manual { mhz } => Some(clamp_gpu_clock_mhz(mhz)),
        }
    }

    pub fn label_en(self) -> String {
        match self {
            Self::Auto => "Auto".to_string(),
            Self::Manual { mhz } => format!("Manual ({} MHz)", clamp_gpu_clock_mhz(mhz)),
        }
    }

    pub fn label_zh_cn(self) -> String {
        match self {
            Self::Auto => "自动".to_string(),
            Self::Manual { mhz } => format!("手动 ({} MHz)", clamp_gpu_clock_mhz(mhz)),
        }
    }

    pub fn label(self, lang: i18n::Lang) -> String {
        match lang {
            i18n::Lang::SimplifiedChinese => self.label_zh_cn(),
            _ => self.label_en(),
        }
    }
}

/// SteamOS Manager `com.steampowered.SteamOSManager1.CpuScheduler` mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CpuSchedulerMode {
    #[default]
    None,
    Lavd,
}

impl CpuSchedulerMode {
    pub const ALL: [Self; 2] = [Self::None, Self::Lavd];

    pub const fn as_dbus_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Lavd => "lavd",
        }
    }

    pub fn parse_dbus(value: &str) -> Result<Self, ArmadaPowerError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "none" => Ok(Self::None),
            "lavd" => Ok(Self::Lavd),
            other => Err(ArmadaPowerError::UnknownEnumValue {
                kind: "CpuSchedulerMode",
                value: other.to_string(),
            }),
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::None => "Default (None)",
            Self::Lavd => "LAVD (scx_lavd)",
        }
    }

    pub const fn label_zh_cn(self) -> &'static str {
        match self {
            Self::None => "默认 (无)",
            Self::Lavd => "LAVD 调度器",
        }
    }

    pub const fn label(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.label_zh_cn(),
            _ => self.label_en(),
        }
    }
}

/// Clamp a `SetMaxChargeLevel(i32)` value:
/// - `<= 0` maps to `0` (charge limit disabled).
/// - Positive values clamp to `50..=100` (where `100` also represents full/unlimited).
pub const fn clamp_max_charge_level(level: i32) -> i32 {
    if level <= CHARGE_LIMIT_DISABLED {
        CHARGE_LIMIT_DISABLED
    } else if level < CHARGE_LIMIT_MIN_PERCENT {
        CHARGE_LIMIT_MIN_PERCENT
    } else if level > CHARGE_LIMIT_MAX_PERCENT {
        CHARGE_LIMIT_MAX_PERCENT
    } else {
        level
    }
}

/// Typed representation of `com.steampowered.SteamOSManager1.SetMaxChargeLevel`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum ChargeLimit {
    #[default]
    Disabled,
    Limited { percent: u8 },
}

impl ChargeLimit {
    pub const fn from_i32(raw: i32) -> Self {
        let clamped = clamp_max_charge_level(raw);
        if clamped == CHARGE_LIMIT_DISABLED || clamped == CHARGE_LIMIT_MAX_PERCENT {
            Self::Disabled
        } else {
            Self::Limited {
                percent: clamped as u8,
            }
        }
    }

    pub const fn limited(percent: u8) -> Self {
        Self::from_i32(percent as i32)
    }

    pub const fn as_dbus_i32(self) -> i32 {
        match self {
            Self::Disabled => CHARGE_LIMIT_DISABLED,
            Self::Limited { percent } => clamp_max_charge_level(percent as i32),
        }
    }

    pub fn label_en(self) -> String {
        match self {
            Self::Disabled => "Disabled (100%)".to_string(),
            Self::Limited { percent } => format!("{}%", clamp_max_charge_level(percent as i32)),
        }
    }

    pub fn label_zh_cn(self) -> String {
        match self {
            Self::Disabled => "关闭 (100%)".to_string(),
            Self::Limited { percent } => format!("{}%", clamp_max_charge_level(percent as i32)),
        }
    }

    pub fn label(self, lang: i18n::Lang) -> String {
        match lang {
            i18n::Lang::SimplifiedChinese => self.label_zh_cn(),
            _ => self.label_en(),
        }
    }
}

/// Typed representation of `com.steampowered.SteamOSManager1.SetWifiPowerManagementState(u32)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WifiPowerManagementState {
    #[default]
    Disabled,
    Enabled,
}

impl WifiPowerManagementState {
    pub const fn as_dbus_u32(self) -> u32 {
        match self {
            Self::Disabled => 0,
            Self::Enabled => 1,
        }
    }

    pub const fn from_dbus_u32(value: u32) -> Self {
        if value == 0 {
            Self::Disabled
        } else {
            Self::Enabled
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Disabled => "Disabled",
            Self::Enabled => "Enabled",
        }
    }

    pub const fn label_zh_cn(self) -> &'static str {
        match self {
            Self::Disabled => "关闭",
            Self::Enabled => "开启",
        }
    }

    pub const fn label(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.label_zh_cn(),
            _ => self.label_en(),
        }
    }
}

/// Read-only & active configuration telemetry snapshot from `org.armada.Power1`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ArmadaPowerTelemetry {
    pub fan_mode: Option<String>,
    pub fan_pwm: Option<u32>,
    pub fan_rpm: Option<u32>,
    pub temperature_c: Option<f32>,
    pub profile: Option<ArmadaPowerProfile>,
    pub governor: Option<CpuGovernor>,
    pub gpu_level: Option<GpuPerfLevel>,
    pub available_profiles: Vec<ArmadaPowerProfile>,
    pub suggested_default_profile: Option<ArmadaPowerProfile>,
}

/// Raw `busctl get-property` outputs for assembling [`ArmadaPowerTelemetry`].
#[derive(Clone, Debug, Default)]
pub struct ArmadaBusctlRawOutputs<'a> {
    pub fan_mode: Option<&'a str>,
    pub fan_pwm: Option<&'a str>,
    pub fan_rpm: Option<&'a str>,
    pub temperature: Option<&'a str>,
    pub profile: Option<&'a str>,
    pub governor: Option<&'a str>,
    pub gpu_performance_level: Option<&'a str>,
    pub manual_gpu_clock: Option<&'a str>,
    pub available_profiles: Option<&'a str>,
    pub suggested_default_profile: Option<&'a str>,
}

impl ArmadaPowerTelemetry {
    /// Parse a full telemetry snapshot from raw `busctl get-property` outputs.
    pub fn from_busctl_outputs(raw: &ArmadaBusctlRawOutputs<'_>) -> Result<Self, ArmadaPowerError> {
        let fan_mode = match raw.fan_mode {
            Some(s) => Some(parse_busctl_string(s)?),
            None => None,
        };
        let fan_pwm = match raw.fan_pwm {
            Some(s) => Some(parse_busctl_u32(s)?),
            None => None,
        };
        let fan_rpm = match raw.fan_rpm {
            Some(s) => Some(parse_busctl_u32(s)?),
            None => None,
        };
        let temperature_c = match raw.temperature {
            Some(s) => Some(parse_busctl_f32(s)?),
            None => None,
        };
        let profile = match raw.profile {
            Some(s) => Some(ArmadaPowerProfile::parse_dbus(&parse_busctl_string(s)?)?),
            None => None,
        };
        let governor = match raw.governor {
            Some(s) => Some(CpuGovernor::parse_dbus(&parse_busctl_string(s)?)?),
            None => None,
        };

        let manual_clock = match raw.manual_gpu_clock {
            Some(s) => Some(clamp_gpu_clock_mhz(parse_busctl_u32(s)?)),
            None => None,
        };
        let gpu_level = match raw.gpu_performance_level {
            Some(s) => {
                let mode = parse_busctl_string(s)?;
                match mode.trim().to_ascii_lowercase().as_str() {
                    "auto" => Some(GpuPerfLevel::Auto),
                    "manual" => Some(GpuPerfLevel::manual(
                        manual_clock.unwrap_or(GPU_CLOCK_MIN_MHZ),
                    )),
                    other => {
                        return Err(ArmadaPowerError::UnknownEnumValue {
                            kind: "GpuPerformanceLevel",
                            value: other.to_string(),
                        });
                    }
                }
            }
            None => None,
        };

        let mut available_profiles = Vec::new();
        if let Some(s) = raw.available_profiles {
            for item in parse_busctl_string_array(s)? {
                if let Ok(p) = ArmadaPowerProfile::parse_dbus(&item)
                    && !available_profiles.contains(&p)
                {
                    available_profiles.push(p);
                }
            }
        }

        let suggested_default_profile = match raw.suggested_default_profile {
            Some(s) => Some(ArmadaPowerProfile::parse_dbus(&parse_busctl_string(s)?)?),
            None => None,
        };

        Ok(Self {
            fan_mode,
            fan_pwm,
            fan_rpm,
            temperature_c,
            profile,
            governor,
            gpu_level,
            available_profiles,
            suggested_default_profile,
        })
    }

    /// Returns `true` if `profile` is permitted by `available_profiles`
    /// (when `available_profiles` is empty, all standard profiles are considered available).
    pub fn is_profile_available(&self, profile: ArmadaPowerProfile) -> bool {
        self.available_profiles.is_empty() || self.available_profiles.contains(&profile)
    }

    /// Validate a requested profile against `available_profiles`, falling back to
    /// `suggested_default_profile`, then `Balanced`, then the first available profile.
    pub fn validated_profile(&self, requested: ArmadaPowerProfile) -> ArmadaPowerProfile {
        if self.is_profile_available(requested) {
            return requested;
        }
        if let Some(default_prof) = self.suggested_default_profile
            && self.is_profile_available(default_prof)
        {
            return default_prof;
        }
        if self.is_profile_available(ArmadaPowerProfile::Balanced) {
            return ArmadaPowerProfile::Balanced;
        }
        self.available_profiles
            .first()
            .copied()
            .unwrap_or(ArmadaPowerProfile::Balanced)
    }

    /// Return a sanitized SoC temperature in degrees Celsius.
    ///
    /// Normalizes millidegree values (`200.0 < t <= 150_000.0` -> `t / 1000.0`)
    /// and drops non-finite or implausible sensor readings outside `-40.0..=150.0` °C.
    pub fn sanitized_temperature_c(&self) -> Option<f32> {
        let raw = self.temperature_c?;
        if !raw.is_finite() {
            return None;
        }
        let celsius = if raw > 200.0 && raw <= 150_000.0 {
            raw / 1000.0
        } else {
            raw
        };
        if (-40.0..=150.0).contains(&celsius) {
            Some(celsius)
        } else {
            None
        }
    }

    /// Convert raw 8-bit `fan_pwm` (`0..=255`) into a clamped `0..=100` percentage.
    pub fn fan_pwm_percent(&self) -> Option<u8> {
        let pwm = self.fan_pwm?.min(255);
        Some(((pwm * 100 + 127) / 255) as u8)
    }
}

/// Battery status parsed from `/run/vpower/battery_status`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VPowerBatteryStatus {
    Charging,
    Discharging,
    Full,
    NotCharging,
    #[default]
    Unknown,
}

impl VPowerBatteryStatus {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "charging" => Self::Charging,
            "discharging" => Self::Discharging,
            "full" => Self::Full,
            "not charging" | "not_charging" | "not-charging" | "idle" => Self::NotCharging,
            _ => Self::Unknown,
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Charging => "Charging",
            Self::Discharging => "Discharging",
            Self::Full => "Full",
            Self::NotCharging => "Not Charging",
            Self::Unknown => "Unknown",
        }
    }

    pub const fn label_zh_cn(self) -> &'static str {
        match self {
            Self::Charging => "充电中",
            Self::Discharging => "放电中",
            Self::Full => "已充满",
            Self::NotCharging => "未充电",
            Self::Unknown => "未知",
        }
    }

    pub const fn label(self, lang: i18n::Lang) -> &'static str {
        match lang {
            i18n::Lang::SimplifiedChinese => self.label_zh_cn(),
            _ => self.label_en(),
        }
    }
}

/// Live UPower bridge snapshot parsed from `/run/vpower/*`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VPowerSnapshot {
    pub ac_online: Option<bool>,
    pub battery_percent: Option<u8>,
    pub battery_status: VPowerBatteryStatus,
    pub secs_until_battery_full: Option<u64>,
    pub secs_until_shutdown_request: Option<u64>,
}

impl VPowerSnapshot {
    /// Pure parser for the five `/run/vpower/*` string payloads.
    pub fn parse_fields(
        ac_status: Option<&str>,
        battery_percent: Option<&str>,
        battery_status: Option<&str>,
        secs_until_battery_full: Option<&str>,
        secs_until_shutdown_request: Option<&str>,
    ) -> Self {
        Self {
            ac_online: ac_status.and_then(parse_vpower_bool),
            battery_percent: battery_percent.and_then(parse_vpower_percent),
            battery_status: battery_status
                .map(VPowerBatteryStatus::parse)
                .unwrap_or(VPowerBatteryStatus::Unknown),
            secs_until_battery_full: secs_until_battery_full.and_then(parse_vpower_secs),
            secs_until_shutdown_request: secs_until_shutdown_request.and_then(parse_vpower_secs),
        }
    }

    /// Read and parse a [`VPowerSnapshot`] from a directory containing the
    /// `/run/vpower/*` files (read-only). Never touches [`FORBIDDEN_NPU_PREFIX`].
    pub fn read_from_dir(dir: &Path) -> Self {
        if is_forbidden_npu_path(dir) {
            return Self::default();
        }
        let ac_status = read_small_text(&dir.join("ac_status"), MAX_VPOWER_FILE_BYTES);
        let battery_percent = read_small_text(&dir.join("battery_percent"), MAX_VPOWER_FILE_BYTES);
        let battery_status = read_small_text(&dir.join("battery_status"), MAX_VPOWER_FILE_BYTES);
        let secs_full =
            read_small_text(&dir.join("secs_until_battery_full"), MAX_VPOWER_FILE_BYTES);
        let secs_shutdown = read_small_text(
            &dir.join("secs_until_shutdown_request"),
            MAX_VPOWER_FILE_BYTES,
        );

        Self::parse_fields(
            ac_status.as_deref(),
            battery_percent.as_deref(),
            battery_status.as_deref(),
            secs_full.as_deref(),
            secs_shutdown.as_deref(),
        )
    }

    /// Read and parse from the default live `/run/vpower` directory.
    pub fn read_live() -> Self {
        Self::read_from_dir(Path::new(VPOWER_DIR))
    }
}

fn read_small_text(path: &Path, max_bytes: usize) -> Option<String> {
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::with_capacity(max_bytes.min(128));
    f.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

fn parse_vpower_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "online" | "on" | "connected" => Some(true),
        "0" | "false" | "no" | "offline" | "off" | "disconnected" => Some(false),
        _ => None,
    }
}

fn parse_vpower_percent(raw: &str) -> Option<u8> {
    let trimmed = raw.trim().trim_end_matches('%').trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(n) = trimmed.parse::<i64>() {
        return Some(n.clamp(0, 100) as u8);
    }
    let f = trimmed.parse::<f64>().ok()?;
    if !f.is_finite() {
        return None;
    }
    Some(f.round().clamp(0.0, 100.0) as u8)
}

fn parse_vpower_secs(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let val = trimmed.parse::<i64>().ok()?;
    if val < 0 {
        return None;
    }
    Some(val as u64)
}

/// Validated, zero-shell-interpolation command descriptor (`argv` vector).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArgvCommand {
    pub program: String,
    pub args: Vec<String>,
}

impl ArgvCommand {
    pub fn new(program: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            program: program.into(),
            args,
        }
    }

    /// Validate that this command uses no shell wrapper, contains no NUL/newline
    /// control characters, and never targets [`FORBIDDEN_NPU_PREFIX`].
    pub fn validate(&self) -> Result<(), ArmadaPowerError> {
        let prog = self.program.trim();
        if prog.is_empty() {
            return Err(ArmadaPowerError::InvalidCommand {
                reason: "program must not be empty".to_string(),
            });
        }
        if prog.chars().any(char::is_control) {
            return Err(ArmadaPowerError::InvalidCommand {
                reason: "program contains forbidden control character".to_string(),
            });
        }
        let prog_basename = PathBuf::from(prog)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(prog)
            .to_ascii_lowercase();
        if matches!(
            prog_basename.as_str(),
            "sh" | "bash"
                | "zsh"
                | "dash"
                | "ash"
                | "ksh"
                | "csh"
                | "tcsh"
                | "fish"
                | "busybox"
                | "cmd"
                | "cmd.exe"
                | "powershell"
                | "pwsh"
        ) {
            return Err(ArmadaPowerError::InvalidCommand {
                reason: format!("shell invocation is forbidden: {prog_basename}"),
            });
        }
        if is_forbidden_npu_str(prog) {
            return Err(ArmadaPowerError::ForbiddenNpuWrite {
                path: prog.to_string(),
            });
        }
        for arg in &self.args {
            if arg.chars().any(char::is_control) {
                return Err(ArmadaPowerError::InvalidCommand {
                    reason: "argument contains forbidden control character".to_string(),
                });
            }
            if is_forbidden_npu_str(arg) {
                return Err(ArmadaPowerError::ForbiddenNpuWrite { path: arg.clone() });
            }
        }
        Ok(())
    }

    /// Materialize a validated [`std::process::Command`] without shell interpolation.
    pub fn to_std_command(&self) -> Result<Command, ArmadaPowerError> {
        self.validate()?;
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args);
        Ok(cmd)
    }
}

/// Read-only and writable property names on `org.armada.Power1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ArmadaProperty {
    Profile,
    CpuScalingGovernor,
    GpuPerformanceLevel,
    ManualGpuClock,
    FanMode,
    FanPwm,
    FanRpm,
    Temperature,
    AvailableProfiles,
    SuggestedDefaultProfile,
}

impl ArmadaProperty {
    pub const ALL_TELEMETRY: [Self; 10] = [
        Self::FanMode,
        Self::FanPwm,
        Self::FanRpm,
        Self::Temperature,
        Self::Profile,
        Self::CpuScalingGovernor,
        Self::GpuPerformanceLevel,
        Self::ManualGpuClock,
        Self::AvailableProfiles,
        Self::SuggestedDefaultProfile,
    ];

    pub const fn as_dbus_name(self) -> &'static str {
        match self {
            Self::Profile => "Profile",
            Self::CpuScalingGovernor => "CpuScalingGovernor",
            Self::GpuPerformanceLevel => "GpuPerformanceLevel",
            Self::ManualGpuClock => "ManualGpuClock",
            Self::FanMode => "FanMode",
            Self::FanPwm => "FanPwm",
            Self::FanRpm => "FanRpm",
            Self::Temperature => "Temperature",
            Self::AvailableProfiles => "AvailableProfiles",
            Self::SuggestedDefaultProfile => "SuggestedDefaultProfile",
        }
    }
}

/// Build `busctl --system get-property org.armada.Power /org/armada/Power org.armada.Power1 <prop>`.
pub fn cmd_get_armada_property(property: ArmadaProperty) -> ArgvCommand {
    ArgvCommand::new(
        BUSCTL_PROGRAM,
        vec![
            "--system".to_string(),
            "get-property".to_string(),
            ARMADA_SERVICE.to_string(),
            ARMADA_OBJECT_PATH.to_string(),
            ARMADA_INTERFACE.to_string(),
            property.as_dbus_name().to_string(),
        ],
    )
}

/// Build `busctl --system set-property` for `org.armada.Power1.Profile`.
pub fn cmd_set_profile(profile: ArmadaPowerProfile) -> ArgvCommand {
    ArgvCommand::new(
        BUSCTL_PROGRAM,
        vec![
            "--system".to_string(),
            "set-property".to_string(),
            ARMADA_SERVICE.to_string(),
            ARMADA_OBJECT_PATH.to_string(),
            ARMADA_INTERFACE.to_string(),
            "Profile".to_string(),
            "s".to_string(),
            profile.as_dbus_str().to_string(),
        ],
    )
}

/// Build `busctl --system set-property` for `org.armada.Power1.Profile`,
/// validating that `profile` is present in `available` when `available` is non-empty.
pub fn cmd_set_profile_validated(
    profile: ArmadaPowerProfile,
    available: &[ArmadaPowerProfile],
) -> Result<ArgvCommand, ArmadaPowerError> {
    if !available.is_empty() && !available.contains(&profile) {
        return Err(ArmadaPowerError::UnknownEnumValue {
            kind: "AvailableArmadaPowerProfile",
            value: profile.as_dbus_str().to_string(),
        });
    }
    let cmd = cmd_set_profile(profile);
    cmd.validate()?;
    Ok(cmd)
}

/// Build `busctl --system set-property` for `org.armada.Power1.CpuScalingGovernor`.
pub fn cmd_set_cpu_governor(governor: CpuGovernor) -> ArgvCommand {
    ArgvCommand::new(
        BUSCTL_PROGRAM,
        vec![
            "--system".to_string(),
            "set-property".to_string(),
            ARMADA_SERVICE.to_string(),
            ARMADA_OBJECT_PATH.to_string(),
            ARMADA_INTERFACE.to_string(),
            "CpuScalingGovernor".to_string(),
            "s".to_string(),
            governor.as_dbus_str().to_string(),
        ],
    )
}

/// Build `busctl --system set-property` for `org.armada.Power1.ManualGpuClock`
/// with MHz clamped to `160..=1100`.
pub fn cmd_set_manual_gpu_clock(mhz: u32) -> ArgvCommand {
    let clamped = clamp_gpu_clock_mhz(mhz);
    ArgvCommand::new(
        BUSCTL_PROGRAM,
        vec![
            "--system".to_string(),
            "set-property".to_string(),
            ARMADA_SERVICE.to_string(),
            ARMADA_OBJECT_PATH.to_string(),
            ARMADA_INTERFACE.to_string(),
            "ManualGpuClock".to_string(),
            "u".to_string(),
            clamped.to_string(),
        ],
    )
}

/// Build ordered `busctl --system set-property` commands for `GpuPerformanceLevel`
/// (and `ManualGpuClock` clamped `160..=1100` MHz when `Manual`).
pub fn cmd_set_gpu_performance_level(level: GpuPerfLevel) -> Vec<ArgvCommand> {
    let level_cmd = ArgvCommand::new(
        BUSCTL_PROGRAM,
        vec![
            "--system".to_string(),
            "set-property".to_string(),
            ARMADA_SERVICE.to_string(),
            ARMADA_OBJECT_PATH.to_string(),
            ARMADA_INTERFACE.to_string(),
            "GpuPerformanceLevel".to_string(),
            "s".to_string(),
            level.as_dbus_level_str().to_string(),
        ],
    );
    match level {
        GpuPerfLevel::Auto => vec![level_cmd],
        GpuPerfLevel::Manual { mhz } => vec![level_cmd, cmd_set_manual_gpu_clock(mhz)],
    }
}

/// Build `busctl --system set-property` for `com.steampowered.SteamOSManager1.CpuScheduler`.
pub fn cmd_set_cpu_scheduler(mode: CpuSchedulerMode) -> ArgvCommand {
    ArgvCommand::new(
        BUSCTL_PROGRAM,
        vec![
            "--system".to_string(),
            "set-property".to_string(),
            STEAMOS_MANAGER_SERVICE.to_string(),
            STEAMOS_MANAGER_OBJECT_PATH.to_string(),
            STEAMOS_MANAGER_INTERFACE.to_string(),
            "CpuScheduler".to_string(),
            "s".to_string(),
            mode.as_dbus_str().to_string(),
        ],
    )
}

/// Build `busctl --system call` for `com.steampowered.SteamOSManager1.SetMaxChargeLevel(i32)`,
/// clamping positive values to `50..=100` and non-positive values to `0` (disabled).
pub fn cmd_set_max_charge_level(level: i32) -> ArgvCommand {
    let clamped = clamp_max_charge_level(level);
    ArgvCommand::new(
        BUSCTL_PROGRAM,
        vec![
            "--system".to_string(),
            "call".to_string(),
            STEAMOS_MANAGER_SERVICE.to_string(),
            STEAMOS_MANAGER_OBJECT_PATH.to_string(),
            STEAMOS_MANAGER_INTERFACE.to_string(),
            "SetMaxChargeLevel".to_string(),
            "i".to_string(),
            clamped.to_string(),
        ],
    )
}

/// Clamp a handheld hardware charge limit threshold to `60..=100%`.
pub const fn clamp_hardware_charge_limit_pct(pct: u8) -> u8 {
    if pct < HARDWARE_CHARGE_LIMIT_MIN_PCT {
        HARDWARE_CHARGE_LIMIT_MIN_PCT
    } else if pct > HARDWARE_CHARGE_LIMIT_MAX_PCT {
        HARDWARE_CHARGE_LIMIT_MAX_PCT
    } else {
        pct
    }
}

/// Read-only probe result for kernel `charge_control_end_threshold` support.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HardwareChargeLimitProbe {
    pub supported: bool,
    pub current_threshold_pct: Option<u8>,
    pub supply_name: Option<String>,
}

impl HardwareChargeLimitProbe {
    pub const fn unsupported() -> Self {
        Self {
            supported: false,
            current_threshold_pct: None,
            supply_name: None,
        }
    }
}

/// Probe a `/sys/class/power_supply`-compatible directory read-only for a primary
/// battery exposing `charge_control_end_threshold`. Strictly forbids [`FORBIDDEN_NPU_PREFIX`].
pub fn probe_charge_control_from_dir(power_supply_root: &Path) -> HardwareChargeLimitProbe {
    if is_forbidden_npu_path(power_supply_root) {
        return HardwareChargeLimitProbe::unsupported();
    }
    let Ok(entries) = std::fs::read_dir(power_supply_root) else {
        return HardwareChargeLimitProbe::unsupported();
    };
    let mut best: Option<(u8, String, u8)> = None;
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() || is_forbidden_npu_path(&dir) {
            continue;
        }
        let kind = read_small_text(&dir.join("type"), MAX_VPOWER_FILE_BYTES)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if kind != "battery" {
            continue;
        }
        if let Some(scope) = read_small_text(&dir.join("scope"), MAX_VPOWER_FILE_BYTES)
            && scope.trim().eq_ignore_ascii_case("device")
        {
            continue;
        }
        if let Some(present) = read_small_text(&dir.join("present"), MAX_VPOWER_FILE_BYTES)
            && present.trim() == "0"
        {
            continue;
        }
        let Some(raw_thresh) =
            read_small_text(&dir.join(CHARGE_CONTROL_END_THRESHOLD_ATTR), MAX_VPOWER_FILE_BYTES)
        else {
            continue;
        };
        let Ok(parsed) = raw_thresh.trim().parse::<u16>() else {
            continue;
        };
        if parsed == 0 || parsed > 100 {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let lower = name.to_ascii_lowercase();
        let priority = if lower == "battery" || lower.contains("qcom-battmgr") {
            3
        } else if lower.starts_with("bat") {
            2
        } else {
            1
        };
        let clamped = clamp_hardware_charge_limit_pct(parsed as u8);
        if best.as_ref().is_none_or(|(p, _, _)| priority > *p) {
            best = Some((priority, name, clamped));
        }
    }
    match best {
        Some((_, supply_name, pct)) => HardwareChargeLimitProbe {
            supported: true,
            current_threshold_pct: Some(pct),
            supply_name: Some(supply_name),
        },
        None => HardwareChargeLimitProbe::unsupported(),
    }
}

/// Probe `/sys/class/power_supply` read-only on Linux for `charge_control_end_threshold`.
pub fn probe_system_charge_control() -> HardwareChargeLimitProbe {
    #[cfg(target_os = "linux")]
    {
        probe_charge_control_from_dir(Path::new(SYSFS_POWER_SUPPLY_DIR))
    }
    #[cfg(not(target_os = "linux"))]
    {
        HardwareChargeLimitProbe::unsupported()
    }
}

/// Build a validated `SetMaxChargeLevel` command for the handheld battery charge-limit UI.
/// Never touches [`FORBIDDEN_NPU_PREFIX`].
pub fn cmd_set_hardware_charge_limit(
    enabled: bool,
    threshold_pct: u8,
) -> Result<ArgvCommand, ArmadaPowerError> {
    let level = if enabled {
        let clamped = clamp_hardware_charge_limit_pct(threshold_pct);
        if clamped >= HARDWARE_CHARGE_LIMIT_MAX_PCT {
            CHARGE_LIMIT_DISABLED
        } else {
            i32::from(clamped)
        }
    } else {
        CHARGE_LIMIT_DISABLED
    };
    let cmd = cmd_set_max_charge_level(level);
    cmd.validate()?;
    Ok(cmd)
}

/// Build `busctl --system call` for `com.steampowered.SteamOSManager1.SetWifiPowerManagementState(u32)`.
pub fn cmd_set_wifi_power_management_state(state: WifiPowerManagementState) -> ArgvCommand {
    ArgvCommand::new(
        BUSCTL_PROGRAM,
        vec![
            "--system".to_string(),
            "call".to_string(),
            STEAMOS_MANAGER_SERVICE.to_string(),
            STEAMOS_MANAGER_OBJECT_PATH.to_string(),
            STEAMOS_MANAGER_INTERFACE.to_string(),
            "SetWifiPowerManagementState".to_string(),
            "u".to_string(),
            state.as_dbus_u32().to_string(),
        ],
    )
}

/// Strip an optional D-Bus variant prefix (`v `) returned by `Properties.Get`.
fn strip_busctl_variant_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("v ") {
        rest.trim_start()
    } else {
        trimmed
    }
}

/// Parse a `busctl get-property` string reply such as `s "Balanced"` or `v s "Balanced"`.
pub fn parse_busctl_string(raw: &str) -> Result<String, ArmadaPowerError> {
    let trimmed = strip_busctl_variant_prefix(raw);
    let rest = trimmed
        .strip_prefix("s ")
        .ok_or_else(|| ArmadaPowerError::BusctlParse {
            expected: "string (s \"...\")",
            raw: raw.to_string(),
        })?
        .trim();

    let (parsed, tail) = parse_quoted_token(rest).ok_or_else(|| ArmadaPowerError::BusctlParse {
        expected: "quoted string",
        raw: raw.to_string(),
    })?;
    if !tail.trim().is_empty() {
        return Err(ArmadaPowerError::BusctlParse {
            expected: "single quoted string",
            raw: raw.to_string(),
        });
    }
    Ok(parsed)
}

/// Parse a `busctl get-property` unsigned integer reply (`u`, `y`, `q`, `t`).
pub fn parse_busctl_u32(raw: &str) -> Result<u32, ArmadaPowerError> {
    let trimmed = strip_busctl_variant_prefix(raw);
    let mut parts = trimmed.split_whitespace();
    let sig = parts.next();
    let val = parts.next();
    if !matches!(sig, Some("u" | "y" | "q" | "t")) || parts.next().is_some() {
        return Err(ArmadaPowerError::BusctlParse {
            expected: "unsigned integer (u <n>)",
            raw: raw.to_string(),
        });
    }
    let val = val.ok_or_else(|| ArmadaPowerError::BusctlParse {
        expected: "unsigned integer (u <n>)",
        raw: raw.to_string(),
    })?;
    val.parse::<u32>()
        .map_err(|_| ArmadaPowerError::BusctlParse {
            expected: "u32",
            raw: raw.to_string(),
        })
}

/// Parse a `busctl get-property` signed integer reply (`i`, `n`, `x`).
pub fn parse_busctl_i32(raw: &str) -> Result<i32, ArmadaPowerError> {
    let trimmed = strip_busctl_variant_prefix(raw);
    let mut parts = trimmed.split_whitespace();
    let sig = parts.next();
    let val = parts.next();
    if !matches!(sig, Some("i" | "n" | "x")) || parts.next().is_some() {
        return Err(ArmadaPowerError::BusctlParse {
            expected: "signed integer (i <n>)",
            raw: raw.to_string(),
        });
    }
    let val = val.ok_or_else(|| ArmadaPowerError::BusctlParse {
        expected: "signed integer (i <n>)",
        raw: raw.to_string(),
    })?;
    val.parse::<i32>()
        .map_err(|_| ArmadaPowerError::BusctlParse {
            expected: "i32",
            raw: raw.to_string(),
        })
}

/// Parse a `busctl get-property` numeric temperature/float reply (`d`, `i`, `u`, `n`, `q`).
pub fn parse_busctl_f32(raw: &str) -> Result<f32, ArmadaPowerError> {
    let trimmed = strip_busctl_variant_prefix(raw);
    let mut parts = trimmed.split_whitespace();
    let sig = parts.next();
    let val = parts.next();
    if !matches!(sig, Some("d" | "i" | "u" | "n" | "q")) || parts.next().is_some() {
        return Err(ArmadaPowerError::BusctlParse {
            expected: "numeric value (d/i/u <n>)",
            raw: raw.to_string(),
        });
    }
    let val = val.ok_or_else(|| ArmadaPowerError::BusctlParse {
        expected: "f32",
        raw: raw.to_string(),
    })?;
    let parsed = val
        .parse::<f32>()
        .map_err(|_| ArmadaPowerError::BusctlParse {
            expected: "f32",
            raw: raw.to_string(),
        })?;
    if !parsed.is_finite() {
        return Err(ArmadaPowerError::BusctlParse {
            expected: "finite f32",
            raw: raw.to_string(),
        });
    }
    Ok(parsed)
}

/// Parse a `busctl get-property` string-array reply such as
/// `as 3 "Eco" "Balanced" "Performance"`.
pub fn parse_busctl_string_array(raw: &str) -> Result<Vec<String>, ArmadaPowerError> {
    let trimmed = strip_busctl_variant_prefix(raw);
    let rest = trimmed
        .strip_prefix("as ")
        .ok_or_else(|| ArmadaPowerError::BusctlParse {
            expected: "string array (as <count> ...)",
            raw: raw.to_string(),
        })?
        .trim_start();

    let (count_str, mut cursor) = match rest.find(char::is_whitespace) {
        Some(idx) => (&rest[..idx], rest[idx..].trim_start()),
        None => (rest, ""),
    };
    let expected_count =
        count_str
            .parse::<usize>()
            .map_err(|_| ArmadaPowerError::BusctlParse {
                expected: "string array count",
                raw: raw.to_string(),
            })?;
    if expected_count > 1024 {
        return Err(ArmadaPowerError::BusctlParse {
            expected: "string array count <= 1024",
            raw: raw.to_string(),
        });
    }

    let mut out = Vec::with_capacity(expected_count.min(32));
    for _ in 0..expected_count {
        let (item, tail) =
            parse_quoted_token(cursor).ok_or_else(|| ArmadaPowerError::BusctlParse {
                expected: "quoted string array element",
                raw: raw.to_string(),
            })?;
        out.push(item);
        cursor = tail.trim_start();
    }

    if !cursor.is_empty() {
        return Err(ArmadaPowerError::BusctlParse {
            expected: "exact number of string array elements",
            raw: raw.to_string(),
        });
    }
    Ok(out)
}

fn parse_quoted_token(input: &str) -> Option<(String, &str)> {
    let mut chars = input.char_indices();
    let (_, first) = chars.next()?;
    if first != '"' {
        return None;
    }

    let mut out = String::new();
    let mut escaped = false;
    for (idx, ch) in chars {
        if escaped {
            match ch {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                other => out.push(other),
            }
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '"' => {
                let next_idx = idx + ch.len_utf8();
                return Some((out, &input[next_idx..]));
            }
            other => out.push(other),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_clock_mhz_clamping_boundaries() {
        assert_eq!(clamp_gpu_clock_mhz(0), 160);
        assert_eq!(clamp_gpu_clock_mhz(159), 160);
        assert_eq!(clamp_gpu_clock_mhz(160), 160);
        assert_eq!(clamp_gpu_clock_mhz(640), 640);
        assert_eq!(clamp_gpu_clock_mhz(1100), 1100);
        assert_eq!(clamp_gpu_clock_mhz(1101), 1100);
        assert_eq!(clamp_gpu_clock_mhz(u32::MAX), 1100);

        assert_eq!(GpuPerfLevel::manual(80), GpuPerfLevel::Manual { mhz: 160 });
        assert_eq!(GpuPerfLevel::manual(1500), GpuPerfLevel::Manual { mhz: 1100 });
        assert_eq!(GpuPerfLevel::Manual { mhz: 50 }.clamped(), GpuPerfLevel::Manual { mhz: 160 });
        assert_eq!(GpuPerfLevel::Auto.manual_mhz(), None);
        assert_eq!(GpuPerfLevel::Manual { mhz: 2000 }.manual_mhz(), Some(1100));
    }

    #[test]
    fn charge_limit_clamping_boundaries() {
        assert_eq!(clamp_max_charge_level(-50), 0);
        assert_eq!(clamp_max_charge_level(0), 0);
        assert_eq!(clamp_max_charge_level(1), 50);
        assert_eq!(clamp_max_charge_level(49), 50);
        assert_eq!(clamp_max_charge_level(50), 50);
        assert_eq!(clamp_max_charge_level(80), 80);
        assert_eq!(clamp_max_charge_level(100), 100);
        assert_eq!(clamp_max_charge_level(135), 100);

        assert_eq!(ChargeLimit::from_i32(0), ChargeLimit::Disabled);
        assert_eq!(ChargeLimit::from_i32(-5), ChargeLimit::Disabled);
        assert_eq!(ChargeLimit::from_i32(100), ChargeLimit::Disabled);
        assert_eq!(ChargeLimit::from_i32(30), ChargeLimit::Limited { percent: 50 });
        assert_eq!(ChargeLimit::from_i32(80), ChargeLimit::Limited { percent: 80 });
        assert_eq!(ChargeLimit::Disabled.as_dbus_i32(), 0);
        assert_eq!(ChargeLimit::Limited { percent: 85 }.as_dbus_i32(), 85);
    }

    #[test]
    fn busctl_command_generation_armada_and_steamos() {
        let cmd = cmd_set_profile(ArmadaPowerProfile::Performance);
        assert_eq!(cmd.program, "busctl");
        assert_eq!(
            cmd.args,
            vec![
                "--system",
                "set-property",
                "org.armada.Power",
                "/org/armada/Power",
                "org.armada.Power1",
                "Profile",
                "s",
                "Performance",
            ]
        );
        assert!(cmd.validate().is_ok());

        let gov = cmd_set_cpu_governor(CpuGovernor::Schedutil);
        assert_eq!(gov.args[5], "CpuScalingGovernor");
        assert_eq!(gov.args[7], "schedutil");
        assert!(gov.validate().is_ok());

        let gpu_auto = cmd_set_gpu_performance_level(GpuPerfLevel::Auto);
        assert_eq!(gpu_auto.len(), 1);
        assert_eq!(gpu_auto[0].args[5], "GpuPerformanceLevel");
        assert_eq!(gpu_auto[0].args[7], "auto");

        let gpu_manual = cmd_set_gpu_performance_level(GpuPerfLevel::Manual { mhz: 9999 });
        assert_eq!(gpu_manual.len(), 2);
        assert_eq!(gpu_manual[0].args[7], "manual");
        assert_eq!(gpu_manual[1].args[5], "ManualGpuClock");
        assert_eq!(gpu_manual[1].args[6], "u");
        assert_eq!(gpu_manual[1].args[7], "1100");
        assert!(gpu_manual.iter().all(|c| c.validate().is_ok()));

        let sched = cmd_set_cpu_scheduler(CpuSchedulerMode::Lavd);
        assert_eq!(
            sched.args,
            vec![
                "--system",
                "set-property",
                "com.steampowered.SteamOSManager1",
                "/com/steampowered/SteamOSManager1",
                "com.steampowered.SteamOSManager1",
                "CpuScheduler",
                "s",
                "lavd",
            ]
        );

        let charge = cmd_set_max_charge_level(25);
        assert_eq!(
            charge.args,
            vec![
                "--system",
                "call",
                "com.steampowered.SteamOSManager1",
                "/com/steampowered/SteamOSManager1",
                "com.steampowered.SteamOSManager1",
                "SetMaxChargeLevel",
                "i",
                "50",
            ]
        );

        let charge_off = cmd_set_max_charge_level(0);
        assert_eq!(charge_off.args[7], "0");

        let wifi = cmd_set_wifi_power_management_state(WifiPowerManagementState::Enabled);
        assert_eq!(
            wifi.args,
            vec![
                "--system",
                "call",
                "com.steampowered.SteamOSManager1",
                "/com/steampowered/SteamOSManager1",
                "com.steampowered.SteamOSManager1",
                "SetWifiPowerManagementState",
                "u",
                "1",
            ]
        );

        let get_temp = cmd_get_armada_property(ArmadaProperty::Temperature);
        assert_eq!(get_temp.args[1], "get-property");
        assert_eq!(get_temp.args[5], "Temperature");
        assert!(get_temp.validate().is_ok());
    }

    #[test]
    fn argv_validation_rejects_shell_and_control_chars() {
        let shell_cmd = ArgvCommand::new("sh", vec!["-c".into(), "echo hi".into()]);
        assert!(matches!(
            shell_cmd.validate(),
            Err(ArmadaPowerError::InvalidCommand { .. })
        ));

        let newline_cmd = ArgvCommand::new("busctl", vec!["--system\nrm".into()]);
        assert!(matches!(
            newline_cmd.validate(),
            Err(ArmadaPowerError::InvalidCommand { .. })
        ));

        let nul_cmd = ArgvCommand::new("busctl", vec!["a\0b".into()]);
        assert!(matches!(
            nul_cmd.validate(),
            Err(ArmadaPowerError::InvalidCommand { .. })
        ));
    }

    #[test]
    fn npu_write_forbid_invariant() {
        assert_eq!(FORBIDDEN_NPU_PREFIX, "/run/vela-npu/power");

        assert!(assert_path_writable_not_npu(Path::new("/run/vela-npu/power")).is_err());
        assert!(assert_path_writable_not_npu(Path::new("/run/vela-npu/power/")).is_err());
        assert!(assert_path_writable_not_npu(Path::new("/run/vela-npu/power/limit")).is_err());
        assert!(
            assert_path_writable_not_npu(Path::new("/run/vela-npu/other/../power/state")).is_err()
        );
        assert!(assert_path_writable_not_npu(Path::new("\\run\\vela-npu\\power\\mode")).is_err());

        // Sibling paths outside /run/vela-npu/power remain allowed.
        assert!(assert_path_writable_not_npu(Path::new("/run/vpower/battery_percent")).is_ok());
        assert!(assert_path_writable_not_npu(Path::new("/run/vela-npu/power_status")).is_ok());

        // ArgvCommand also blocks any argument referencing the forbidden NPU prefix.
        let bad_cmd = ArgvCommand::new(
            "busctl",
            vec!["--system".into(), "/run/vela-npu/power/limit".into()],
        );
        assert!(matches!(
            bad_cmd.validate(),
            Err(ArmadaPowerError::ForbiddenNpuWrite { .. })
        ));
        assert!(bad_cmd.to_std_command().is_err());
    }

    #[test]
    fn parse_busctl_replies_and_telemetry() {
        assert_eq!(parse_busctl_string(r#"s "Balanced""#).unwrap(), "Balanced");
        assert_eq!(parse_busctl_string(r#"s "a \"b\" \\ c""#).unwrap(), r#"a "b" \ c"#);
        assert!(parse_busctl_string("u 42").is_err());

        assert_eq!(parse_busctl_u32("u 850").unwrap(), 850);
        assert_eq!(parse_busctl_u32("y 128").unwrap(), 128);
        assert!(parse_busctl_u32("s \"850\"").is_err());

        assert_eq!(parse_busctl_i32("i -1").unwrap(), -1);
        assert_eq!(parse_busctl_f32("d 54.25").unwrap(), 54.25);
        assert!(parse_busctl_f32("d NaN").is_err());

        assert_eq!(
            parse_busctl_string_array(r#"as 3 "Eco" "Balanced" "Performance""#).unwrap(),
            vec!["Eco", "Balanced", "Performance"]
        );
        assert_eq!(parse_busctl_string_array("as 0").unwrap(), Vec::<String>::new());
        assert!(parse_busctl_string_array(r#"as 2 "Eco""#).is_err());

        let raw = ArmadaBusctlRawOutputs {
            fan_mode: Some(r#"s "smart""#),
            fan_pwm: Some("u 140"),
            fan_rpm: Some("u 3200"),
            temperature: Some("d 58.5"),
            profile: Some(r#"s "Performance""#),
            governor: Some(r#"s "schedutil""#),
            gpu_performance_level: Some(r#"s "manual""#),
            manual_gpu_clock: Some("u 1400"), // clamped to 1100
            available_profiles: Some(r#"as 3 "Eco" "Balanced" "Performance""#),
            suggested_default_profile: Some(r#"s "Balanced""#),
        };
        let tel = ArmadaPowerTelemetry::from_busctl_outputs(&raw).unwrap();
        assert_eq!(tel.fan_mode.as_deref(), Some("smart"));
        assert_eq!(tel.fan_pwm, Some(140));
        assert_eq!(tel.fan_rpm, Some(3200));
        assert_eq!(tel.temperature_c, Some(58.5));
        assert_eq!(tel.profile, Some(ArmadaPowerProfile::Performance));
        assert_eq!(tel.governor, Some(CpuGovernor::Schedutil));
        assert_eq!(tel.gpu_level, Some(GpuPerfLevel::Manual { mhz: 1100 }));
        assert_eq!(
            tel.available_profiles,
            vec![
                ArmadaPowerProfile::Eco,
                ArmadaPowerProfile::Balanced,
                ArmadaPowerProfile::Performance,
            ]
        );
        assert_eq!(
            tel.suggested_default_profile,
            Some(ArmadaPowerProfile::Balanced)
        );
    }

    #[test]
    fn vpower_string_and_directory_parsing() {
        let snap = VPowerSnapshot::parse_fields(
            Some("1\n"),
            Some("84.6\n"),
            Some("Charging\n"),
            Some("1920\n"),
            Some("-1\n"),
        );
        assert_eq!(snap.ac_online, Some(true));
        assert_eq!(snap.battery_percent, Some(85));
        assert_eq!(snap.battery_status, VPowerBatteryStatus::Charging);
        assert_eq!(snap.secs_until_battery_full, Some(1920));
        assert_eq!(snap.secs_until_shutdown_request, None);

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ac_status"), "0\n").unwrap();
        std::fs::write(dir.path().join("battery_percent"), "112\n").unwrap();
        std::fs::write(dir.path().join("battery_status"), "Discharging\n").unwrap();
        std::fs::write(dir.path().join("secs_until_battery_full"), "0\n").unwrap();
        std::fs::write(dir.path().join("secs_until_shutdown_request"), "45\n").unwrap();

        let disk_snap = VPowerSnapshot::read_from_dir(dir.path());
        assert_eq!(disk_snap.ac_online, Some(false));
        assert_eq!(disk_snap.battery_percent, Some(100));
        assert_eq!(disk_snap.battery_status, VPowerBatteryStatus::Discharging);
        assert_eq!(disk_snap.secs_until_battery_full, Some(0));
        assert_eq!(disk_snap.secs_until_shutdown_request, Some(45));
    }

    #[test]
    fn bilingual_labels_and_serde_roundtrip() {
        assert_eq!(ArmadaPowerProfile::Eco.label(i18n::Lang::English), "Eco");
        assert_eq!(
            ArmadaPowerProfile::Eco.label(i18n::Lang::SimplifiedChinese),
            "节能"
        );
        assert_eq!(CpuGovernor::Schedutil.label(i18n::Lang::English), "Schedutil");
        assert_eq!(
            CpuGovernor::Schedutil.label(i18n::Lang::SimplifiedChinese),
            "调度动态"
        );
        assert_eq!(
            GpuPerfLevel::manual(750).label(i18n::Lang::English),
            "Manual (750 MHz)"
        );
        assert_eq!(
            GpuPerfLevel::manual(750).label(i18n::Lang::SimplifiedChinese),
            "手动 (750 MHz)"
        );
        assert_eq!(
            CpuSchedulerMode::Lavd.label(i18n::Lang::SimplifiedChinese),
            "LAVD 调度器"
        );
        assert_eq!(
            ChargeLimit::Disabled.label(i18n::Lang::SimplifiedChinese),
            "关闭 (100%)"
        );
        assert_eq!(
            WifiPowerManagementState::Enabled.label(i18n::Lang::SimplifiedChinese),
            "开启"
        );
        assert_eq!(
            VPowerBatteryStatus::Charging.label(i18n::Lang::SimplifiedChinese),
            "充电中"
        );

        let telemetry = ArmadaPowerTelemetry {
            fan_mode: Some("auto".to_string()),
            fan_pwm: Some(90),
            fan_rpm: Some(2100),
            temperature_c: Some(46.5),
            profile: Some(ArmadaPowerProfile::Balanced),
            governor: Some(CpuGovernor::Ondemand),
            gpu_level: Some(GpuPerfLevel::manual(600)),
            available_profiles: vec![
                ArmadaPowerProfile::Eco,
                ArmadaPowerProfile::Balanced,
                ArmadaPowerProfile::Performance,
            ],
            suggested_default_profile: Some(ArmadaPowerProfile::Balanced),
        };
        let tel_json = serde_json::to_string(&telemetry).unwrap();
        let tel_back: ArmadaPowerTelemetry = serde_json::from_str(&tel_json).unwrap();
        assert_eq!(tel_back, telemetry);

        let vpower = VPowerSnapshot {
            ac_online: Some(true),
            battery_percent: Some(72),
            battery_status: VPowerBatteryStatus::Charging,
            secs_until_battery_full: Some(900),
            secs_until_shutdown_request: None,
        };
        let vp_json = serde_json::to_string(&vpower).unwrap();
        let vp_back: VPowerSnapshot = serde_json::from_str(&vp_json).unwrap();
        assert_eq!(vp_back, vpower);

        let cmd = cmd_set_max_charge_level(80);
        let cmd_json = serde_json::to_string(&cmd).unwrap();
        let cmd_back: ArgvCommand = serde_json::from_str(&cmd_json).unwrap();
        assert_eq!(cmd_back, cmd);
    }

    #[test]
    fn npu_guard_blocks_quoted_uppercase_and_vpower_redirection() {
        assert!(is_forbidden_npu_str(r#""/run/vela-npu/power""#));
        assert!(is_forbidden_npu_str("/RUN/VELA-NPU/POWER/limit"));
        assert!(is_forbidden_npu_str("--target=/run/vela-npu/foo/../power"));
        assert!(!is_forbidden_npu_str("/run/vela-npu/power_status"));
        assert!(!is_forbidden_npu_str("/run/vpower/battery_percent"));

        let quoted_cmd = ArgvCommand::new("busctl", vec![r#""/run/vela-npu/power""#.into()]);
        assert!(matches!(
            quoted_cmd.validate(),
            Err(ArmadaPowerError::ForbiddenNpuWrite { .. })
        ));

        let busybox_cmd = ArgvCommand::new("busybox", vec!["sh".into()]);
        assert!(matches!(
            busybox_cmd.validate(),
            Err(ArmadaPowerError::InvalidCommand { .. })
        ));

        // Reading VPowerSnapshot from forbidden NPU prefix returns default without touching it.
        let snap = VPowerSnapshot::read_from_dir(Path::new(FORBIDDEN_NPU_PREFIX));
        assert_eq!(snap, VPowerSnapshot::default());
    }

    #[test]
    fn telemetry_profile_validation_variant_busctl_and_sensor_sanitization() {
        assert_eq!(parse_busctl_string(r#"v s "Balanced""#).unwrap(), "Balanced");
        assert_eq!(parse_busctl_u32("v u 640").unwrap(), 640);
        assert_eq!(parse_busctl_i32("v i -5").unwrap(), -5);
        assert_eq!(parse_busctl_f32("v d 51.5").unwrap(), 51.5);
        assert_eq!(
            parse_busctl_string_array(r#"v as 2 "Eco" "Balanced""#).unwrap(),
            vec!["Eco", "Balanced"]
        );
        assert!(parse_busctl_string_array(r#"as 2048 "Eco""#).is_err());

        let raw = ArmadaBusctlRawOutputs {
            fan_pwm: Some("u 128"),
            temperature: Some("d 58500"),
            profile: Some(r#"s "ECO""#),
            available_profiles: Some(r#"as 3 "Eco" "Balanced" "Eco""#),
            suggested_default_profile: Some(r#"s "Balanced""#),
            ..ArmadaBusctlRawOutputs::default()
        };
        let tel = ArmadaPowerTelemetry::from_busctl_outputs(&raw).unwrap();
        assert_eq!(tel.profile, Some(ArmadaPowerProfile::Eco));
        assert_eq!(
            tel.available_profiles,
            vec![ArmadaPowerProfile::Eco, ArmadaPowerProfile::Balanced]
        );
        assert!(tel.is_profile_available(ArmadaPowerProfile::Eco));
        assert!(!tel.is_profile_available(ArmadaPowerProfile::Performance));
        assert_eq!(
            tel.validated_profile(ArmadaPowerProfile::Performance),
            ArmadaPowerProfile::Balanced
        );
        assert_eq!(tel.sanitized_temperature_c(), Some(58.5));
        assert_eq!(tel.fan_pwm_percent(), Some(50));

        assert!(
            cmd_set_profile_validated(ArmadaPowerProfile::Eco, &tel.available_profiles).is_ok()
        );
        assert!(matches!(
            cmd_set_profile_validated(ArmadaPowerProfile::Performance, &tel.available_profiles),
            Err(ArmadaPowerError::UnknownEnumValue { .. })
        ));

        // Implausible sensor reading is dropped by sanitized_temperature_c.
        let glitch = ArmadaPowerTelemetry {
            temperature_c: Some(-100.0),
            ..ArmadaPowerTelemetry::default()
        };
        assert_eq!(glitch.sanitized_temperature_c(), None);
    }

    #[test]
    fn hardware_charge_limit_probe_clamps_and_forbids_npu_path() {
        assert_eq!(clamp_hardware_charge_limit_pct(10), 60);
        assert_eq!(clamp_hardware_charge_limit_pct(80), 80);
        assert_eq!(clamp_hardware_charge_limit_pct(150), 100);

        // Forbidden NPU directory is strictly rejected without probing.
        let npu_probe = probe_charge_control_from_dir(Path::new(FORBIDDEN_NPU_PREFIX));
        assert!(!npu_probe.supported);
        assert_eq!(npu_probe.current_threshold_pct, None);

        let cmd_on = cmd_set_hardware_charge_limit(true, 80).expect("valid charge limit cmd");
        assert_eq!(cmd_on.args.last().map(String::as_str), Some("80"));
        assert!(!cmd_on.args.iter().any(|a| is_forbidden_npu_str(a)));

        let cmd_off = cmd_set_hardware_charge_limit(false, 80).expect("valid disable cmd");
        assert_eq!(cmd_off.args.last().map(String::as_str), Some("0"));
    }
}
