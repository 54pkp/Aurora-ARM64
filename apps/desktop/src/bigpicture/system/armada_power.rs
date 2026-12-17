//! Stage 2 real-hardware power bridge for Odin 3 Armada (`org.armada.Power`)
//! and battery charge-limit control (`com.steampowered.SteamOSManager1`).
//!
//! This module is intentionally pure and portable across Linux ARM64 and Windows:
//! - Validated, zero-shell-interpolation [`ArgvCommand`] builders for `busctl --system`.
//! - Pure parsers for `busctl get-property` replies.
//! - Battery charge-limit policy (`60%..=100%`, default `80%`) and read-only sysfs probe.
//! - Compile-time and runtime safety guards forbidding any write to
//!   [`FORBIDDEN_NPU_PREFIX`] (`/run/vela-npu/power`).

use std::fmt;
#[cfg(any(test, target_os = "linux"))]
use std::io::Read;
#[cfg(any(test, target_os = "linux"))]
use std::path::{Component, Path};
use std::path::PathBuf;
#[cfg(any(test, target_os = "linux"))]
use std::process::Command;
use std::sync::atomic::{AtomicU8, Ordering};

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
#[cfg(any(test, target_os = "linux"))]
pub const STEAMOS_MANAGER_SERVICE: &str = "com.steampowered.SteamOSManager1";
/// SteamOS Manager D-Bus object path.
#[cfg(any(test, target_os = "linux"))]
pub const STEAMOS_MANAGER_OBJECT_PATH: &str = "/com/steampowered/SteamOSManager1";
/// SteamOS Manager D-Bus interface name.
#[cfg(any(test, target_os = "linux"))]
pub const STEAMOS_MANAGER_INTERFACE: &str = "com.steampowered.SteamOSManager1";

/// Hard read-only NPU power directory prefix. Writing anywhere under this
/// prefix is strictly forbidden (keep `Odin3 NPU Power 0.1.1` read-only).
pub const FORBIDDEN_NPU_PREFIX: &str = "/run/vela-npu/power";

/// Sentinel value disabling battery charge limiting in `SetMaxChargeLevel`.
#[cfg(any(test, target_os = "linux"))]
pub const CHARGE_LIMIT_DISABLED: i32 = 0;

/// Linux sysfs root directory for read-only battery charge-control probing.
#[cfg(any(test, target_os = "linux"))]
pub const SYSFS_POWER_SUPPLY_DIR: &str = "/sys/class/power_supply";
/// Standard Linux kernel battery charge-limit threshold attribute (read-only probe).
#[cfg(any(test, target_os = "linux"))]
pub const CHARGE_CONTROL_END_THRESHOLD_ATTR: &str = "charge_control_end_threshold";
/// Minimum selectable battery charge limit percentage in Settings -> Power (`60%`).
pub(crate) const CHARGE_LIMIT_MIN_PCT: u8 = 60;
/// Maximum selectable battery charge limit percentage (`100%` = full charge).
pub(crate) const CHARGE_LIMIT_MAX_PCT: u8 = 100;
/// Default battery charge limit percentage when enabled (`80%`).
pub(crate) const CHARGE_LIMIT_DEFAULT_PCT: u8 = 80;

/// Cap for reading small sysfs text files.
#[cfg(any(test, target_os = "linux"))]
const MAX_SYSFS_FILE_BYTES: usize = 256;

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
        ARMADA_OBJECT_PATH.as_bytes(),
        FORBIDDEN_NPU_PREFIX.as_bytes()
    ));
    #[cfg(any(test, target_os = "linux"))]
    {
        assert!(!bytes_start_with(
            STEAMOS_MANAGER_OBJECT_PATH.as_bytes(),
            FORBIDDEN_NPU_PREFIX.as_bytes()
        ));
        assert!(!bytes_start_with(
            SYSFS_POWER_SUPPLY_DIR.as_bytes(),
            FORBIDDEN_NPU_PREFIX.as_bytes()
        ));
    }
    assert!(CHARGE_LIMIT_MIN_PCT < CHARGE_LIMIT_MAX_PCT);
};

/// Errors produced by Armada power command validation, parsing, or safety guards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArmadaPowerError {
    /// Attempted to write to or target a path under [`FORBIDDEN_NPU_PREFIX`].
    ForbiddenNpuWrite { path: String },
    /// Invalid or unsafe argv command (empty program, shell binary, or control chars).
    InvalidCommand { reason: String },
    /// Malformed `busctl get-property` output.
    #[cfg(any(test, target_os = "linux"))]
    BusctlParse { expected: &'static str, raw: String },
    /// Unknown D-Bus enum token.
    #[cfg(any(test, target_os = "linux"))]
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
            #[cfg(any(test, target_os = "linux"))]
            Self::BusctlParse { expected, raw } => {
                write!(f, "failed to parse busctl {expected} from {raw:?}")
            }
            #[cfg(any(test, target_os = "linux"))]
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
#[cfg(any(test, target_os = "linux"))]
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
#[cfg(test)]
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

    #[cfg(any(test, target_os = "linux"))]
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
    #[cfg(any(test, target_os = "linux"))]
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

/// Read-only & active configuration telemetry snapshot from `org.armada.Power1`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ArmadaPowerTelemetry {
    pub fan_rpm: Option<u32>,
    pub temperature_c: Option<f32>,
    pub profile: Option<ArmadaPowerProfile>,
    pub governor: Option<CpuGovernor>,
}

/// Raw `busctl get-property` outputs for assembling [`ArmadaPowerTelemetry`].
#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Debug, Default)]
pub struct ArmadaBusctlRawOutputs<'a> {
    pub fan_rpm: Option<&'a str>,
    pub temperature: Option<&'a str>,
    pub profile: Option<&'a str>,
    pub governor: Option<&'a str>,
}

#[cfg(any(test, target_os = "linux"))]
impl ArmadaPowerTelemetry {
    /// Parse a telemetry snapshot from raw `busctl get-property` outputs.
    pub fn from_busctl_outputs(raw: &ArmadaBusctlRawOutputs<'_>) -> Result<Self, ArmadaPowerError> {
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

        Ok(Self {
            fan_rpm,
            temperature_c,
            profile,
            governor,
        })
    }
}

#[cfg(any(test, target_os = "linux"))]
fn read_small_text(path: &Path, max_bytes: usize) -> Option<String> {
    let f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::with_capacity(max_bytes.min(128));
    f.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
    String::from_utf8(buf).ok()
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
    #[cfg(any(test, target_os = "linux"))]
    pub fn to_std_command(&self) -> Result<Command, ArmadaPowerError> {
        self.validate()?;
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args);
        Ok(cmd)
    }
}

/// Live property names queried on `org.armada.Power1`.
#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ArmadaProperty {
    Profile,
    CpuScalingGovernor,
    FanRpm,
    Temperature,
}

#[cfg(any(test, target_os = "linux"))]
impl ArmadaProperty {
    pub const fn as_dbus_name(self) -> &'static str {
        match self {
            Self::Profile => "Profile",
            Self::CpuScalingGovernor => "CpuScalingGovernor",
            Self::FanRpm => "FanRpm",
            Self::Temperature => "Temperature",
        }
    }
}

/// Build `busctl --system get-property org.armada.Power /org/armada/Power org.armada.Power1 <prop>`.
#[cfg(any(test, target_os = "linux"))]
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

static LAST_REQUESTED_PROFILE: AtomicU8 = AtomicU8::new(0);

fn record_last_requested_profile(profile: ArmadaPowerProfile) {
    let code = match profile {
        ArmadaPowerProfile::Eco => 1,
        ArmadaPowerProfile::Balanced => 2,
        ArmadaPowerProfile::Performance => 3,
    };
    LAST_REQUESTED_PROFILE.store(code, Ordering::Release);
}

/// Returns the most recently requested [`ArmadaPowerProfile`] recorded whenever
/// [`cmd_set_profile`] was built, if any.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn last_requested_profile() -> Option<ArmadaPowerProfile> {
    match LAST_REQUESTED_PROFILE.load(Ordering::Acquire) {
        1 => Some(ArmadaPowerProfile::Eco),
        2 => Some(ArmadaPowerProfile::Balanced),
        3 => Some(ArmadaPowerProfile::Performance),
        _ => None,
    }
}

/// Build a validated post-wake Armada profile re-assertion command when the live
/// `org.armada.Power1.Profile` drifted across `s2idle`. Strictly rejects any
/// command targeting [`FORBIDDEN_NPU_PREFIX`] (`/run/vela-npu/power`).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn plan_post_wake_profile_reassert(
    pre_sleep: Option<ArmadaPowerProfile>,
    live: Option<ArmadaPowerProfile>,
) -> Result<Option<ArgvCommand>, ArmadaPowerError> {
    let Some(expected) = pre_sleep else {
        return Ok(None);
    };
    if live == Some(expected) {
        return Ok(None);
    }
    let cmd = cmd_set_profile(expected);
    cmd.validate()?;
    Ok(Some(cmd))
}

/// Build `busctl --system set-property` for `org.armada.Power1.Profile`.
pub fn cmd_set_profile(profile: ArmadaPowerProfile) -> ArgvCommand {
    record_last_requested_profile(profile);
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

// ============================================================================
// Hardware Battery Charge Limit Policy & Read-Only Kernel Probe
// ============================================================================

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

/// User-facing battery charge limit policy (`60%..=100%`, default `80%`, `charge_limit.json`).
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
    #[cfg(test)]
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

/// Read-only hardware capability snapshot for kernel `charge_control_end_threshold`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChargeLimitSupport {
    pub supported: bool,
    #[cfg(test)]
    pub current_threshold_pct: Option<u8>,
    #[cfg(test)]
    pub supply_name: Option<String>,
}

impl ChargeLimitSupport {
    pub(crate) const fn unsupported() -> Self {
        Self {
            supported: false,
            #[cfg(test)]
            current_threshold_pct: None,
            #[cfg(test)]
            supply_name: None,
        }
    }
}

/// Probe a `/sys/class/power_supply`-compatible directory read-only for a primary
/// battery exposing `charge_control_end_threshold`. Strictly forbids [`FORBIDDEN_NPU_PREFIX`].
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn probe_charge_control_from_dir(power_supply_root: &Path) -> ChargeLimitSupport {
    if is_forbidden_npu_path(power_supply_root) {
        return ChargeLimitSupport::unsupported();
    }
    let Ok(entries) = std::fs::read_dir(power_supply_root) else {
        return ChargeLimitSupport::unsupported();
    };
    let mut best: Option<(u8, String, u8)> = None;
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() || is_forbidden_npu_path(&dir) {
            continue;
        }
        let kind = read_small_text(&dir.join("type"), MAX_SYSFS_FILE_BYTES)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if kind != "battery" {
            continue;
        }
        if let Some(scope) = read_small_text(&dir.join("scope"), MAX_SYSFS_FILE_BYTES)
            && scope.trim().eq_ignore_ascii_case("device")
        {
            continue;
        }
        if let Some(present) = read_small_text(&dir.join("present"), MAX_SYSFS_FILE_BYTES)
            && present.trim() == "0"
        {
            continue;
        }
        let Some(raw_thresh) =
            read_small_text(&dir.join(CHARGE_CONTROL_END_THRESHOLD_ATTR), MAX_SYSFS_FILE_BYTES)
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
        let clamped = clamp_charge_limit_pct(parsed as u8);
        if best.as_ref().is_none_or(|(p, _, _)| priority > *p) {
            best = Some((priority, name, clamped));
        }
    }
    match best {
        Some((_, _supply_name, _pct)) => ChargeLimitSupport {
            supported: true,
            #[cfg(test)]
            current_threshold_pct: Some(_pct),
            #[cfg(test)]
            supply_name: Some(_supply_name),
        },
        None => ChargeLimitSupport::unsupported(),
    }
}

/// Probe `/sys/class/power_supply` read-only on Linux for `charge_control_end_threshold`.
pub(crate) fn probe_system_charge_limit() -> ChargeLimitSupport {
    #[cfg(target_os = "linux")]
    {
        probe_charge_control_from_dir(Path::new(SYSFS_POWER_SUPPLY_DIR))
    }
    #[cfg(not(target_os = "linux"))]
    {
        ChargeLimitSupport::unsupported()
    }
}

/// Build a validated `SetMaxChargeLevel` command for the handheld battery charge-limit UI.
/// Never touches [`FORBIDDEN_NPU_PREFIX`].
#[cfg(any(test, target_os = "linux"))]
pub fn cmd_set_hardware_charge_limit(
    enabled: bool,
    threshold_pct: u8,
) -> Result<ArgvCommand, ArmadaPowerError> {
    let level = if enabled {
        let clamped = clamp_charge_limit_pct(threshold_pct);
        if clamped >= CHARGE_LIMIT_MAX_PCT {
            CHARGE_LIMIT_DISABLED
        } else {
            i32::from(clamped)
        }
    } else {
        CHARGE_LIMIT_DISABLED
    };
    let cmd = ArgvCommand::new(
        BUSCTL_PROGRAM,
        vec![
            "--system".to_string(),
            "call".to_string(),
            STEAMOS_MANAGER_SERVICE.to_string(),
            STEAMOS_MANAGER_OBJECT_PATH.to_string(),
            STEAMOS_MANAGER_INTERFACE.to_string(),
            "SetMaxChargeLevel".to_string(),
            "i".to_string(),
            level.to_string(),
        ],
    );
    cmd.validate()?;
    Ok(cmd)
}

/// Persisted battery charge limit policy filename under `client::store::config_dir()`.
#[cfg(any(test, target_os = "linux"))]
pub(crate) const CHARGE_LIMIT_FILENAME: &str = "charge_limit.json";

/// Load a persisted [`ChargeLimitPolicy`] from `path`, refusing symlinks, oversized
/// files, or any path under [`FORBIDDEN_NPU_PREFIX`].
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn load_charge_limit_policy_from_path(path: &Path) -> Option<ChargeLimitPolicy> {
    if is_forbidden_npu_path(path) {
        return None;
    }
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > 16 * 1024 {
        return None;
    }
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<ChargeLimitPolicy>(&raw)
        .ok()
        .map(ChargeLimitPolicy::sanitized)
}

/// Apply persisted `charge_limit.json` to `com.steampowered.SteamOSManager1` on cold boot
/// or post-wake if the host battery exposes `charge_control_end_threshold`.
/// Strictly read-only on `/run/vela-npu/power/`.
#[cfg(target_os = "linux")]
pub(crate) fn apply_persisted_charge_limit_blocking() -> bool {
    let path = client::store::config_dir().join(CHARGE_LIMIT_FILENAME);
    let Some(policy) = load_charge_limit_policy_from_path(&path) else {
        return false;
    };
    if !probe_system_charge_limit().supported {
        return false;
    }
    let Ok(cmd) = cmd_set_hardware_charge_limit(policy.enabled, policy.threshold_pct) else {
        return false;
    };
    let Ok(mut std_cmd) = cmd.to_std_command() else {
        return false;
    };
    std_cmd.status().is_ok_and(|s| s.success())
}

/// Strip an optional D-Bus variant prefix (`v `) returned by `Properties.Get`.
#[cfg(any(test, target_os = "linux"))]
fn strip_busctl_variant_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("v ") {
        rest.trim_start()
    } else {
        trimmed
    }
}

/// Parse a `busctl get-property` string reply such as `s "Balanced"` or `v s "Balanced"`.
#[cfg(any(test, target_os = "linux"))]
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
#[cfg(any(test, target_os = "linux"))]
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

/// Parse a `busctl get-property` numeric temperature/float reply (`d`, `i`, `u`, `n`, `q`).
#[cfg(any(test, target_os = "linux"))]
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

#[cfg(any(test, target_os = "linux"))]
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
    fn busctl_command_generation_armada_and_charge_limit() {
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

        let get_temp = cmd_get_armada_property(ArmadaProperty::Temperature);
        assert_eq!(get_temp.args[1], "get-property");
        assert_eq!(get_temp.args[5], "Temperature");
        assert!(get_temp.validate().is_ok());

        let cmd_on = cmd_set_hardware_charge_limit(true, 80).expect("valid charge limit cmd");
        assert_eq!(
            cmd_on.args,
            vec![
                "--system",
                "call",
                "com.steampowered.SteamOSManager1",
                "/com/steampowered/SteamOSManager1",
                "com.steampowered.SteamOSManager1",
                "SetMaxChargeLevel",
                "i",
                "80",
            ]
        );
        assert!(!cmd_on.args.iter().any(|a| is_forbidden_npu_str(a)));

        let cmd_off = cmd_set_hardware_charge_limit(false, 80).expect("valid disable cmd");
        assert_eq!(cmd_off.args.last().map(String::as_str), Some("0"));

        let cmd_full = cmd_set_hardware_charge_limit(true, 100).expect("valid 100% disable cmd");
        assert_eq!(cmd_full.args.last().map(String::as_str), Some("0"));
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

        // Quoted/uppercase/traversal variants are also blocked.
        assert!(is_forbidden_npu_str(r#""/run/vela-npu/power""#));
        assert!(is_forbidden_npu_str("/RUN/VELA-NPU/POWER/limit"));
        assert!(is_forbidden_npu_str("--target=/run/vela-npu/foo/../power"));
        assert!(!is_forbidden_npu_str("/run/vela-npu/power_status"));
    }

    #[test]
    fn parse_busctl_replies_and_telemetry() {
        assert_eq!(parse_busctl_string(r#"s "Balanced""#).unwrap(), "Balanced");
        assert_eq!(parse_busctl_string(r#"v s "Balanced""#).unwrap(), "Balanced");
        assert_eq!(parse_busctl_string(r#"s "a \"b\" \\ c""#).unwrap(), r#"a "b" \ c"#);
        assert!(parse_busctl_string("u 42").is_err());

        assert_eq!(parse_busctl_u32("u 850").unwrap(), 850);
        assert_eq!(parse_busctl_u32("v u 640").unwrap(), 640);
        assert_eq!(parse_busctl_u32("y 128").unwrap(), 128);
        assert!(parse_busctl_u32("s \"850\"").is_err());

        assert_eq!(parse_busctl_f32("d 54.25").unwrap(), 54.25);
        assert_eq!(parse_busctl_f32("v d 51.5").unwrap(), 51.5);
        assert!(parse_busctl_f32("d NaN").is_err());

        let raw = ArmadaBusctlRawOutputs {
            fan_rpm: Some("u 3200"),
            temperature: Some("d 58.5"),
            profile: Some(r#"s "Performance""#),
            governor: Some(r#"s "schedutil""#),
        };
        let tel = ArmadaPowerTelemetry::from_busctl_outputs(&raw).unwrap();
        assert_eq!(tel.fan_rpm, Some(3200));
        assert_eq!(tel.temperature_c, Some(58.5));
        assert_eq!(tel.profile, Some(ArmadaPowerProfile::Performance));
        assert_eq!(tel.governor, Some(CpuGovernor::Schedutil));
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

        let telemetry = ArmadaPowerTelemetry {
            fan_rpm: Some(2100),
            temperature_c: Some(46.5),
            profile: Some(ArmadaPowerProfile::Balanced),
            governor: Some(CpuGovernor::Ondemand),
        };
        let tel_json = serde_json::to_string(&telemetry).unwrap();
        let tel_back: ArmadaPowerTelemetry = serde_json::from_str(&tel_json).unwrap();
        assert_eq!(tel_back, telemetry);

        let pol = ChargeLimitPolicy {
            enabled: true,
            threshold_pct: 85,
        };
        let pol_json = serde_json::to_string(&pol).unwrap();
        let pol_back: ChargeLimitPolicy = serde_json::from_str(&pol_json).unwrap();
        assert_eq!(pol_back, pol);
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
        let unsupported = probe_charge_control_from_dir(&root);
        assert!(!unsupported.supported);
        assert_eq!(unsupported.current_threshold_pct, None);

        // Peripheral battery with attribute must be ignored.
        let pad_dir = root.join("hid-gamepad-bat");
        std::fs::create_dir_all(&pad_dir).expect("create fake pad dir");
        std::fs::write(pad_dir.join("type"), "Battery\n").expect("write pad type");
        std::fs::write(pad_dir.join("scope"), "Device\n").expect("write pad scope");
        std::fs::write(pad_dir.join("charge_control_end_threshold"), "85\n")
            .expect("write pad threshold");
        assert!(!probe_charge_control_from_dir(&root).supported);

        // 2. Supported kernel: primary battery exposes charge_control_end_threshold.
        std::fs::write(bat_dir.join("charge_control_end_threshold"), "80\n")
            .expect("write threshold");
        let supported = probe_charge_control_from_dir(&root);
        assert!(supported.supported);
        assert_eq!(supported.current_threshold_pct, Some(80));
        assert_eq!(supported.supply_name.as_deref(), Some("qcom-battmgr-bat"));

        // 3. Zero NPU path invariant: /run/vela-npu/power is strictly rejected.
        let npu_probe = probe_charge_control_from_dir(Path::new(FORBIDDEN_NPU_PREFIX));
        assert!(!npu_probe.supported);
        assert_eq!(npu_probe.current_threshold_pct, None);
        assert_eq!(npu_probe.supply_name, None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn post_wake_armada_profile_drift_reasserts_and_rejects_npu_prefix() {
        let _ = cmd_set_profile(ArmadaPowerProfile::Balanced);
        assert_eq!(last_requested_profile(), Some(ArmadaPowerProfile::Balanced));

        // No drift -> no command emitted.
        assert_eq!(
            plan_post_wake_profile_reassert(
                Some(ArmadaPowerProfile::Balanced),
                Some(ArmadaPowerProfile::Balanced)
            ),
            Ok(None)
        );
        // No pre-sleep profile -> no command emitted.
        assert_eq!(
            plan_post_wake_profile_reassert(None, Some(ArmadaPowerProfile::Eco)),
            Ok(None)
        );
        // Drifted from Balanced -> Performance across s2idle -> re-assert Balanced.
        let cmd = plan_post_wake_profile_reassert(
            Some(ArmadaPowerProfile::Balanced),
            Some(ArmadaPowerProfile::Performance),
        )
        .expect("reassert plan must succeed")
        .expect("drifted profile must emit set-property command");
        assert_eq!(cmd.program, BUSCTL_PROGRAM);
        assert_eq!(cmd.args.last().map(String::as_str), Some("Balanced"));
        assert!(cmd.validate().is_ok());

        // Any command referencing /run/vela-npu/power/ is strictly rejected.
        let bad = ArgvCommand::new(
            BUSCTL_PROGRAM,
            vec!["--path=/run/vela-npu/power/limit".to_string()],
        );
        assert!(matches!(
            bad.validate(),
            Err(ArmadaPowerError::ForbiddenNpuWrite { .. })
        ));
    }
}
