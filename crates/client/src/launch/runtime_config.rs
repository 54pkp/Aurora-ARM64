//! Per-game Compatibility & Runtime configuration, binary inspection,
//! offline-verified ARM64 guest Steamworks DLL safety, and runtime resolution.
//!
//! Private Play keeps selections only in the locked parent session. Ordinary
//! per-game selections persist exclusively under Aurora's local per-app
//! config directory (`<aurora_config_dir>/app-config/<app_id>.json`) and never
//! mutate Steam's global `config.vdf` or `CompatToolMapping`.

use model::{AppId, LaunchOption, OwnedApp};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

/// Environment variable signalling per-game opt-in to Aurora's offline-verified
/// 32/64-bit Steamworks compatibility layer on ARM64. Default is OFF.
pub const ENV_ARM_GUEST_STEAMCLIENT: &str = "AURORA_ARM_GUEST_STEAMCLIENT";

/// Environment variable opting a compatible Proton game (e.g. Proton 11 ARM64)
/// into Proton's native Wayland display driver. Default is OFF (Xwayland intact).
pub const ENV_PROTON_ENABLE_WAYLAND: &str = "PROTON_ENABLE_WAYLAND";

/// Explicit per-game override, not a Wayland launch default. CachyOS Proton maps
/// 1 to WAYLANDDRV_SSD=0 and WINE_NO_WM_DECORATION=1, selecting Wine client-side
/// decorations instead of compositor-side decorations. Leave unset to defer to Proton.
pub const ENV_PROTON_NO_WM_DECORATION: &str = "PROTON_NO_WM_DECORATION";

/// Companion variable disabling Wine's Wayland Steam overlay layer when running
/// under `PROTON_ENABLE_WAYLAND=1` (matching `odin_display`).
pub const ENV_DISABLE_WINE_WAYLAND_OVERLAY: &str = "DISABLE_WINE_WAYLAND_STEAM_OVERLAY_LAYER";

/// Schema version for per-app runtime config files.
pub const SCHEMA_VERSION: u32 = 1;

/// Fixed filenames of the offline-verified 32/64-bit guest DLL pair
/// (matching `tools/odin3-guest-pair.py` / `tools/odin3_client.py`).
pub const GUEST_DLL_NAMES: [&str; 2] = ["steamclient32.dll", "steamclient64.dll"];

/// Relative paths of the offline-verified Linux ELF64 guest `steamclient.so`
/// shared libraries shipped under Aurora's `libexec/steamclient/` directory.
pub const LINUX_GUEST_SO_AARCH64: &str = "libexec/steamclient/aarch64/steamclient.so";
pub const LINUX_GUEST_SO_X86_64: &str = "libexec/steamclient/x86_64/steamclient.so";

const MAX_CONFIG_BYTES: u64 = 64 * 1024;
const MAX_GUEST_DLL: u64 = 128 * 1024 * 1024;
/// Bounded DOS/PE prefix, optional header, and up to 96 section entries
/// (matching `tools/odin3-guest-pair.py`).
const MAX_PE_HEAD: usize = 65536 + 65535 + 96 * 40;

fn schema_v1() -> u32 {
    SCHEMA_VERSION
}

/// Detected executable architecture and launch runtime target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum BinaryKind {
    /// Native Linux ARM64 ELF executable (`EM_AARCH64`).
    NativeArm64,
    /// Linux x86-64 ELF executable (`EM_X86_64`), translated via FEX on ARM64.
    LinuxX86_64ViaFex,
    /// Linux 32-bit x86 ELF executable (`EM_386`), translated via FEX on ARM64.
    LinuxX86ViaFex,
    /// Windows 64-bit PE executable (`IMAGE_FILE_MACHINE_AMD64`), via Proton + FEX.
    WindowsX64ViaProtonFex,
    /// Windows 32-bit PE executable (`IMAGE_FILE_MACHINE_I386`), via Proton + FEX.
    WindowsX86ViaProtonFex,
    /// Windows ARM64 PE executable (`IMAGE_FILE_MACHINE_ARM64`).
    WindowsArm64ViaProton,
    /// Unix shell / script launcher (`#!`).
    LinuxScript,
    /// Could not determine binary type (missing, unreadable, or unknown format).
    #[default]
    Unknown,
}

impl BinaryKind {
    pub fn is_windows(self) -> bool {
        matches!(
            self,
            Self::WindowsX64ViaProtonFex | Self::WindowsX86ViaProtonFex | Self::WindowsArm64ViaProton
        )
    }

    pub fn is_linux(self) -> bool {
        matches!(
            self,
            Self::NativeArm64 | Self::LinuxX86_64ViaFex | Self::LinuxX86ViaFex | Self::LinuxScript
        )
    }

    pub fn pe_is_64bit(self) -> Option<bool> {
        match self {
            Self::WindowsX64ViaProtonFex => Some(true),
            Self::WindowsX86ViaProtonFex => Some(false),
            _ => None,
        }
    }
}

/// Per-game runtime and compatibility preferences persisted locally by Aurora.
/// Never written to Steam's global config.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct AppRuntimeConfig {
    #[serde(default = "schema_v1")]
    pub schema: u32,
    /// Per-game compatibility tool override:
    /// - `None`: Automatic (follow global / detected default)
    /// - `Some("@native")`: Force native Linux build
    /// - `Some("@proton")`: Force default Proton build
    /// - `Some("<tool_name>")`: Force specific discovered Proton or Wine Cellar version
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compat_tool: Option<String>,
    /// Per-game opt-in for Aurora's offline-verified 32/64-bit Steamworks
    /// compatibility layer (`AURORA_ARM_GUEST_STEAMCLIENT`).
    /// Always defaults to `false` (OFF). Never bypasses DRM or anti-cheat.
    #[serde(default)]
    pub arm_guest_steamclient: bool,
    /// Per-game opt-in for Proton's native Wayland driver (`PROTON_ENABLE_WAYLAND=1`).
    /// Always defaults to `false` (OFF) so Xwayland fallback remains intact unless
    /// explicitly enabled for a compatible Proton build (such as Proton 11 ARM64).
    #[serde(default)]
    pub prefer_wayland_proton: bool,
    /// Per-game resolution override persisted locally by Aurora (e.g. `"Default"`,
    /// `"Native"`, or `"1920x1080"`). Never written to Steam VDF files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_override: Option<String>,
    /// Fixed per-title resolutions default to external displays only.
    #[serde(default, skip_serializing_if = "is_false")]
    pub apply_resolution_to_internal: bool,
}

fn is_false(value: &bool) -> bool { !*value }

impl Default for AppRuntimeConfig {
    fn default() -> Self {
        Self {
            schema: SCHEMA_VERSION,
            compat_tool: None,
            arm_guest_steamclient: false,
            prefer_wayland_proton: false,
            resolution_override: None,
            apply_resolution_to_internal: false,
        }
    }
}

impl AppRuntimeConfig {
    pub fn is_default(&self) -> bool {
        self.compat_tool.is_none()
            && !self.arm_guest_steamclient
            && !self.prefer_wayland_proton
            && self.resolution_override.is_none()
            && !self.apply_resolution_to_internal
    }

    pub fn sanitized(mut self) -> Self {
        self.schema = SCHEMA_VERSION;
        self.compat_tool = sanitize_tool_name(self.compat_tool.as_deref());
        self.resolution_override = sanitize_resolution_override(self.resolution_override.as_deref());
        self
    }
}

fn sanitize_resolution_override(value: Option<&str>) -> Option<String> {
    let trimmed = value?.trim();
    if trimmed.is_empty() || trimmed.len() > 32 || trimmed.chars().any(char::is_control) {
        return None;
    }
    if trimmed == "Default" || trimmed == "Native" {
        return Some(trimmed.to_owned());
    }
    let (w, h) = trimmed.split_once('x')?;
    let valid_part = |part: &str| {
        !part.is_empty()
            && part.len() <= 5
            && !part.starts_with('0')
            && part.bytes().all(|b| b.is_ascii_digit())
            && part.parse::<u16>().is_ok_and(|n| n > 0)
    };
    if valid_part(w) && valid_part(h) {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

fn sanitize_tool_name(name: Option<&str>) -> Option<String> {
    let trimmed = name?.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
        return None;
    }
    // Canonicalize the two per-game sentinel values so hand-edited or legacy
    // configs with different casing still select the same native/default mode.
    if trimmed.eq_ignore_ascii_case(super::NATIVE) {
        return Some(super::NATIVE.to_owned());
    }
    if trimmed.eq_ignore_ascii_case(super::DEFAULT_PROTON) {
        return Some(super::DEFAULT_PROTON.to_owned());
    }
    Some(trimmed.to_owned())
}

/// Steam / Armada Control compatibility-tool aliases, including the legacy
/// `proton11_arm64` spelling and numeric Steam app IDs for Valve's Proton apps.
fn canonical_tool_alias(name: &str) -> Option<&'static str> {
    let lower = name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "proton11_arm64" | "proton_11_arm64" | "proton-11-arm64" | "proton_11-arm64" => Some("proton_11-arm64"),
        "proton_experimental_arm64"
        | "proton_experimental-arm64"
        | "proton-experimental-arm64"
        | "protonexperimental_arm64" => Some("proton-experimental-arm64"),
        // Never collapse x86 keys onto ARM64; only explicit aliases/ids map.
        "1493710" => Some("proton_experimental"),
        "4427310" => Some("proton-experimental-arm64"),
        "4628710" => Some("proton_11"),
        "4628740" => Some("proton_11-arm64"),
        _ => None,
    }
}

/// Whether a saved per-game compatibility tool name refers to `candidate`.
/// Matches case-insensitively and across legacy/Steam aliases, but never
/// collapses x86 Proton keys onto ARM64 tools.
pub fn tool_name_matches(saved: &str, candidate: &str) -> bool {
    let saved = saved.trim();
    let candidate = candidate.trim();
    if saved.is_empty() || candidate.is_empty() {
        return false;
    }
    if saved.eq_ignore_ascii_case(candidate) {
        return true;
    }
    let canonical = |name: &str| {
        canonical_tool_alias(name)
            .map(str::to_owned)
            .unwrap_or_else(|| name.to_owned())
            .to_ascii_lowercase()
    };
    canonical(saved) == canonical(candidate)
}

/// Where a compatibility tool was discovered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompatToolOrigin {
    ValveProton,
    CustomCompatTool,
    WineCellar,
}

/// A discovered compatibility tool selectable per game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredTool {
    pub name: String,
    pub display: String,
    pub origin: CompatToolOrigin,
    pub arm64: bool,
}

/// Opaque, in-memory identity of an explicit picker row. The friendly label
/// and the saved key do not identify a particular registration.
#[derive(Clone, PartialEq, Eq)]
pub struct CompatToolRegistration {
    name: String,
    app_id: Option<AppId>,
    runtime_app: Option<AppId>,
    install_dir: PathBuf,
    command: PathBuf,
    arguments: Vec<String>,
}

impl CompatToolRegistration {
    /// Exact registered tool and Steam Linux Runtime IDs, never display-name guesses.
    pub fn dependency_app_ids(&self) -> [Option<AppId>; 2] {
        [self.app_id, self.runtime_app]
    }
}

/// Only the Properties picker requests this additional read-only dependency
/// check. Registry identity alone says nothing about the runtime entry point.
#[cfg(target_os = "linux")]
pub fn missing_properties_compat_runtime_entries(
    ids: impl IntoIterator<Item = AppId>,
) -> std::collections::HashSet<AppId> {
    use std::os::unix::fs::PermissionsExt;
    let root = local::find_steam_root();
    ids.into_iter().filter(|&id| id != 0).collect::<std::collections::HashSet<_>>()
        .into_iter().filter(|&id| {
            !root.as_deref().and_then(|root| local::compat::app_dir(root, id))
                .and_then(|dir| dir.join("_v2-entry-point").metadata().ok())
                .is_some_and(|entry| entry.is_file() && entry.permissions().mode() & 0o111 != 0)
        }).collect()
}

impl std::fmt::Debug for CompatToolRegistration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Snapshot diagnostics must not expose local paths or command arguments.
        f.debug_struct("CompatToolRegistration").finish_non_exhaustive()
    }
}

// Global Settings additionally witnesses the installed directory and command
// objects. A same-path remount/replacement with different filesystem identity
// is not the earlier registration. These values are only in-memory, never
// serialized as preferences or shown in UI/debug text.
#[derive(Clone, Copy, PartialEq, Eq)]
struct GlobalCompatFileIdentity {
    directory: (u64, u64),
    command: (u64, u64),
}

#[derive(Clone, PartialEq, Eq)]
pub struct GlobalCompatRegistration {
    registration: CompatToolRegistration,
    identity: Option<GlobalCompatFileIdentity>,
}
impl std::fmt::Debug for GlobalCompatRegistration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlobalCompatRegistration").finish_non_exhaustive()
    }
}

/// One actual discovery pass for the Settings global picker. Keep all registry
/// evidence, including unresolved/competing entries, rather than selecting
/// the first available alias or joining two separately sampled lists.
#[derive(Clone, Debug, Default)]
pub struct GlobalCompatCatalog {
    pub tools: Vec<DiscoveredTool>,
    registrations: Vec<GlobalCompatRegistration>,
}
impl GlobalCompatCatalog {
    pub fn eligible_registration(&self, name: &str, require_arm64: bool)
        -> Result<(&DiscoveredTool, &GlobalCompatRegistration), CompatToolEligibilityError>
    {
        use CompatToolEligibilityError::*;
        let tool = named_compat_tool_eligibility(&self.tools, name, require_arm64)?;
        let mut matches = self.registrations.iter()
            .filter(|entry| tool_name_matches(&tool.name, &entry.registration.name));
        let registered = matches.next().ok_or(NotInstalled)?;
        if matches.next().is_some() { return Err(Ambiguous); }
        // Alias resolution is allowed for the saved value, not to substitute
        // a different registration spelling after the user saw an exact row.
        if registered.registration.name != tool.name || registered.identity.is_none() {
            return Err(NotInstalled);
        }
        Ok((tool, registered))
    }

    /// The caller supplies the exact row and opaque registration originally
    /// presented. Neither a friendly label nor the saved name confers this
    /// identity. This is a preference admission, not authority to run a tool.
    pub fn confirm_registration(&self, shown: &DiscoveredTool,
        registration: &GlobalCompatRegistration, require_arm64: bool) -> Option<String>
    {
        let (live, current) = self.eligible_registration(&shown.name, require_arm64).ok()?;
        (live == shown && current == registration).then(|| live.name.clone())
    }
}

pub fn requires_compat_tool_registration(tool: Option<&str>) -> bool {
    tool.is_some_and(|name| !is_reserved_tool_name(name))
}

pub fn compat_tool_registration<'a>(
    registrations: &'a [CompatToolRegistration], tool: Option<&str>,
) -> Option<&'a CompatToolRegistration> {
    let name = tool?;
    let mut found = registrations.iter().filter(|registration| registration.name == name);
    let registration = found.next()?;
    found.next().is_none().then_some(registration)
}

/// Why a named compatibility choice is not actionable in this registry snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompatToolEligibilityError {
    InvalidName,
    NotInstalled,
    Ambiguous,
    IncompatibleArchitecture,
}

impl std::fmt::Display for CompatToolEligibilityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidName => "Invalid compatibility tool name.",
            Self::NotInstalled => "Compatibility tool is not installed.",
            Self::Ambiguous => "Compatibility tool registration is ambiguous.",
            Self::IncompatibleArchitecture => "Compatibility tool is not verified for ARM64.",
        })
    }
}

impl std::error::Error for CompatToolEligibilityError {}

/// Resolve an admitted named tool, never a mode sentinel or a display label.
/// Any competing registration under a documented alias is ambiguous, even
/// when one spelling matches exactly or only one candidate has ARM64 support.
pub fn named_compat_tool_eligibility<'a>(
    tools: &'a [DiscoveredTool],
    name: &str,
    prefer_arm64: bool,
) -> Result<&'a DiscoveredTool, CompatToolEligibilityError> {
    use CompatToolEligibilityError::*;
    if is_reserved_tool_name(name) || sanitize_tool_name(Some(name)).is_none() {
        return Err(InvalidName);
    }
    let mut matching = tools.iter().filter(|tool| {
        !is_reserved_tool_name(&tool.name)
            && sanitize_tool_name(Some(&tool.name)).is_some()
            && tool_name_matches(name, &tool.name)
    });
    let found = matching.next().ok_or(NotInstalled)?;
    if matching.next().is_some() {
        return Err(Ambiguous);
    }
    if prefer_arm64 && !found.arm64 {
        return Err(IncompatibleArchitecture);
    }
    Ok(found)
}

/// Resolved execution runtime for a game given its files, saved config, and installed tools.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffectiveRuntime {
    NativeArm64,
    LinuxViaFex { is_64bit: bool },
    LinuxScript,
    WindowsViaProton {
        tool_name: String,
        tool_display: String,
        is_64bit: Option<bool>,
    },
    Unavailable { reason: String },
}

/// Resolved status of `AURORA_ARM_GUEST_STEAMCLIENT` for a game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuestSteamclientState {
    /// Default safe state: per-game opt-in toggle is OFF.
    Off,
    /// Opt-in toggle is ON and an offline-verified 32/64-bit DLL pair is ready
    /// for a non-DRM, non-anti-cheat Windows Proton game.
    Active,
    /// Blocked because Steam DRM was detected (never bypasses DRM).
    BlockedDrm,
    /// Blocked because anti-cheat was detected (never bypasses anti-cheat).
    BlockedAntiCheat(String),
    /// Not applicable (native Linux or non-Windows x86/x64 runtime).
    NotApplicable,
    /// Opt-in toggle is ON, but no verified 32/64-bit guest DLL pair was found beside Aurora.
    MissingVerifiedPair,
}

impl GuestSteamclientState {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Active)
    }

    pub fn is_blocked(&self) -> bool {
        matches!(self, Self::BlockedDrm | Self::BlockedAntiCheat(_))
    }
}

/// Resolved status of per-game `PROTON_ENABLE_WAYLAND=1` opt-in for a game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtonWaylandState {
    /// Default safe state: per-game opt-in is OFF (Xwayland fallback intact).
    Off,
    /// Opt-in is ON and the resolved Proton build supports native Wayland
    /// (e.g. Proton 11 ARM64, Proton Experimental, Proton 10+, or Wine Cellar ARM64).
    Enabled,
    /// Opt-in is ON, but the selected Proton version may not support native Wayland;
    /// Xwayland fallback remains available.
    UnsupportedTool,
    /// Not applicable (native Linux build or unavailable runtime).
    NotApplicable,
}

impl ProtonWaylandState {
    pub fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }
}

/// Three-way per-game Proton display driver preference (`G05`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtonWaylandPreference {
    /// Keep the game's / Proton's own display routing untouched.
    #[default]
    GameDefault,
    /// Opt into Proton's native Wayland driver (`PROTON_ENABLE_WAYLAND=1`) when supported.
    PreferWayland,
    /// Explicitly route via Xwayland (`PROTON_ENABLE_WAYLAND=0`, `WINE_GRAPHICS_DRIVER=x11`).
    UseXwayland,
}

impl ProtonWaylandPreference {
    /// Map the persisted boolean opt-in flag (`prefer_wayland_proton`) onto a preference.
    pub fn from_opt_in(prefer_wayland: bool) -> Self {
        if prefer_wayland {
            Self::PreferWayland
        } else {
            Self::GameDefault
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn to_odin_choice(self) -> super::odin_display::Choice {
        match self {
            Self::PreferWayland => super::odin_display::Choice::PreferWayland,
            Self::UseXwayland => super::odin_display::Choice::Xwayland,
            Self::GameDefault => super::odin_display::Choice::Unchanged,
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn from_odin_choice(choice: super::odin_display::Choice) -> Self {
        match choice {
            super::odin_display::Choice::PreferWayland => Self::PreferWayland,
            super::odin_display::Choice::Xwayland => Self::UseXwayland,
            super::odin_display::Choice::Unchanged => Self::GameDefault,
        }
    }
}

/// Category of an ordinary local/environment launch fault that MUST NEVER
/// escalate to an official Steam handoff (`G02a`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OrdinaryLaunchFault {
    /// Selected per-game or global Proton / compatibility tool is missing,
    /// renamed, non-executable, or lacks a required Steam Linux Runtime.
    MissingCompatTool,
    /// Library drive / SD card (e.g. `/run/media/...`) is unmounted or
    /// inaccessible, or the game's `appmanifest_<id>.acf` is missing.
    UnmountedLibraryOrManifest,
    /// Game executable or working directory is missing or inaccessible.
    MissingExecutable,
    /// Proton prefix path is unavailable, read-only, or corrupted.
    UnavailablePrefix,
    /// Offline mode or network unavailability during an ordinary launch.
    OfflineUnavailable,
    /// Stale/legacy per-game compatibility preference or invalid custom wrapper/env.
    InvalidLaunchPreferenceOrOptions,
    /// External URL or non-DRM launch error.
    ExternalUrlOrNonDrmError,
}

/// Actionable launch-failure diagnostic enforcing `G02a`:
/// ordinary local/environment faults NEVER escalate to an official Steam handoff,
/// NEVER start `steam` or `steamhost`, and NEVER mutate Steam VDF configs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchFailureDiagnostic {
    pub fault: OrdinaryLaunchFault,
    pub message: String,
    pub recovery: String,
    /// Always `false` for ordinary local/environment faults (`G02a`).
    pub should_request_steam_handoff: bool,
    /// Always `false` for ordinary faults (must never start `steam` or `steamhost`).
    pub may_start_steam_or_host: bool,
    /// Always `false` (must never mutate user's Steam `config.vdf` / `localconfig.vdf`).
    pub mutates_steam_vdf: bool,
}

impl LaunchFailureDiagnostic {
    pub fn ordinary(
        fault: OrdinaryLaunchFault,
        message: impl Into<String>,
        recovery: impl Into<String>,
    ) -> Self {
        Self {
            fault,
            message: message.into(),
            recovery: recovery.into(),
            should_request_steam_handoff: false,
            may_start_steam_or_host: false,
            mutates_steam_vdf: false,
        }
    }

    /// Combine message and recovery guidance into a single player-facing string.
    pub fn full_message(&self) -> String {
        let msg = self.message.trim();
        let rec = self.recovery.trim();
        if rec.is_empty() || msg.contains(rec)
            || (self.fault == OrdinaryLaunchFault::MissingCompatTool
                && super::proton_preflight::missing_compat_tool_name(msg).is_some())
        {
            msg.to_owned()
        } else if msg.is_empty() {
            rec.to_owned()
        } else {
            format!("{msg} {rec}")
        }
    }
}

/// Parsed, validated per-game Launch Options (`env`, `wrapper`, `args`) produced
/// without modifying saved user settings or escalating to official Steam.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedPerGameLaunchOptions {
    pub env: Vec<(String, String)>,
    pub wrapper: Vec<String>,
    pub args: Vec<String>,
}

/// Complete per-game launch inputs for deterministic `G02a` / `G05` preflight and assembly.
pub struct PerGameLaunchRequest<'a> {
    pub app_id: AppId,
    pub install_dir: &'a Path,
    pub require_manifest: bool,
    pub offline: bool,
    pub launch_options: &'a str,
    pub extra_env: &'a BTreeMap<String, String>,
    pub wayland_preference: ProtonWaylandPreference,
    pub wayland_ctx: ProtonWaylandContext<'a>,
    pub resolve: ResolveInput<'a>,
    pub prefer_arm64: bool,
}

/// Resolved, isolated per-game launch specification (`G05`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PerGameLaunchSpec {
    pub app_id: AppId,
    pub effective: EffectiveRuntime,
    pub proton_tool_name: Option<String>,
    pub wrapper: Vec<String>,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub wayland_preference: ProtonWaylandPreference,
    pub guest_steamclient: GuestSteamclientState,
}

/// Complete runtime inspection result for UI display and preflight resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeResolution {
    pub binary: BinaryKind,
    pub effective: EffectiveRuntime,
    pub guest_steamclient: GuestSteamclientState,
    pub proton_wayland: ProtonWaylandState,
    pub selected_tool_valid: bool,
}

/// Session context governing whether `PROTON_ENABLE_WAYLAND=1` can be safely
/// emitted for a per-game opt-in without conflicting with Gamescope or Steam Input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProtonWaylandContext<'a> {
    /// Active Wayland display socket (`WAYLAND_DISPLAY`), if present.
    pub wayland_display: Option<&'a str>,
    /// True when launching under Gamescope (manages its own WSI/Xwayland pipeline).
    pub gamescope_active: bool,
    /// True when Steam Input requires Xwayland routing for this launch.
    pub steam_input_active: bool,
}

/// Inputs for pure [`resolve_runtime`].
pub struct ResolveInput<'a> {
    pub binary: BinaryKind,
    pub has_native_build: bool,
    pub has_windows_build: bool,
    pub config: &'a AppRuntimeConfig,
    pub global_proton: Option<&'a str>,
    pub discovered_tools: &'a [DiscoveredTool],
    pub steam_default_tool: Option<&'a str>,
    pub steam_forced_tool: bool,
    pub has_steam_drm: bool,
    pub anti_cheat: Option<&'a str>,
    pub verified_guest_pair_present: bool,
}

// ------------------------------------------------------------ binary detection

fn open_regular_readonly(path: &Path) -> std::io::Result<Option<std::fs::File>> {
    if !path.metadata()?.is_file() {
        return Ok(None);
    }
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)?
    };
    #[cfg(not(unix))]
    let file = std::fs::File::open(path)?;
    Ok(file.metadata()?.is_file().then_some(file))
}

/// Detect executable type from an open reader without executing or modifying it.
pub fn detect_binary_from_reader<R: Read + Seek>(mut reader: R) -> BinaryKind {
    let mut head = [0u8; 64];
    let mut n = 0usize;
    while n < head.len() {
        match reader.read(&mut head[n..]) {
            Ok(0) => break,
            Ok(got) => n += got,
            Err(_) => return BinaryKind::Unknown,
        }
    }
    if n >= 20 && &head[..4] == b"\x7fELF" {
        // ELF little-endian (`EI_DATA == 1`).
        if head[5] != 1 {
            return BinaryKind::Unknown;
        }
        let ei_class = head[4];
        let machine = u16::from_le_bytes([head[18], head[19]]);
        return match (ei_class, machine) {
            (2, 183) => BinaryKind::NativeArm64,
            (2, 62) => BinaryKind::LinuxX86_64ViaFex,
            (1, 3) => BinaryKind::LinuxX86ViaFex,
            _ => BinaryKind::Unknown,
        };
    }
    if n >= 2 && &head[..2] == b"#!" {
        return BinaryKind::LinuxScript;
    }
    if n >= 64 && &head[..2] == b"MZ" {
        let pe_offset = u32::from_le_bytes([head[60], head[61], head[62], head[63]]) as u64;
        if !(64..=16 * 1024 * 1024).contains(&pe_offset) {
            return BinaryKind::Unknown;
        }
        if reader.seek(SeekFrom::Start(pe_offset)).is_err() {
            return BinaryKind::Unknown;
        }
        let mut pe_hdr = [0u8; 6];
        if reader.read_exact(&mut pe_hdr).is_err() || &pe_hdr[..4] != b"PE\0\0" {
            return BinaryKind::Unknown;
        }
        let machine = u16::from_le_bytes([pe_hdr[4], pe_hdr[5]]);
        return match machine {
            0x8664 => BinaryKind::WindowsX64ViaProtonFex,
            0x014c => BinaryKind::WindowsX86ViaProtonFex,
            0xaa64 => BinaryKind::WindowsArm64ViaProton,
            _ => BinaryKind::Unknown,
        };
    }
    BinaryKind::Unknown
}

/// Detect executable type from a file path on disk (read-only, non-blocking).
pub fn detect_binary(path: &Path) -> BinaryKind {
    match open_regular_readonly(path) {
        Ok(Some(file)) => detect_binary_from_reader(file),
        _ => BinaryKind::Unknown,
    }
}

const SCRIPT_INSPECT_MAX_BYTES: u64 = 8 * 1024;
const MAX_SCRIPT_CANDIDATES: usize = 64;
const MAX_DIR_SCAN_ENTRIES: usize = 128;
const LINUX_WRAPPER_SCAN_SUBDIRS: [&str; 5] = ["bin", "bin64", "x86_64", "aarch64", "linux64"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ArchConsensus {
    Empty,
    Single(BinaryKind),
    Ambiguous,
}

impl ArchConsensus {
    fn record(&mut self, kind: BinaryKind) {
        *self = match (*self, kind) {
            (Self::Empty, k) => Self::Single(k),
            (Self::Single(prev), k) if prev == k => Self::Single(prev),
            _ => Self::Ambiguous,
        };
    }
}

fn open_regular_readonly_nofollow(path: &Path) -> std::io::Result<Option<std::fs::File>> {
    let lmeta = std::fs::symlink_metadata(path)?;
    if lmeta.file_type().is_symlink() || !lmeta.file_type().is_file() {
        return Ok(None);
    }
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)?
    };
    #[cfg(not(unix))]
    let file = std::fs::File::open(path)?;
    Ok(file.metadata()?.is_file().then_some(file))
}

fn detect_linux_elf64_arch_nofollow(path: &Path) -> Option<BinaryKind> {
    let mut file = open_regular_readonly_nofollow(path).ok()??;
    let mut head = [0u8; 20];
    let mut n = 0usize;
    while n < head.len() {
        match file.read(&mut head[n..]) {
            Ok(0) => break,
            Ok(got) => n += got,
            Err(_) => return None,
        }
    }
    if n < 20 || &head[..4] != b"\x7fELF" {
        return None;
    }
    // ELF64 (`EI_CLASS == 2`), little-endian (`EI_DATA == 1`).
    if head[4] != 2 || head[5] != 1 {
        return None;
    }
    let e_type = u16::from_le_bytes([head[16], head[17]]);
    // Accept ET_EXEC (2) and ET_DYN (3, PIE executables and shared objects).
    if e_type != 2 && e_type != 3 {
        return None;
    }
    let machine = u16::from_le_bytes([head[18], head[19]]);
    match machine {
        183 => Some(BinaryKind::NativeArm64),
        62 => Some(BinaryKind::LinuxX86_64ViaFex),
        _ => None,
    }
}

fn resolve_contained_no_symlink(install_dir: &Path, rel: &str) -> Option<PathBuf> {
    let candidate = super::safe_install_rel(install_dir, rel)?;
    let rel_tail = candidate.strip_prefix(install_dir).ok()?;
    let mut cur = install_dir.to_path_buf();
    for comp in rel_tail.components() {
        cur.push(comp);
        let lmeta = std::fs::symlink_metadata(&cur).ok()?;
        if lmeta.file_type().is_symlink() {
            return None;
        }
    }
    Some(candidate)
}

fn tokenize_shell_line(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;
    let mut paren_depth = 0usize;
    let mut sub_double = false;

    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                cur.push(c);
            }
            continue;
        }
        if in_double {
            if paren_depth > 0 {
                if c == '"' {
                    sub_double = !sub_double;
                    cur.push(c);
                } else if !sub_double && c == ')' {
                    paren_depth -= 1;
                    cur.push(c);
                } else if !sub_double && c == '$' && chars.peek() == Some(&'(') {
                    paren_depth += 1;
                    cur.push(c);
                    if let Some(open) = chars.next() {
                        cur.push(open);
                    }
                } else {
                    cur.push(c);
                }
            } else if c == '"' {
                in_double = false;
            } else if c == '$' && chars.peek() == Some(&'(') {
                paren_depth += 1;
                cur.push(c);
                if let Some(open) = chars.next() {
                    cur.push(open);
                }
            } else {
                cur.push(c);
            }
            continue;
        }
        if paren_depth > 0 {
            if c == '"' {
                sub_double = !sub_double;
                cur.push(c);
            } else if !sub_double && c == ')' {
                paren_depth -= 1;
                cur.push(c);
            } else if !sub_double && c == '$' && chars.peek() == Some(&'(') {
                paren_depth += 1;
                cur.push(c);
                if let Some(open) = chars.next() {
                    cur.push(open);
                }
            } else {
                cur.push(c);
            }
            continue;
        }
        match c {
            '#' => break,
            '\'' => in_single = true,
            '"' => in_double = true,
            '$' if chars.peek() == Some(&'(') => {
                paren_depth += 1;
                cur.push(c);
                if let Some(open) = chars.next() {
                    cur.push(open);
                }
            }
            c if c.is_ascii_whitespace() || matches!(c, ';' | '&' | '|') => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn extract_script_rel_candidate(token: &str) -> Option<&str> {
    let token = token.trim();
    if token.is_empty() || token.starts_with('-') {
        return None;
    }
    let rel = if let Some(rest) = token.strip_prefix("$(") {
        let close = rest.rfind(')')?;
        rest[close + 1..].strip_prefix('/')?
    } else if let Some(rest) = token.strip_prefix("${") {
        let close = rest.find('}')?;
        rest[close + 1..].strip_prefix('/')?
    } else if let Some(rest) = token.strip_prefix('`') {
        let close = rest.find('`')?;
        rest[close + 1..].strip_prefix('/')?
    } else if let Some(rest) = token.strip_prefix('$') {
        let slash = rest.find('/')?;
        let var = &rest[..slash];
        if var.is_empty() || !var.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return None;
        }
        &rest[slash + 1..]
    } else {
        if let Some(eq) = token.find('=') {
            let slash = token.find('/').unwrap_or(usize::MAX);
            if eq < slash {
                return None;
            }
        }
        token
    };
    if rel.is_empty() || rel.contains('$') || rel.contains('`') {
        return None;
    }
    Some(rel)
}

fn script_parent_rel(exe: &Path, install_dir: &Path) -> Option<String> {
    let parent = exe.parent()?;
    let rel = parent.strip_prefix(install_dir).ok()?;
    let mut parts = Vec::new();
    for comp in rel.components() {
        let std::path::Component::Normal(seg) = comp else {
            return None;
        };
        parts.push(seg.to_str()?);
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn inspect_script_targets(exe: &Path, install_dir: &Path) -> ArchConsensus {
    let Ok(Some(file)) = open_regular_readonly_nofollow(exe) else {
        return ArchConsensus::Empty;
    };
    let mut buf = Vec::new();
    if file.take(SCRIPT_INSPECT_MAX_BYTES).read_to_end(&mut buf).is_err() {
        return ArchConsensus::Empty;
    }
    let text = String::from_utf8_lossy(&buf);
    let parent_rel = script_parent_rel(exe, install_dir);
    let mut consensus = ArchConsensus::Empty;
    let mut checked = 0usize;

    'lines: for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        for token in tokenize_shell_line(trimmed) {
            let Some(rel) = extract_script_rel_candidate(&token) else {
                continue;
            };
            checked += 1;
            if checked > MAX_SCRIPT_CANDIDATES {
                break 'lines;
            }
            let mut resolved = Vec::new();
            if let Some(sub) = parent_rel.as_deref() {
                let joined = format!("{sub}/{rel}");
                if let Some(p) = resolve_contained_no_symlink(install_dir, &joined) {
                    resolved.push(p);
                }
            }
            if let Some(p) = resolve_contained_no_symlink(install_dir, rel) {
                if !resolved.contains(&p) {
                    resolved.push(p);
                }
            }
            for candidate in resolved {
                if candidate == exe {
                    continue;
                }
                if let Some(kind) = detect_linux_elf64_arch_nofollow(&candidate) {
                    consensus.record(kind);
                    if consensus == ArchConsensus::Ambiguous {
                        return ArchConsensus::Ambiguous;
                    }
                }
            }
        }
    }
    consensus
}

fn is_shared_library_name(name: &str) -> bool {
    name.ends_with(".so") || name.contains(".so.")
}

fn scan_install_dir_elf64(exe: &Path, install_dir: &Path) -> ArchConsensus {
    let Ok(root_meta) = std::fs::symlink_metadata(install_dir) else {
        return ArchConsensus::Empty;
    };
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return ArchConsensus::Empty;
    }
    let mut dirs = vec![install_dir.to_path_buf()];
    if let Some(sub) = script_parent_rel(exe, install_dir) {
        if let Some(p) = resolve_contained_no_symlink(install_dir, &sub) {
            if p.is_dir() && !dirs.contains(&p) {
                dirs.push(p);
            }
        }
    }
    for subdir in LINUX_WRAPPER_SCAN_SUBDIRS {
        if let Some(p) = resolve_contained_no_symlink(install_dir, subdir) {
            if p.is_dir() && !dirs.contains(&p) {
                dirs.push(p);
            }
        }
    }
    let mut consensus = ArchConsensus::Empty;
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.take(MAX_DIR_SCAN_ENTRIES).flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() || !ft.is_file() {
                continue;
            }
            let path = entry.path();
            if path == exe {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name != "libsteam_api.so" && is_shared_library_name(&name) {
                continue;
            }
            if let Some(kind) = detect_linux_elf64_arch_nofollow(&path) {
                consensus.record(kind);
                if consensus == ArchConsensus::Ambiguous {
                    return ArchConsensus::Ambiguous;
                }
            }
        }
    }
    consensus
}

/// Resolve the Linux guest ELF64 architecture for `exe` inside `install_dir`
/// without executing anything. When `exe` is a shell script wrapper (e.g. `*.sh`
/// or `#!` shebang), performs a bounded read-only inspection (at most 8 KiB of
/// script text plus a bounded 1-level scan of `install_dir` and common binary
/// subdirs, rejecting `..` traversal and symlinks via `O_NOFOLLOW`). Returns
/// `BinaryKind::NativeArm64` or `BinaryKind::LinuxX86_64ViaFex` only when all
/// discovered ELF64s unanimously agree; otherwise fails closed and returns the
/// original `detect_binary(exe)` classification.
pub fn resolve_linux_binary_kind(exe: &Path, install_dir: &Path) -> BinaryKind {
    let initial = detect_binary(exe);
    let is_shell_wrapper = initial == BinaryKind::LinuxScript
        || (initial == BinaryKind::Unknown
            && exe.extension().is_some_and(|e| e.eq_ignore_ascii_case("sh")));
    if !is_shell_wrapper {
        return initial;
    }
    match inspect_script_targets(exe, install_dir) {
        ArchConsensus::Single(kind) => return kind,
        ArchConsensus::Ambiguous => return initial,
        ArchConsensus::Empty => {}
    }
    match scan_install_dir_elf64(exe, install_dir) {
        ArchConsensus::Single(kind) => kind,
        ArchConsensus::Empty | ArchConsensus::Ambiguous => initial,
    }
}

fn is_windows_ext(opt: &LaunchOption) -> bool {
    let lower = opt.executable.to_ascii_lowercase();
    lower.ends_with(".exe") || lower.ends_with(".bat") || lower.ends_with(".cmd")
}

/// Select the installed Linux and Windows launch executables for `app` in `install_dir`.
pub fn launch_candidates(app: &OwnedApp, install_dir: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
    let branch = local::manage::installed_branch_for(app.app_id, install_dir);
    let mut native_opts = Vec::new();
    let mut windows_opts = Vec::new();
    for opt in app.launch.iter().filter(|o| o.matches_branch(&branch)) {
        if !opt.os_list.is_empty() {
            if opt.os_list.split(',').any(|s| s.trim().eq_ignore_ascii_case("linux")) {
                native_opts.push(opt);
            }
            if opt.os_list.split(',').any(|s| s.trim().eq_ignore_ascii_case("windows")) {
                windows_opts.push(opt);
            }
            continue;
        }
        let kind = super::safe_install_rel(install_dir, &opt.executable)
            .filter(|p| p.is_file())
            .map(|p| detect_binary(&p));
        match kind {
            Some(k) if k.is_linux() => native_opts.push(opt),
            Some(k) if k.is_windows() => windows_opts.push(opt),
            _ if is_windows_ext(opt) => windows_opts.push(opt),
            _ => native_opts.push(opt),
        }
    }
    let resolve_file = |opts: Vec<&LaunchOption>| {
        super::select_launch_option(opts, install_dir, &branch)
            .and_then(|o| super::safe_install_rel(install_dir, &o.executable))
            .filter(|p| p.is_file())
    };
    (resolve_file(native_opts), resolve_file(windows_opts))
}

/// Detect the active binary type for an installed game given its saved compatibility tool.
pub fn detect_game_binary(
    app: Option<&OwnedApp>,
    install_dir: &Path,
    selected_tool: Option<&str>,
    steam_forced: bool,
) -> (BinaryKind, bool, bool, Option<PathBuf>) {
    let Some(app) = app else {
        return (BinaryKind::Unknown, false, false, None);
    };
    let (native_exe, windows_exe) = launch_candidates(app, install_dir);
    let has_native = native_exe.is_some();
    let has_windows = windows_exe.is_some();
    let choice = sanitize_tool_name(selected_tool);
    let prefer_windows = match choice.as_deref() {
        Some(super::NATIVE) => false,
        Some(_) => true,
        None => !has_native || (steam_forced && has_windows),
    };
    let chosen_exe = if prefer_windows {
        windows_exe.or(native_exe)
    } else {
        native_exe.or(windows_exe)
    };
    let binary = chosen_exe.as_deref().map(detect_binary).unwrap_or(BinaryKind::Unknown);
    (binary, has_native, has_windows, chosen_exe)
}

// ------------------------------------------------------------ per-app persistence

static CACHE: Mutex<BTreeMap<AppId, AppRuntimeConfig>> = Mutex::new(BTreeMap::new());

fn cache_lock() -> std::sync::MutexGuard<'static, BTreeMap<AppId, AppRuntimeConfig>> {
    CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Path to Aurora's local per-app runtime config file under `base_dir`.
pub fn config_path_in(base_dir: &Path, app_id: AppId) -> PathBuf {
    base_dir.join("app-config").join(format!("{app_id}.json"))
}

// The config root is caller-selected. Its app-config child must not redirect
// reads, overwrites, or default-reset deletions into a different directory.
fn validate_app_config_path(path: &Path) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    let parent = path.parent().ok_or_else(|| Error::from(ErrorKind::InvalidInput))?;
    for (entry, directory) in [(parent, true), (path, false)] {
        match std::fs::symlink_metadata(entry) {
            Ok(m) => {
                #[cfg(windows)]
                let link = {
                    use std::os::windows::fs::MetadataExt;
                    m.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT (includes junctions)
                };
                #[cfg(not(windows))]
                let link = m.file_type().is_symlink();
                if link || (if directory { !m.is_dir() } else { !m.is_file() }) {
                    return Err(Error::new(ErrorKind::InvalidInput, "invalid per-app config path"));
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// The existing UI selects one driver for Proton/FEX; a caller may also save
/// separate routes. None inherits the legacy per-title selection. Direct scanout
/// is intent only, never evidence of a hardware state or an output-power command.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PerGameDisplayPreferences {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proton_driver: Option<ProtonWaylandPreference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fex_driver: Option<ProtonWaylandPreference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scaling: Option<crate::perf_profile::ScalingMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer_direct_scanout: Option<bool>,
}

impl PerGameDisplayPreferences {
    fn is_default(&self) -> bool { *self == Self::default() }
}

// A flat envelope keeps v1 JSON and all pre-existing AppRuntimeConfig literals valid.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct RuntimeFile {
    #[serde(flatten)]
    runtime: AppRuntimeConfig,
    // Independent of compat_tool; a legacy full AppRuntimeConfig save must preserve it.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "read_wine_field")]
    wine_version: Option<String>,
    #[serde(default, skip_serializing_if = "PerGameDisplayPreferences::is_default", deserialize_with = "read_display_field")]
    display: PerGameDisplayPreferences,
}

fn read_wine_field<'de, D: serde::Deserializer<'de>>(reader: D) -> Result<Option<String>, D::Error> {
    use serde_json::Value;
    Ok(match <Value as serde::Deserialize>::deserialize(reader)? {
        Value::Null => None,
        Value::String(value) => Some(value),
        // Malformed explicit preferences are not permission to run unconstrained.
        _ => Some(String::new()),
    })
}

fn read_display_field<'de, D: serde::Deserializer<'de>>(reader: D) -> Result<PerGameDisplayPreferences, D::Error> {
    let value = <serde_json::Value as serde::Deserialize>::deserialize(reader)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

static FILE_UPDATE: Mutex<()> = Mutex::new(());
static DISPLAY_CACHE: Mutex<BTreeMap<AppId, PerGameDisplayPreferences>> = Mutex::new(BTreeMap::new());

fn read_runtime_file(path: &Path) -> std::io::Result<RuntimeFile> { read_runtime_file_inner(path, false) }

fn read_runtime_file_inner(path: &Path, strict: bool) -> std::io::Result<RuntimeFile> {
    use std::io::{Error, ErrorKind};
    validate_app_config_path(path)?;
    let file = match open_regular_readonly_nofollow(path) {
        Ok(Some(file)) => file,
        Ok(None) => return Err(Error::from(ErrorKind::InvalidInput)),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(RuntimeFile::default()),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return if strict { Err(ErrorKind::InvalidData.into()) } else { Ok(RuntimeFile::default()) };
    }
    let payload = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    let mut file: RuntimeFile = match serde_json::from_slice(payload) {
        Ok(file) => file,
        Err(_) if strict => return Err(ErrorKind::InvalidData.into()),
        Err(_) => RuntimeFile::default(),
    };
    file.runtime = file.runtime.sanitized();
    Ok(file)
}

/// Read both halves from one snapshot; malformed/oversized JSON fails closed for this app.
pub fn load_runtime_display_from(base_dir: &Path, app_id: AppId) -> (AppRuntimeConfig, PerGameDisplayPreferences) {
    if app_id == 0 || crate::store::qa_play_active() { return Default::default(); }
    let file = read_runtime_file(&config_path_in(base_dir, app_id)).unwrap_or_default();
    (file.runtime, file.display)
}

pub fn load_from(base_dir: &Path, app_id: AppId) -> AppRuntimeConfig {
    load_runtime_display_from(base_dir, app_id).0
}

// Serialize read/modify/replace transactions so legacy resolution/tool writes
// cannot clobber a concurrent driver/display update (and vice versa).
fn update_file(base_dir: &Path, app_id: AppId, apply: impl FnOnce(&mut RuntimeFile)) -> std::io::Result<RuntimeFile> {
    update_file_checked(base_dir, app_id, |file| { apply(file); Ok(()) })
}

fn update_file_checked(base_dir: &Path, app_id: AppId, apply: impl FnOnce(&mut RuntimeFile) -> std::io::Result<()>) -> std::io::Result<RuntimeFile> {
    use std::io::{Error, ErrorKind};
    // Even an explicit-base save/reset must not become an alternate disk
    // route while the private parent owns this process.
    if crate::store::qa_play_active() { return Err(ErrorKind::PermissionDenied.into()); }
    if app_id == 0 { return Err(Error::new(ErrorKind::InvalidInput, "invalid per-app config id")); }
    let _guard = FILE_UPDATE.lock().unwrap_or_else(|e| e.into_inner());
    let path = config_path_in(base_dir, app_id);
    // Every writer preserves part of the current envelope, even a full
    // runtime/display save (which preserves Wine). Only a missing file may
    // start as defaults; never edit or delete a corrupt/oversized snapshot.
    let mut file = read_runtime_file_inner(&path, true)?;
    apply(&mut file)?;
    file.runtime = file.runtime.sanitized();
    if file.runtime.is_default() && file.display.is_default() && file.wine_version.is_none() {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    } else {
        let bytes = serde_json::to_vec_pretty(&file).map_err(|e| Error::new(ErrorKind::InvalidData, e))?;
        crate::store::write_private(&path, &bytes)?;
    }
    Ok(file)
}

/// Atomic full-snapshot save for one app, including driver, resolution, scaling and scanout intent.
pub fn save_runtime_display_to(base_dir: &Path, app_id: AppId, cfg: &AppRuntimeConfig, display: PerGameDisplayPreferences) -> std::io::Result<()> {
    update_file(base_dir, app_id, |file| { file.runtime = cfg.clone(); file.display = display; }).map(|_| ())
}

/// Backwards-compatible runtime-only save: preserves this title's display choices.
pub fn save_to(base_dir: &Path, app_id: AppId, cfg: &AppRuntimeConfig) -> std::io::Result<()> {
    update_file(base_dir, app_id, |file| file.runtime = cfg.clone()).map(|_| ())
}

// ------------------------------------------------------------ P09b.06/.08 pre-update backup, migration & rollback

/// Schema version for [`LaunchConfigBackup`] pre-update snapshot manifests.
pub const BACKUP_SCHEMA_VERSION: u32 = 1;
const MAX_BACKUP_APPS: usize = 512;
const MAX_BACKUP_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_BACKUP_LABEL_CHARS: usize = 128;

fn sha256_digest(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let pad_len = (64 - ((data.len() + 9) % 64)) % 64;
    let mut msg = Vec::with_capacity(data.len() + 1 + pad_len + 8);
    msg.extend_from_slice(data);
    msg.push(0x80);
    msg.resize(msg.len() + pad_len, 0);
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for block in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = [0u8; 32];
    for (i, word) in h.into_iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = sha256_digest(data);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn validate_backup_file_path(path: &Path) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    let parent = path.parent().ok_or_else(|| Error::from(ErrorKind::InvalidInput))?;
    for (entry, directory) in [(parent, true), (path, false)] {
        match std::fs::symlink_metadata(entry) {
            Ok(m) => {
                if is_symlink_or_reparse(&m) || (if directory { !m.is_dir() } else { !m.is_file() }) {
                    return Err(Error::new(ErrorKind::InvalidInput, "invalid backup file path"));
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn valid_backup_label(label: &str) -> bool {
    let trimmed = label.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= MAX_BACKUP_LABEL_CHARS
        && !label.chars().any(char::is_control)
}

fn read_raw_app_config_bytes(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::{Error, ErrorKind};
    validate_app_config_path(path)?;
    let file = match open_regular_readonly_nofollow(path) {
        Ok(Some(file)) => file,
        Ok(None) => return Err(Error::new(ErrorKind::InvalidInput, "invalid per-app config path")),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(Error::new(ErrorKind::InvalidData, "per-app config exceeds size limit"));
    }
    Ok(Some(bytes))
}

/// Byte-exact pre-update snapshot entry for a single per-app launch config
/// (`app-config/<app_id>.json`), capturing both presence and raw bytes so
/// rollback can restore exact bytes or remove newly created files.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AppConfigBackupEntry {
    pub app_id: AppId,
    /// `Some(bytes)` when `app-config/<app_id>.json` existed before migration;
    /// `None` when no file existed (default state).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_bytes: Option<Vec<u8>>,
    /// SHA-256 hex digest of `raw_bytes` when present, or empty string when absent.
    pub sha256: String,
}

/// Verifiable, isolated pre-update backup and rollback bundle for Aurora's
/// per-app launch configs (`app-config/<app_id>.json`), supporting safe plugin
/// migration (`P09b.06`) and exact byte-for-byte rollback (`P09b.08`) without
/// mutating neighbor apps or Steam VDF files.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LaunchConfigBackup {
    pub schema: u32,
    pub label: String,
    pub entries: Vec<AppConfigBackupEntry>,
    pub manifest_sha256: String,
}

impl LaunchConfigBackup {
    fn compute_manifest_sha256(schema: u32, label: &str, entries: &[AppConfigBackupEntry]) -> String {
        let mut buf = Vec::with_capacity(64 + label.len() + entries.len() * 80);
        buf.extend_from_slice(b"aurora-launch-config-backup-v");
        buf.extend_from_slice(&schema.to_le_bytes());
        buf.push(0);
        buf.extend_from_slice(label.as_bytes());
        buf.push(0);
        for entry in entries {
            buf.extend_from_slice(&entry.app_id.to_le_bytes());
            buf.push(u8::from(entry.raw_bytes.is_some()));
            buf.extend_from_slice(entry.sha256.as_bytes());
            buf.push(0);
        }
        sha256_hex(&buf)
    }

    /// Capture an isolated, byte-exact snapshot of the specified `app_ids`
    /// under `base_dir/app-config/` without modifying any files.
    pub fn capture_apps(
        base_dir: &Path,
        label: &str,
        app_ids: &[AppId],
    ) -> std::io::Result<Self> {
        use std::io::{Error, ErrorKind};
        if !valid_backup_label(label) {
            return Err(Error::new(ErrorKind::InvalidInput, "invalid backup label"));
        }
        let mut unique_ids: Vec<AppId> = Vec::with_capacity(app_ids.len());
        for &id in app_ids {
            if id == 0 {
                return Err(Error::new(ErrorKind::InvalidInput, "invalid per-app config id"));
            }
            unique_ids.push(id);
        }
        unique_ids.sort_unstable();
        unique_ids.dedup();
        if unique_ids.len() > MAX_BACKUP_APPS {
            return Err(Error::new(ErrorKind::InvalidInput, "too many apps in launch config backup"));
        }

        let _guard = FILE_UPDATE.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries = Vec::with_capacity(unique_ids.len());
        for app_id in unique_ids {
            let path = config_path_in(base_dir, app_id);
            let raw_bytes = read_raw_app_config_bytes(&path)?;
            let sha256 = raw_bytes
                .as_deref()
                .map(sha256_hex)
                .unwrap_or_default();
            entries.push(AppConfigBackupEntry {
                app_id,
                raw_bytes,
                sha256,
            });
        }
        let label = label.trim().to_owned();
        let manifest_sha256 = Self::compute_manifest_sha256(BACKUP_SCHEMA_VERSION, &label, &entries);
        Ok(Self {
            schema: BACKUP_SCHEMA_VERSION,
            label,
            entries,
            manifest_sha256,
        })
    }

    /// Capture a bounded snapshot of all `<app_id>.json` configs currently
    /// present under `base_dir/app-config/` (empty if the directory is absent).
    pub fn capture_all(base_dir: &Path, label: &str) -> std::io::Result<Self> {
        use std::io::{Error, ErrorKind};
        if !valid_backup_label(label) {
            return Err(Error::new(ErrorKind::InvalidInput, "invalid backup label"));
        }
        let dir = base_dir.join("app-config");
        let ids = match std::fs::symlink_metadata(&dir) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                    return Err(Error::new(ErrorKind::InvalidInput, "invalid app-config directory"));
                }
                let mut found = Vec::new();
                for entry in std::fs::read_dir(&dir)? {
                    let entry = entry?;
                    let name = entry.file_name();
                    let Some(stem) = name.to_str().and_then(|s| s.strip_suffix(".json")) else {
                        continue;
                    };
                    let Ok(id) = stem.parse::<AppId>() else {
                        continue;
                    };
                    if id != 0 {
                        found.push(id);
                        if found.len() > MAX_BACKUP_APPS {
                            return Err(Error::new(
                                ErrorKind::InvalidInput,
                                "app-config directory exceeds backup cap",
                            ));
                        }
                    }
                }
                found
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        Self::capture_apps(base_dir, label, &ids)
    }

    /// Verify schema, bounds, ordering, per-entry SHA-256, and overall manifest
    /// SHA-256. Fails closed on any tampering, truncation, or corruption.
    pub fn verify_integrity(&self) -> std::io::Result<()> {
        use std::io::{Error, ErrorKind};
        if self.schema != BACKUP_SCHEMA_VERSION || !valid_backup_label(&self.label) {
            return Err(Error::new(ErrorKind::InvalidData, "invalid launch config backup header"));
        }
        if self.entries.len() > MAX_BACKUP_APPS {
            return Err(Error::new(ErrorKind::InvalidData, "launch config backup exceeds entry cap"));
        }
        let mut prev_id = 0u32;
        for entry in &self.entries {
            if entry.app_id == 0 || entry.app_id <= prev_id {
                return Err(Error::new(ErrorKind::InvalidData, "duplicate or unsorted backup app_id"));
            }
            prev_id = entry.app_id;
            match entry.raw_bytes.as_deref() {
                Some(bytes) => {
                    if bytes.len() as u64 > MAX_CONFIG_BYTES || sha256_hex(bytes) != entry.sha256 {
                        return Err(Error::new(ErrorKind::InvalidData, "corrupt launch config backup entry"));
                    }
                }
                None => {
                    if !entry.sha256.is_empty() {
                        return Err(Error::new(ErrorKind::InvalidData, "corrupt absent backup entry"));
                    }
                }
            }
        }
        let expected = Self::compute_manifest_sha256(self.schema, &self.label, &self.entries);
        if self.manifest_sha256 != expected {
            return Err(Error::new(ErrorKind::InvalidData, "launch config backup manifest mismatch"));
        }
        Ok(())
    }

    /// Atomically persist this verified backup manifest to `backup_path`
    /// (private `0600` permissions on Unix, symlink-safe).
    pub fn save_to_file(&self, backup_path: &Path) -> std::io::Result<()> {
        use std::io::{Error, ErrorKind};
        self.verify_integrity()?;
        validate_backup_file_path(backup_path)?;
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|e| Error::new(ErrorKind::InvalidData, e))?;
        if bytes.len() as u64 > MAX_BACKUP_FILE_BYTES {
            return Err(Error::new(ErrorKind::InvalidData, "backup manifest exceeds size limit"));
        }
        crate::store::write_private(backup_path, &bytes)
    }

    /// Load and cryptographically verify a backup manifest from `backup_path`
    /// (rejects symlinks/reparse points, oversized files, and tampered manifests).
    pub fn load_from_file(backup_path: &Path) -> std::io::Result<Self> {
        use std::io::{Error, ErrorKind};
        validate_backup_file_path(backup_path)?;
        let file = open_regular_readonly_nofollow(backup_path)?
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "invalid backup file path"))?;
        let mut bytes = Vec::new();
        file.take(MAX_BACKUP_FILE_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BACKUP_FILE_BYTES {
            return Err(Error::new(ErrorKind::InvalidData, "backup manifest exceeds size limit"));
        }
        let payload = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
        let backup: Self = serde_json::from_slice(payload)
            .map_err(|e| Error::new(ErrorKind::InvalidData, e))?;
        backup.verify_integrity()?;
        Ok(backup)
    }

    /// Restore every captured AppID under `base_dir/app-config/` to its exact
    /// pre-update bytes (or remove files that did not exist before the update),
    /// leaving all unrelated neighbor AppIDs and Steam VDFs untouched.
    pub fn rollback_to(&self, base_dir: &Path) -> std::io::Result<usize> {
        use std::io::ErrorKind;
        self.verify_integrity()?;
        let _guard = FILE_UPDATE.lock().unwrap_or_else(|e| e.into_inner());
        // Pre-validate every target path before mutating a single file.
        for entry in &self.entries {
            validate_app_config_path(&config_path_in(base_dir, entry.app_id))?;
        }
        for entry in &self.entries {
            let path = config_path_in(base_dir, entry.app_id);
            match entry.raw_bytes.as_deref() {
                Some(bytes) => {
                    crate::store::write_private(&path, bytes)?;
                }
                None => match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                },
            }
        }
        Ok(self.entries.len())
    }

    /// Independently verify that every captured AppID under `base_dir/app-config/`
    /// matches its exact backed-up presence and SHA-256 bytes.
    pub fn verify_matches(&self, base_dir: &Path) -> std::io::Result<bool> {
        self.verify_integrity()?;
        let _guard = FILE_UPDATE.lock().unwrap_or_else(|e| e.into_inner());
        for entry in &self.entries {
            let current = read_raw_app_config_bytes(&config_path_in(base_dir, entry.app_id))?;
            if current.as_deref() != entry.raw_bytes.as_deref() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Run a fallible per-app launch config migration inside an isolated
    /// backup/rollback fence (`P09b.06` / `P09b.08`). If `migrate` fails, every
    /// captured AppID is automatically rolled back to its exact pre-update bytes.
    pub fn migrate_with_rollback<T, E>(
        base_dir: &Path,
        label: &str,
        app_ids: &[AppId],
        migrate: impl FnOnce(&Path) -> Result<T, E>,
    ) -> Result<(T, Self), LaunchConfigMigrationError<E>> {
        let backup = Self::capture_apps(base_dir, label, app_ids)
            .map_err(LaunchConfigMigrationError::Backup)?;
        match migrate(base_dir) {
            Ok(value) => Ok((value, backup)),
            Err(migration_error) => {
                let rollback_error = backup.rollback_to(base_dir).err();
                Err(LaunchConfigMigrationError::MigrationFailed {
                    error: migration_error,
                    rollback_error,
                })
            }
        }
    }
}

/// Failure outcome from [`LaunchConfigBackup::migrate_with_rollback`],
/// distinguishing pre-update backup refusal from a rolled-back migration error.
#[derive(Debug)]
pub enum LaunchConfigMigrationError<E> {
    /// Capturing the pre-update backup failed before migration started.
    Backup(std::io::Error),
    /// Migration returned `Err(error)`; `rollback_error` is `None` when the
    /// automatic byte-for-byte rollback succeeded.
    MigrationFailed {
        error: E,
        rollback_error: Option<std::io::Error>,
    },
}

// The only persistence in private Play is this generation's parent-side
// snapshot. Neither legacy app.ron overrides nor disk caches seed it.
fn private_snapshot(app_id: AppId) -> std::io::Result<RuntimeFile> {
    let runtime = crate::store::qa_play_runtime(app_id)?;
    let file = runtime.lock().map_err(|_| std::io::ErrorKind::PermissionDenied)?;
    Ok(file.clone())
}

/// Bind a Wine Cellar readback to the already admitted AppID and the private
/// parent's exact runtime snapshot. In this process the scope is a OnceLock;
/// its address is an opaque identity, never a path or an exported credential.
pub(crate) struct PrivateCompatReadback {
    app_id: AppId,
    runtime: &'static Mutex<RuntimeFile>,
}

impl PrivateCompatReadback {
    pub(crate) fn bind(app_id: AppId) -> std::io::Result<Self> {
        let runtime = crate::store::qa_play_runtime(app_id)?;
        Ok(Self { app_id, runtime })
    }

    pub(crate) fn read(&self) -> std::io::Result<Option<String>> {
        read_bound_private_compat(self.runtime, || crate::store::qa_play_runtime(self.app_id))
    }
}

// Validate both before reading and after releasing the lock. A missing,
// replaced or retired generation is an error, NOT an explicit tool reset.
// In particular, neither get()'s default fallback nor the global pin may be
// consulted when this private snapshot is no longer valid.
fn read_bound_private_compat<'a>(
    expected: &'a Mutex<RuntimeFile>,
    current: impl Fn() -> std::io::Result<&'a Mutex<RuntimeFile>>,
) -> std::io::Result<Option<String>> {
    let require_same = || {
        if std::ptr::eq(current()?, expected) {
            Ok(())
        } else {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        }
    };
    require_same()?;
    let tool = expected.lock().map_err(|_| std::io::ErrorKind::PermissionDenied)?
        .runtime.compat_tool.clone();
    require_same()?;
    Ok(tool)
}

#[test]
fn w124_bound_private_compat_read_requires_same_live_generation() {
    use std::cell::Cell;
    use std::io::ErrorKind;
    let original = Mutex::new(RuntimeFile::default());
    let replacement = Mutex::new(RuntimeFile::default());
    assert_eq!(read_bound_private_compat(&original, || Ok(&original)).unwrap(), None);
    original.lock().unwrap().runtime.compat_tool = Some("fixture".into());
    assert_eq!(
        read_bound_private_compat(&original, || Ok(&original)).unwrap().as_deref(),
        Some("fixture")
    );
    replacement.lock().unwrap().runtime.compat_tool = Some("fixture".into());
    assert!(read_bound_private_compat(&original, || Ok(&replacement)).is_err());
    let passes = Cell::new(0);
    assert!(read_bound_private_compat(&original, || {
        let pass = passes.get();
        passes.set(pass + 1);
        if pass == 0 { Ok(&original) } else { Err(ErrorKind::PermissionDenied.into()) }
    }).is_err());
    assert_eq!(passes.get(), 2);
    original.lock().unwrap().runtime.compat_tool = None;
    assert_eq!(read_bound_private_compat(&original, || Ok(&original)).unwrap(), None);
    assert!(read_bound_private_compat(&original, || Err(ErrorKind::PermissionDenied.into())).is_err());
}

#[cfg(test)]
fn update_private(
    runtime: &Mutex<RuntimeFile>,
    edit: impl FnOnce(&mut RuntimeFile),
    revalidate: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<RuntimeFile> {
    update_private_checked(runtime, |file| {
        edit(file);
        Ok(())
    }, revalidate)
}

fn update_private_checked(
    runtime: &Mutex<RuntimeFile>,
    edit: impl FnOnce(&mut RuntimeFile) -> std::io::Result<()>,
    revalidate: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<RuntimeFile> {
    let mut guard = runtime.lock().map_err(|_| std::io::ErrorKind::PermissionDenied)?;
    let mut next = guard.clone();
    edit(&mut next)?;
    next.runtime = next.runtime.sanitized();
    // An editor can run caller code. Never publish a partial edit, including
    // when the directory or seed was replaced during that callback.
    revalidate()?;
    *guard = next.clone();
    Ok(next)
}

#[test]
fn w121_private_parent_edits_are_atomic_and_reset_preserves_display() {
    use std::io::{Error, ErrorKind};
    let runtime = Mutex::new(RuntimeFile::default());
    let first = update_private(&runtime, |file| {
        file.runtime.compat_tool = Some("  GE-Proton11-7-aarch64  ".into());
        file.display.prefer_direct_scanout = Some(false);
    }, || Ok(())).unwrap();
    assert_eq!(first.runtime.compat_tool.as_deref(), Some("GE-Proton11-7-aarch64"));
    let failed = update_private(&runtime, |file| *file = Default::default(),
        || Err(Error::from(ErrorKind::PermissionDenied)));
    assert!(failed.is_err());
    let prior = runtime.lock().unwrap().clone();
    assert_eq!(prior.runtime, first.runtime);
    assert_eq!(prior.display, first.display);
    let reset = update_private(&runtime, |file| file.runtime.compat_tool = None, || Ok(())).unwrap();
    assert!(reset.runtime.is_default());
    assert_eq!(reset.display, first.display);
}

fn edit_private(app_id: AppId, edit: impl FnOnce(&mut RuntimeFile)) -> std::io::Result<RuntimeFile> {
    edit_private_checked(app_id, |file| {
        edit(file);
        Ok(())
    })
}

fn edit_private_checked(
    app_id: AppId,
    edit: impl FnOnce(&mut RuntimeFile) -> std::io::Result<()>,
) -> std::io::Result<RuntimeFile> {
    let runtime = crate::store::qa_play_runtime(app_id)?;
    let file = update_private_checked(runtime, edit, || crate::store::qa_play_runtime(app_id).map(|_| ()))?;
    *super::MODE_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    crate::preferences_changed();
    Ok(file)
}

pub fn display_preferences(app_id: AppId) -> PerGameDisplayPreferences {
    if crate::store::qa_play_active() {
        return private_snapshot(app_id).unwrap_or_default().display;
    }
    if app_id == 0 { return Default::default(); }
    let mut cache = DISPLAY_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    *cache.entry(app_id).or_insert_with(|| load_runtime_display_from(&crate::store::config_dir(), app_id).1)
}

fn edit_display_file(
    base_dir: &Path,
    app_id: AppId,
    cache: &mut BTreeMap<AppId, PerGameDisplayPreferences>,
    edit: impl FnOnce(&mut PerGameDisplayPreferences),
) -> std::io::Result<()> {
    let file = update_file(base_dir, app_id, |file| edit(&mut file.display))?;
    cache.insert(app_id, file.display);
    Ok(())
}

/// Publish a successful *durable* edit to subsequent game-page/launch reads. No power effects.
pub fn edit_display_preferences(app_id: AppId, edit: impl FnOnce(&mut PerGameDisplayPreferences)) -> std::io::Result<()> {
    if crate::store::qa_play_active() {
        return edit_private(app_id, |file| edit(&mut file.display)).map(|_| ());
    }
    let mut cache = DISPLAY_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    edit_display_file(&crate::store::config_dir(), app_id, &mut cache, edit)?;
    drop(cache);
    crate::preferences_changed();
    Ok(())
}

/// Read the cached (or lazily loaded) per-app runtime config from Aurora's config directory.
pub fn get(app_id: AppId) -> AppRuntimeConfig {
    if crate::store::qa_play_active() {
        return private_snapshot(app_id).unwrap_or_default().runtime;
    }
    if app_id == 0 {
        return AppRuntimeConfig::default();
    }
    if let Some(cached) = cache_lock().get(&app_id).cloned() {
        return cached;
    }
    let mut loaded = load_from(&crate::store::config_dir(), app_id);
    if loaded.compat_tool.is_none() {
        loaded.compat_tool = sanitize_tool_name(super::app_proton_in_memory(app_id).as_deref());
    }
    let mut guard = cache_lock();
    guard.entry(app_id).or_insert_with(|| loaded).clone()
}

/// Return the persisted compatibility tool from Aurora's per-app config if present.
pub(super) fn saved_compat_tool(app_id: AppId) -> Option<String> {
    if crate::store::qa_play_active() {
        return get(app_id).compat_tool;
    }
    if app_id == 0 {
        return None;
    }
    if let Some(cached) = cache_lock().get(&app_id) {
        return cached.compat_tool.clone();
    }
    let loaded = load_from(&crate::store::config_dir(), app_id);
    let tool = loaded.compat_tool.clone();
    cache_lock().insert(app_id, loaded);
    tool
}

/// Keep the in-memory cache aligned when legacy callers update `set_app_proton`.
pub(super) fn sync_cached_compat_tool(app_id: AppId, tool: Option<String>) {
    if app_id == 0 {
        return;
    }
    let sanitized = sanitize_tool_name(tool.as_deref());
    let mut cache = cache_lock();
    if let Some(entry) = cache.get_mut(&app_id) {
        entry.compat_tool = sanitized;
    } else {
        let mut loaded = load_from(&crate::store::config_dir(), app_id);
        loaded.compat_tool = sanitized;
        cache.insert(app_id, loaded);
    }
}

/// Save a complete per-app runtime config under Aurora's local per-app config
/// and synchronize Aurora's in-memory launch state. Never touches Steam's config.
pub fn save(app_id: AppId, cfg: AppRuntimeConfig) -> std::io::Result<AppRuntimeConfig> {
    edit_live_runtime(app_id, |file| file.runtime = cfg)
}

// Keep the cache publication in the same ordering as the durable write. A
// field-specific setter edits the latest snapshot instead of replacing a stale copy.
fn edit_live_runtime(app_id: AppId, edit: impl FnOnce(&mut RuntimeFile)) -> std::io::Result<AppRuntimeConfig> {
    edit_live_runtime_checked(app_id, |file| {
        edit(file);
        Ok(())
    })
}

fn edit_live_runtime_checked(
    app_id: AppId,
    edit: impl FnOnce(&mut RuntimeFile) -> std::io::Result<()>,
) -> std::io::Result<AppRuntimeConfig> {
    if crate::store::qa_play_active() {
        return edit_private_checked(app_id, edit).map(|file| file.runtime);
    }
    let mut display_cache = DISPLAY_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let file = update_file_checked(&crate::store::config_dir(), app_id, |file| {
        if file.runtime.compat_tool.is_none() {
            file.runtime.compat_tool = sanitize_tool_name(super::app_proton_in_memory(app_id).as_deref());
        }
        edit(file)
    })?;
    display_cache.insert(app_id, file.display);
    publish_saved(app_id, &file.runtime);
    Ok(file.runtime)
}

fn publish_saved(app_id: AppId, normalized: &AppRuntimeConfig) {
    cache_lock().insert(app_id, normalized.clone());
    super::set_app_proton(app_id, normalized.compat_tool.clone());
    *super::MODE_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    crate::preferences_changed();
}

/// Display/consent state for the native per-game Wine picker. This is not a
/// Proton selection; an existing explicit, registered ARM64 carrier is required.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WineVersionSnapshot {
    pub current: Option<String>,
    pub available: Vec<String>,
    pub host: Option<String>,
    app: AppId,
    generation: Option<usize>,
    artifact: Option<super::wine_version::Artifact>,
}

fn wine_scope(app: AppId) -> std::io::Result<Option<&'static Mutex<RuntimeFile>>> {
    if app == 0 { return Err(std::io::ErrorKind::InvalidInput.into()); }
    if crate::store::qa_play_active() { crate::store::qa_play_runtime(app).map(Some) } else { Ok(None) }
}

fn wine_snapshot_from(app: AppId, file: &RuntimeFile, generation: Option<usize>) -> WineVersionSnapshot {
    let host = if generation.is_some() { file.runtime.compat_tool.clone() } else {
        super::app_proton_in_memory(app).or_else(|| file.runtime.compat_tool.clone())
    }.filter(|name| !is_reserved_tool_name(name));
    let artifact = host.as_deref().and_then(super::wine_version::for_registered_host);
    let available = artifact.iter().map(|a| a.version.clone()).collect();
    WineVersionSnapshot { app, generation, current: file.wine_version.clone(), host, available, artifact }
}

pub fn wine_version_snapshot(app: AppId) -> std::io::Result<WineVersionSnapshot> {
    let scope = wine_scope(app)?;
    let generation = scope.map(|r| r as *const _ as usize);
    let file = match scope {
        Some(runtime) => runtime.lock().map_err(|_| std::io::ErrorKind::PermissionDenied)?.clone(),
        None => read_runtime_file_inner(&config_path_in(&crate::store::config_dir_for_read(), app), true)?,
    };
    let snapshot = wine_snapshot_from(app, &file, generation);
    if wine_scope(app)?.map(|r| r as *const _ as usize) != generation {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    Ok(snapshot)
}

pub fn set_wine_version_constraint(app: AppId, expected: &WineVersionSnapshot, version: Option<&str>)
    -> std::io::Result<WineVersionSnapshot>
{
    use std::io::{Error, ErrorKind};
    let scope = wine_scope(app)?;
    let generation = scope.map(|r| r as *const _ as usize);
    if expected.app != app || expected.generation != generation { return Err(ErrorKind::PermissionDenied.into()); }
    let edit = |file: &mut RuntimeFile| -> std::io::Result<()> {
        let current = wine_snapshot_from(app, file, generation);
        if &current != expected { return Err(Error::new(ErrorKind::InvalidData, "Wine selection changed; refresh.")); }
        if version.is_some_and(|v| !current.available.iter().any(|actual| actual == v)) {
            return Err(Error::new(ErrorKind::InvalidInput, "Wine version is not verified for this Proton."));
        }
        if wine_scope(app)?.map(|r| r as *const _ as usize) != generation { return Err(ErrorKind::PermissionDenied.into()); }
        file.wine_version = version.map(str::to_owned);
        Ok(())
    };
    if let Some(runtime) = scope {
        let mut file = runtime.lock().map_err(|_| ErrorKind::PermissionDenied)?;
        edit(&mut file)?;
    } else {
        update_file_checked(&crate::store::config_dir(), app, edit)?;
    }
    *super::MODE_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    crate::preferences_changed();
    let saved = wine_version_snapshot(app)?;
    if saved.generation != generation || saved.host != expected.host || saved.current.as_deref() != version
        || (version.is_some() && saved.artifact != expected.artifact) {
        return Err(Error::new(ErrorKind::InvalidData, "Could not verify Wine selection readback."));
    }
    Ok(saved)
}

// Don't resolve or open any tool on the normal, unset path.
pub(super) fn required_wine_version(app: AppId) -> std::io::Result<Option<String>> {
    if app == 0 { return Ok(None); }
    if let Some(runtime) = wine_scope(app)? {
        return Ok(runtime.lock().map_err(|_| std::io::ErrorKind::PermissionDenied)?.wine_version.clone());
    }
    Ok(read_runtime_file_inner(&config_path_in(&crate::store::config_dir_for_read(), app), true)?.wine_version)
}

/// Update only the per-game preference. A named ARM64 choice must still be
/// admitted by a fresh registry, even when the caller already previewed it.
pub fn set_compat_tool(app_id: AppId, tool: Option<String>) -> std::io::Result<AppRuntimeConfig> {
    write_compat_tool(app_id, None, tool.as_deref())
}

/// Commit the presented row only while its prior per-app preference still
/// agrees. The expected value is the exact stored key, not a display label.
pub fn set_compat_tool_if_current(
    app_id: AppId,
    expected: Option<&str>,
    tool: Option<&str>,
) -> std::io::Result<AppRuntimeConfig> {
    write_compat_tool(app_id, Some(expected), tool)
}

/// Commit a Properties picker row only while the saved preference, explicit
/// registration and game scope still agree inside the checked runtime edit.
pub fn set_compat_tool_if_current_with_registration(
    app_id: AppId,
    expected: Option<&str>,
    tool: Option<&str>,
    registration: Option<&CompatToolRegistration>,
    scope_is_current: impl FnOnce() -> bool,
) -> std::io::Result<AppRuntimeConfig> {
    const NEED_ARM64: bool = cfg!(all(target_os = "linux", target_arch = "aarch64"));
    edit_live_runtime_checked(app_id, |file| {
        apply_witnessed_compat_tool_choice(
            &mut file.runtime.compat_tool, expected, tool, registration, NEED_ARM64,
            || local::find_steam_root().as_deref().map(discover_tool_registry_at).unwrap_or_default(),
            scope_is_current,
        )
    })
}

fn apply_witnessed_compat_tool_choice(
    current: &mut Option<String>,
    expected: Option<&str>,
    tool: Option<&str>,
    registration: Option<&CompatToolRegistration>,
    require_arm64: bool,
    fresh_registry: impl FnOnce() -> (Vec<DiscoveredTool>, Vec<CompatToolRegistration>),
    scope_is_current: impl FnOnce() -> bool,
) -> std::io::Result<()> {
    if current.as_deref() != expected {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput, "The saved compatibility choice changed.",
        ));
    }
    let tools = if let Some(name) = tool.filter(|name| !is_reserved_tool_name(name)) {
        let (tools, registrations) = fresh_registry();
        let eligible = named_compat_tool_eligibility(&tools, name, require_arm64)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidInput, err))?;
        if eligible.name != name || registration.is_none()
            || compat_tool_registration(&registrations, Some(name)) != registration
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput, "The selected compatibility tool registration changed.",
            ));
        }
        tools
    } else {
        Vec::new()
    };
    // Recheck installation after the registry read and before modification.
    if !scope_is_current() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput, "The game installation changed.",
        ));
    }
    apply_compat_tool_choice(current, Some(expected), tool, require_arm64, || tools)
}

fn admitted_compat_preference(
    tool: Option<&str>,
    tools: &[DiscoveredTool],
    require_arm64: bool,
) -> Result<Option<String>, CompatToolEligibilityError> {
    let Some(raw) = tool else { return Ok(None) };
    let name = sanitize_tool_name(Some(raw)).ok_or(CompatToolEligibilityError::InvalidName)?;
    if !require_arm64 || is_reserved_tool_name(&name) {
        return Ok(Some(name));
    }
    named_compat_tool_eligibility(tools, &name, true).map(|found| Some(found.name.clone()))
}

fn write_compat_tool(
    app_id: AppId,
    expected: Option<Option<&str>>,
    tool: Option<&str>,
) -> std::io::Result<AppRuntimeConfig> {
    const NEED_ARM64: bool = cfg!(all(target_os = "linux", target_arch = "aarch64"));
    edit_live_runtime_checked(app_id, |file| {
        apply_compat_tool_choice(&mut file.runtime.compat_tool, expected, tool, NEED_ARM64, discovered_tools)
    })
}

fn apply_compat_tool_choice(
    current: &mut Option<String>,
    expected: Option<Option<&str>>,
    tool: Option<&str>,
    require_arm64: bool,
    fresh_registry: impl FnOnce() -> Vec<DiscoveredTool>,
) -> std::io::Result<()> {
    if expected.is_some_and(|expected| current.as_deref() != expected) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "The saved compatibility choice changed.",
        ));
    }
    // Sentinel choices do not consult a registry or global default. A named
    // row must be admitted before mutating either disk or private QA state.
    let tools = if require_arm64 && tool.is_some_and(|name| !is_reserved_tool_name(name)) {
        fresh_registry()
    } else {
        Vec::new()
    };
    let admitted = admitted_compat_preference(tool, &tools, require_arm64)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidInput, err))?;
    if require_arm64 && expected.is_some()
        && tool.is_some_and(|name| !is_reserved_tool_name(name))
        && admitted.as_deref() != tool
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "The selected compatibility tool registration changed.",
        ));
    }
    *current = admitted;
    Ok(())
}

/// Update and persist only Aurora's local per-game resolution override.
/// Never touches Steam VDF files.
pub fn set_resolution_override(
    app_id: AppId,
    resolution: Option<String>,
) -> std::io::Result<AppRuntimeConfig> {
    edit_live_runtime(app_id, |file| file.runtime.resolution_override = sanitize_resolution_override(resolution.as_deref()))
}

/// Persist the panel choice independently, including when the resolution is automatic.
pub fn set_apply_resolution_to_internal(app_id: AppId, enabled: bool) -> std::io::Result<AppRuntimeConfig> {
    edit_live_runtime(app_id, |file| file.runtime.apply_resolution_to_internal = enabled)
}

#[test]
fn w181_resolution_scope_is_local_and_legacy_defaults_to_external() {
    let dir = tempfile::tempdir().unwrap();
    for mode in ["1600x900","1024x576","800x450","640x360","1280x720","1280x800",
        "1920x1080","2560x1440","3840x2160","Default","Native","1680x1050"] {
        let legacy: AppRuntimeConfig = serde_json::from_value(serde_json::json!({"resolution_override":mode})).unwrap();
        assert!(!legacy.apply_resolution_to_internal);
        assert_eq!(legacy.resolution_override.as_deref(),Some(mode));
        for internal in [false,true] {
            let configured = AppRuntimeConfig {apply_resolution_to_internal:internal,..legacy.clone()};
            save_to(dir.path(),42,&configured).unwrap();
            assert_eq!(load_from(dir.path(),42),configured);
            assert_eq!(load_from(dir.path(),7),AppRuntimeConfig::default());
        }
    }
    for invalid in [None,Some("640X360"),Some("640x0360"),Some("640x0"),
        Some("99999x1"),Some("640x360x1"),Some("640x360;bad")] {
        assert_eq!(sanitize_resolution_override(invalid),None);
    }
}

/// Reset only Aurora's local per-game compatibility tool override back to
/// automatic selection (`compat_tool = None`) inside `base_dir` while keeping
/// other local per-game flags intact. Strictly never touches Steam VDF files.
pub fn reset_compat_preference_in(base_dir: &Path, app_id: AppId) -> std::io::Result<AppRuntimeConfig> {
    update_file(base_dir, app_id, |file| file.runtime.compat_tool = None).map(|file| file.runtime)
}

/// Reset Aurora's local per-game compatibility tool override for `app_id` back
/// to automatic selection (`None`). Strictly zero writes to Steam VDF files.
pub fn reset_compat_preference(app_id: AppId) -> std::io::Result<AppRuntimeConfig> {
    set_compat_tool(app_id, None)
}

/// Update and persist only the per-game `AURORA_ARM_GUEST_STEAMCLIENT` opt-in toggle.
pub fn set_arm_guest_steamclient(app_id: AppId, enabled: bool) -> std::io::Result<AppRuntimeConfig> {
    edit_live_runtime(app_id, |file| file.runtime.arm_guest_steamclient = enabled)
}

/// Whether the user has explicitly opted this game into `AURORA_ARM_GUEST_STEAMCLIENT`.
/// Defaults to `false` (OFF).
pub fn arm_guest_steamclient_opted_in(app_id: AppId) -> bool {
    get(app_id).arm_guest_steamclient
}

/// Update and persist only the per-game Proton Wayland driver opt-in (`PROTON_ENABLE_WAYLAND=1`).
/// On Odin 3 ARM64, also synchronizes the per-title display preference so Xwayland fallback
/// remains immediately selectable. Never modifies Steam's global config.
pub fn set_prefer_wayland_proton(app_id: AppId, enabled: bool) -> std::io::Result<AppRuntimeConfig> {
    let mode = if enabled { ProtonWaylandPreference::PreferWayland } else { ProtonWaylandPreference::UseXwayland };
    // The legacy toggle and explicit driver are one transaction, not two files.
    let saved = edit_live_runtime(app_id, |file| {
        file.runtime.prefer_wayland_proton = enabled;
        file.display.proton_driver = Some(mode);
    })?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    super::odin_display::remember_driver(app_id, mode.to_odin_choice());
    Ok(saved)
}

/// Whether the user has explicitly opted this game into `PROTON_ENABLE_WAYLAND=1`.
/// Defaults to `false` (OFF).
pub fn prefer_wayland_proton_opted_in(app_id: AppId) -> bool {
    get(app_id).prefer_wayland_proton
}

// ------------------------------------------------------------ verified guest DLL pair

/// Validate a bounded PE prefix and total file size for a 32-bit or 64-bit guest DLL
/// (mirroring `tools/odin3-guest-pair.py` / `tools/odin3_client.py`).
pub fn validate_guest_pe_prefix(head: &[u8], total_len: u64, bits: u8) -> bool {
    if head.len() < 64 || &head[..2] != b"MZ" || total_len == 0 || total_len > MAX_GUEST_DLL {
        return false;
    }
    let offset = u32::from_le_bytes([head[60], head[61], head[62], head[63]]) as usize;
    let max_offset = head.len().min(65536).saturating_sub(26);
    if offset < 64 || offset > max_offset || &head[offset..offset + 4] != b"PE\0\0" {
        return false;
    }
    let machine = u16::from_le_bytes([head[offset + 4], head[offset + 5]]);
    let section_count = u16::from_le_bytes([head[offset + 6], head[offset + 7]]) as usize;
    let optional_size = u16::from_le_bytes([head[offset + 20], head[offset + 21]]) as usize;
    let characteristics = u16::from_le_bytes([head[offset + 22], head[offset + 23]]);
    let magic = u16::from_le_bytes([head[offset + 24], head[offset + 25]]);
    let (wanted_machine, wanted_magic, min_optional) = match bits {
        32 => (0x014cu16, 0x010bu16, 96usize),
        64 => (0x8664u16, 0x020bu16, 112usize),
        _ => return false,
    };
    if machine != wanted_machine || magic != wanted_magic || (characteristics & 0x2002) != 0x2002 {
        return false;
    }
    if !(1..=96).contains(&section_count) || optional_size < min_optional {
        return false;
    }
    let Some(table_start) = offset.checked_add(24).and_then(|v| v.checked_add(optional_size)) else {
        return false;
    };
    let Some(table_end) = section_count.checked_mul(40).and_then(|v| table_start.checked_add(v)) else {
        return false;
    };
    if table_end > head.len() {
        return false;
    }
    let mut executable = false;
    for pos in (table_start..table_end).step_by(40) {
        let size = u32::from_le_bytes([head[pos + 16], head[pos + 17], head[pos + 18], head[pos + 19]]) as u64;
        let start = u32::from_le_bytes([head[pos + 20], head[pos + 21], head[pos + 22], head[pos + 23]]) as u64;
        let flags = u32::from_le_bytes([head[pos + 36], head[pos + 37], head[pos + 38], head[pos + 39]]);
        if size > 0 {
            if (table_end as u64) > start {
                return false;
            }
            if start.checked_add(size).is_none_or(|end| end > total_len) {
                return false;
            }
            executable |= (flags & 0x2000_0000) != 0;
        }
    }
    executable
}

fn verify_guest_dll_file(path: &Path, bits: u8) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() == 0 || meta.len() > MAX_GUEST_DLL {
        return false;
    }
    let Ok(Some(mut file)) = open_regular_readonly(path) else {
        return false;
    };
    // Re-check the opened handle so a file truncated or swapped after the
    // path metadata check cannot be validated against stale sizes.
    let Ok(live) = file.metadata() else {
        return false;
    };
    if !live.is_file() || live.len() == 0 || live.len() > MAX_GUEST_DLL {
        return false;
    }
    let cap = (live.len() as usize).min(MAX_PE_HEAD);
    let mut head = vec![0u8; cap];
    let mut read = 0usize;
    while read < cap {
        match file.read(&mut head[read..]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(_) => return false,
        }
    }
    head.truncate(read);
    validate_guest_pe_prefix(&head, live.len(), bits)
}

/// Map a Linux executable [`BinaryKind`] to its Aurora guest `steamclient.so`
/// architecture directory name and required ELF64 `e_machine` constant
/// (`EM_AARCH64 = 183`, `EM_X86_64 = 62`).
pub fn linux_guest_elf_machine(binary: BinaryKind) -> Option<(&'static str, u16)> {
    match binary {
        BinaryKind::NativeArm64 => Some(("aarch64", 183)),
        BinaryKind::LinuxX86_64ViaFex => Some(("x86_64", 62)),
        _ => None,
    }
}

/// Validate a 64-byte ELF64 header and total file size for a Linux guest
/// `steamclient.so` shared library (`ET_DYN == 3`, `EM_AARCH64 == 183` or
/// `EM_X86_64 == 62`), mirroring `tools/odin3-bundle-check/policy.py`.
pub fn validate_linux_guest_elf_header(head: &[u8], total_len: u64, expected_machine: u16) -> bool {
    if !matches!(expected_machine, 62 | 183) {
        return false;
    }
    if head.len() < 64 || total_len < 64 || total_len > MAX_GUEST_DLL {
        return false;
    }
    if &head[..7] != b"\x7fELF\x02\x01\x01" {
        return false;
    }
    let e_type = u16::from_le_bytes([head[16], head[17]]);
    let e_machine = u16::from_le_bytes([head[18], head[19]]);
    let e_version = u32::from_le_bytes([head[20], head[21], head[22], head[23]]);
    if e_type != 3 || e_machine != expected_machine || e_version != 1 {
        return false;
    }
    let e_phoff = u64::from_le_bytes([
        head[32], head[33], head[34], head[35], head[36], head[37], head[38], head[39],
    ]);
    let e_ehsize = u16::from_le_bytes([head[52], head[53]]) as u64;
    let e_phentsize = u16::from_le_bytes([head[54], head[55]]) as u64;
    let e_phnum = u16::from_le_bytes([head[56], head[57]]) as u64;
    if e_ehsize != 64
        || e_phentsize != 56
        || e_phoff < e_ehsize
        || e_phnum == 0
        || e_phnum >= 65535
    {
        return false;
    }
    let Some(table_bytes) = e_phentsize.checked_mul(e_phnum) else {
        return false;
    };
    let Some(table_end) = e_phoff.checked_add(table_bytes) else {
        return false;
    };
    table_end <= total_len
}

/// Offline-verify a Linux guest `steamclient.so` file on disk (rejects symlinks,
/// non-regular files, wrong ELF64 `e_machine`, non-`ET_DYN`, and truncated tables).
pub fn verify_linux_guest_so_file(path: &Path, expected_machine: u16) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() < 64 || meta.len() > MAX_GUEST_DLL {
        return false;
    }
    let Ok(Some(mut file)) = open_regular_readonly(path) else {
        return false;
    };
    let Ok(live) = file.metadata() else {
        return false;
    };
    if !live.is_file() || live.len() < 64 || live.len() > MAX_GUEST_DLL {
        return false;
    }
    let mut head = [0u8; 64];
    if file.read_exact(&mut head).is_err() {
        return false;
    }
    validate_linux_guest_elf_header(&head, live.len(), expected_machine)
}

/// Locate and offline-verify the matching Linux guest `steamclient.so` under
/// `base_dir` for `binary` (`NativeArm64` -> `EM_AARCH64=183`,
/// `LinuxX86_64ViaFex` -> `EM_X86_64=62`).
pub fn verified_linux_guest_so_in(base_dir: &Path, binary: BinaryKind) -> Option<PathBuf> {
    let (arch, machine) = linux_guest_elf_machine(binary)?;
    let rel = match arch {
        "aarch64" => LINUX_GUEST_SO_AARCH64,
        "x86_64" => LINUX_GUEST_SO_X86_64,
        _ => return None,
    };
    let candidate = base_dir.join(rel);
    verify_linux_guest_so_file(&candidate, machine).then_some(candidate)
}

/// Locate and offline-verify the matching Linux guest `steamclient.so` shipped
/// beside the Aurora executable.
pub fn verified_linux_guest_so(binary: BinaryKind) -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    verified_linux_guest_so_in(&dir, binary)
}

/// Returns `true` when `value` explicitly disables the standalone ARM64 guest
/// steamclient bridge (`0`, `false`, `off`, or `no`, case-insensitive).
pub(crate) fn env_explicitly_disabled(value: Option<&std::ffi::OsStr>) -> bool {
    value
        .and_then(|v| v.to_str())
        .map(str::trim)
        .is_some_and(|v| {
            v == "0"
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("off")
                || v.eq_ignore_ascii_case("no")
        })
}

/// Returns `true` when either `AURORA_ARM_GUEST_STEAMCLIENT` or
/// `STEAMINRUST_PROTON_CLIENT` explicitly opts out of Aurora's guest
/// steamclient bridge.
pub(crate) fn arm_guest_env_opted_out_in(
    arm_guest_env: Option<&std::ffi::OsStr>,
    proton_client_env: Option<&std::ffi::OsStr>,
) -> bool {
    env_explicitly_disabled(arm_guest_env)
        || proton_client_env == Some(std::ffi::OsStr::new("0"))
}

pub(crate) fn arm_guest_env_opted_out() -> bool {
    arm_guest_env_opted_out_in(
        std::env::var_os(ENV_ARM_GUEST_STEAMCLIENT).as_deref(),
        std::env::var_os("STEAMINRUST_PROTON_CLIENT").as_deref(),
    )
}

/// Check `dir` for an offline-verified 32/64-bit guest DLL pair (`steamclient32.dll` + `steamclient64.dll`).
/// Rejects symlinks, missing partners, wrong PE bitness, non-DLLs, or truncated images.
pub fn verified_guest_pair_in(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let dll32 = dir.join(GUEST_DLL_NAMES[0]);
    let dll64 = dir.join(GUEST_DLL_NAMES[1]);
    if verify_guest_dll_file(&dll32, 32) && verify_guest_dll_file(&dll64, 64) {
        Some((dll32, dll64))
    } else {
        None
    }
}

/// Locate the verified 32/64-bit guest DLL pair shipped beside the Aurora executable.
pub fn verified_guest_pair() -> Option<(PathBuf, PathBuf)> {
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    verified_guest_pair_in(&dir)
}

pub(super) fn verified_arm_guest_dll_in(
    dir: &Path,
    app_id: AppId,
    is64: bool,
    arm_guest_env: Option<&std::ffi::OsStr>,
    proton_client_env: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    if app_id == 0 || arm_guest_env_opted_out_in(arm_guest_env, proton_client_env) {
        return None;
    }
    let (dll32, dll64) = verified_guest_pair_in(dir)?;
    Some(if is64 { dll64 } else { dll32 })
}

/// Return the verified guest DLL for `app_id` when both 32-bit and 64-bit
/// sibling guest DLLs pass PE verification and the environment has not
/// explicitly opted out (`AURORA_ARM_GUEST_STEAMCLIENT=0` / `STEAMINRUST_PROTON_CLIENT=0`).
pub fn verified_arm_guest_dll(app_id: AppId, is64: bool) -> Option<PathBuf> {
    let arm_guest_env = std::env::var_os(ENV_ARM_GUEST_STEAMCLIENT);
    let proton_client_env = std::env::var_os("STEAMINRUST_PROTON_CLIENT");
    if app_id == 0 || arm_guest_env_opted_out_in(arm_guest_env.as_deref(), proton_client_env.as_deref()) {
        return None;
    }
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    verified_arm_guest_dll_in(&dir, app_id, is64, arm_guest_env.as_deref(), proton_client_env.as_deref())
}

/// Launch-time gate for Aurora's standalone ARM64 guest steamclient bridge.
/// Enforces:
/// - NEVER bypasses Steam DRM,
/// - NEVER bypasses anti-cheat,
/// - Only applies to Windows x86/x64 executables running under Proton,
/// - Respects explicit env opt-out (`AURORA_ARM_GUEST_STEAMCLIENT=0` / `STEAMINRUST_PROTON_CLIENT=0`),
/// - Requires a valid offline-verified 32/64-bit DLL pair beside Aurora.
// The production selector checks the launch plan before resolving a guest;
// this helper exercises the individual gate decisions without a real launch.
#[cfg(test)]
pub(super) fn arm_guest_dll_for_launch(
    app_id: AppId,
    exe: &Path,
    uses_proton: bool,
    has_steam_drm: bool,
    has_anti_cheat: bool,
) -> Option<PathBuf> {
    if !uses_proton || has_steam_drm || has_anti_cheat {
        return None;
    }
    let is64 = detect_binary(exe).pe_is_64bit()?;
    verified_arm_guest_dll(app_id, is64)
}

// ------------------------------------------------------------ tool discovery & resolution

fn origin_rank(origin: CompatToolOrigin) -> u8 {
    match origin {
        CompatToolOrigin::ValveProton => 0,
        CompatToolOrigin::CustomCompatTool => 1,
        CompatToolOrigin::WineCellar => 2,
    }
}

fn is_reserved_tool_name(name: &str) -> bool {
    let name = name.trim();
    name.is_empty()
        || name.eq_ignore_ascii_case(super::NATIVE)
        || name.eq_ignore_ascii_case(super::DEFAULT_PROTON)
}

fn clean_discovered_display(display: &str, fallback: &str) -> String {
    let cleaned: String = display.chars().filter(|c| !c.is_control()).take(96).collect();
    if cleaned.trim().is_empty() {
        fallback.chars().filter(|c| !c.is_control()).take(96).collect()
    } else {
        cleaned
    }
}

/// Normalize and order the registry's records, without breaking ties by
/// discarding evidence of an ambiguous name.
fn order_discovered_tools(raw: impl IntoIterator<Item = DiscoveredTool>) -> Vec<DiscoveredTool> {
    let mut out = Vec::new();
    for mut tool in raw {
        let Some(name) = sanitize_tool_name(Some(&tool.name)) else { continue };
        if is_reserved_tool_name(&name) {
            continue;
        }
        tool.name = name;
        tool.display = clean_discovered_display(&tool.display, &tool.name);
        out.push(tool);
    }
    out.sort_by(|a, b| {
        origin_rank(a.origin)
            .cmp(&origin_rank(b.origin))
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.display.cmp(&b.display))
            .then_with(|| b.arm64.cmp(&a.arm64))
    });
    out
}

/// Discover installed Proton and Wine Cellar registrations and their architecture evidence.
pub fn discovered_tools() -> Vec<DiscoveredTool> {
    let Some(root) = local::find_steam_root() else {
        return Vec::new();
    };
    discovered_tools_at(&root)
}

fn is_arm64_compat_elf(header: &[u8; 64], file_len: u64) -> bool {
    if !header.starts_with(b"\x7fELF\x02\x01\x01")
        || !matches!(u16::from_le_bytes([header[16], header[17]]), 2 | 3)
        || u16::from_le_bytes([header[18], header[19]]) != 183
        || header[20..24] != 1u32.to_le_bytes()
        || u16::from_le_bytes([header[52], header[53]]) != 64
    {
        return false;
    }
    let phoff = u64::from_le_bytes(header[32..40].try_into().unwrap());
    let phentsize = u16::from_le_bytes([header[54], header[55]]);
    let phnum = u16::from_le_bytes([header[56], header[57]]);
    phoff >= 64 && phentsize == 56 && phnum > 0
        && phoff.checked_add(u64::from(phentsize) * u64::from(phnum)).is_some_and(|end| end <= file_len)
}

/// Return the verified machine of a regular, confined payload without
/// executing it. A #! wrapper is not itself proof of ARM64 support.
fn compat_payload_evidence(root: &Path, path: &Path) -> Option<(bool, bool)> {
    let path = path.canonicalize().ok()?;
    if !path.starts_with(root) { return None }
    let mut file = open_regular_readonly(&path).ok()??;
    let mut header = [0u8; 64];
    let complete = file.read_exact(&mut header).is_ok();
    Some((
        complete && is_arm64_compat_elf(&header, file.metadata().ok()?.len()),
        header.starts_with(b"#!"),
    ))
}

fn registered_compat_tool(tool: &local::compat::CompatTool) -> Option<CompatToolRegistration> {
    let name = sanitize_tool_name(Some(&tool.name))?;
    let install_dir = tool.dir.canonicalize().ok()?;
    let (command, arguments) = tool.commandline()?;
    let command = command.canonicalize().ok()?;
    if !command.starts_with(&install_dir) {
        return None;
    }
    Some(CompatToolRegistration {
        name, app_id: tool.app_id, runtime_app: tool.runtime_app, install_dir, command, arguments,
    })
}

fn registered_tool_has_arm64_payload(tool: &CompatToolRegistration) -> bool {
    // Never let a bundled helper or a misleading label relabel the known
    // x86 Valve builds. Other registrations need a native ELF witness.
    if matches!(tool.app_id, Some(1_493_710 | 4_628_710)) { return false }
    let root = &tool.install_dir;
    let command = &tool.command;
    let Some((arm64, script)) = compat_payload_evidence(root, command) else { return false };
    if arm64 {
        return true;
    }
    // The standard Proton launcher is a script. Check its conventional Wine
    // executable in the same install, not a directory/name/display hint.
    if !script || root.join("proton").canonicalize().ok().as_ref() != Some(command) {
        return false;
    }
    ["files/bin-arm64/wine", "files/bin/wine", "files/bin/wine64",
     "dist/bin/wine", "dist/bin/wine64"]
        .iter().any(|rel| compat_payload_evidence(root, &root.join(rel)).is_some_and(|(arm64, _)| arm64))
}

/// Resolve a fresh, explicit game pin for the native Odin session. A prior
/// picker row, a marketing label or the architecture of the outer Steam
/// Linux Runtime is not evidence for the tool in the current directory.
#[cfg(any(not(windows), test))]
pub(super) fn current_arm64_game_pin(
    name: &str,
    candidates: impl IntoIterator<Item = local::compat::CompatTool>,
) -> Option<local::compat::CompatTool> {
    let name = sanitize_tool_name(Some(name))?;
    if is_reserved_tool_name(&name) {
        return None;
    }
    let mut matching = candidates.into_iter().filter(|tool| tool_name_matches(&name, &tool.name));
    let tool = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    let registration = registered_compat_tool(&tool)?;
    registered_tool_has_arm64_payload(&registration).then_some(tool)
}

// Global Settings and the native Wine Cellar review share this extra file
// identity. Per-title selection retains its existing registration witness.
#[cfg(target_os = "linux")]
fn global_compat_file_identity(registration: &CompatToolRegistration) -> Option<GlobalCompatFileIdentity> {
    use std::os::unix::fs::MetadataExt;
    let directory = std::fs::symlink_metadata(&registration.install_dir).ok()?;
    let command = std::fs::symlink_metadata(&registration.command).ok()?;
    if !directory.is_dir() || !command.is_file() || directory.ino()==0 || command.ino()==0 {
        return None;
    }
    Some(GlobalCompatFileIdentity {
        directory:(directory.dev(),directory.ino()),command:(command.dev(),command.ino()),
    })
}

/// Selection receipts compare the exact UI row and filesystem registration.
/// This value stays with the native receipt, never inside page JSON or a grant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WineCellarRegistration {
    row: DiscoveredTool,
    registration: GlobalCompatRegistration,
}

impl GlobalCompatCatalog {
    pub fn wine_cellar_registration(&self, exact_name: &str) -> Option<WineCellarRegistration> {
        let (row, registration) = self.eligible_registration(exact_name, true).ok()?;
        (row.name == exact_name).then(|| WineCellarRegistration {
            row: row.clone(), registration: registration.clone(),
        })
    }
}

impl WineCellarRegistration {
    pub fn install_dir(&self) -> &Path { &self.registration.registration.install_dir }

    pub fn is_current(&self, name: &str, catalog: &GlobalCompatCatalog) -> bool {
        self.row.name == name
            && catalog.confirm_registration(&self.row, &self.registration, true).is_some()
    }
}

/// Read the same effective host root throughout the selection. A stale root
/// from a prior view or a caller-supplied alternate root is not authoritative.
pub fn wine_cellar_current_catalog(review_root: Option<&Path>) -> Option<GlobalCompatCatalog> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let root = review_root.filter(|p| p.is_absolute())?.canonicalize().ok()?;
        let effective = || local::find_steam_root()?.canonicalize().ok();
        if effective().as_ref() != Some(&root) || !root.join("steamapps").is_dir() {
            return None;
        }
        let candidates = local::compat::wine_cellar_registration_candidates(&root);
        let catalog = wine_cellar_catalog_from_candidates(candidates);
        (effective().as_ref() == Some(&root)).then_some(catalog)
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = review_root; None }
}

/// Classify only the supplied physical discoveries. This does not certify
/// their root for a write: the live writer always resolves it independently.
#[cfg(target_os = "linux")]
pub fn wine_cellar_catalog_from_candidates(candidates: Vec<local::compat::CompatTool>) -> GlobalCompatCatalog {
    let (tools, registrations) = registry_from_candidates(candidates);
    catalog_with_object_identity(tools, registrations)
}

#[cfg(target_os = "linux")]
pub fn discovered_global_compat_catalog() -> GlobalCompatCatalog {
    let Some(root)=local::find_steam_root() else{return GlobalCompatCatalog::default();};
    let (tools, registrations)=discover_tool_registry_at(&root);
    catalog_with_object_identity(tools, registrations)
}

/// Read-only catalogue from a caller's explicit discovery roots. This is not
/// write authority: Settings re-observes the live root and registration in
/// its original confirmation path. The isolated UI fixture uses this same
/// builder without reading any installed user or system tool directories.
#[cfg(target_os = "linux")]
pub fn global_compat_catalog_from_root(root: &Path, dirs: impl IntoIterator<Item = PathBuf>)
    -> GlobalCompatCatalog
{
    let (tools, registrations) = registry_from_candidates(local::compat::compat_registration_candidates_in(root, dirs));
    catalog_with_object_identity(tools, registrations)
}

#[cfg(target_os = "linux")]
fn catalog_with_object_identity(tools: Vec<DiscoveredTool>, registrations: Vec<CompatToolRegistration>)
    -> GlobalCompatCatalog
{
    let registrations=registrations.into_iter().map(|registration|{
        let identity=global_compat_file_identity(&registration);
        GlobalCompatRegistration { registration, identity }
    }).collect();
    GlobalCompatCatalog { tools, registrations }
}

fn discovered_tools_at(root: &Path) -> Vec<DiscoveredTool> {
    discover_tool_registry_at(root).0
}

fn discover_tool_registry_at(root: &Path) -> (Vec<DiscoveredTool>, Vec<CompatToolRegistration>) {
    // A first-by-name inventory can hide a second physical install from
    // Settings and Properties while Wine Cellar correctly rejects that name.
    #[cfg(target_os = "linux")]
    let candidates = local::compat::compat_registration_candidates(root);
    #[cfg(not(target_os = "linux"))]
    let candidates = local::compat::compat_tools(root);
    registry_from_candidates(candidates)
}

/// Desktop dev-dependency fixture for the per-game painter. Both functions
/// exercise the ordinary client path but receive only caller-owned synthetic
/// candidates/state. No installation discovery, global scope or file writer.
#[cfg(feature = "desktop-chat-roster-test")]
#[doc(hidden)]
pub mod inline_picker_fixture {
    use super::*;

    pub fn catalog(candidates: Vec<local::compat::CompatTool>)
        -> (Vec<DiscoveredTool>, Vec<CompatToolRegistration>)
    {
        registry_from_candidates(candidates)
    }

    pub fn compare_and_set(current: &mut Option<String>, expected: Option<&str>,
        key: Option<&str>, registration: Option<&CompatToolRegistration>,
        live: &GameRuntimeSnapshot, needs_arm64: bool, scope_current: bool) -> std::io::Result<()> {
        apply_witnessed_compat_tool_choice(current, expected, key, registration, needs_arm64,
            || (live.tools.clone(), live.tool_registrations.clone()), || scope_current)
    }
}

fn registry_from_candidates(candidates: Vec<local::compat::CompatTool>)
    -> (Vec<DiscoveredTool>, Vec<CompatToolRegistration>)
{
    let mut raw = Vec::new();
    let mut registrations = Vec::new();
    for tool in candidates {
        if is_reserved_tool_name(&tool.name) {
            continue;
        }
        let origin = if tool.app_id.is_some() {
            CompatToolOrigin::ValveProton
        } else if tool.is_wine_cellar() {
            CompatToolOrigin::WineCellar
        } else {
            CompatToolOrigin::CustomCompatTool
        };
        let registration = registered_compat_tool(&tool);
        let arm64 = registration.as_ref().is_some_and(registered_tool_has_arm64_payload);
        registrations.extend(registration);
        raw.push(DiscoveredTool {
            name: tool.name,
            display: tool.display,
            origin,
            arm64,
        });
    }
    (order_discovered_tools(raw), registrations)
}

fn find_discovered<'a>(tools: &'a [DiscoveredTool], name: &str) -> Option<&'a DiscoveredTool> {
    named_compat_tool_eligibility(tools, name, false).ok()
}

fn tool_rank(t: &DiscoveredTool, prefer_arm64: bool) -> (bool, u8, u32) {
    let arch_match = t.arm64 == prefer_arm64;
    if matches!(t.name.as_str(), "proton_experimental" | "proton-experimental-arm64") {
        return (arch_match, 2u8, 0u32);
    }
    let base = t.name.strip_suffix("-arm64").unwrap_or(&t.name);
    let version: u32 = base.strip_prefix("proton_").and_then(|v| v.parse().ok()).unwrap_or(0);
    (arch_match, u8::from(version > 0), version)
}

/// The source of a default choice; a caller may have additional local evidence
/// to validate before presenting the registration as usable.
pub enum AutomaticCompatTool<'a> {
    SteamMapping(&'a DiscoveredTool),
    RankedFallback(&'a DiscoveredTool),
}

/// Resolve Steam's advisory mapping, then rank eligible registrations from the
/// same complete observation. This is only a decision over evidence already
/// collected; it does not inspect or authorize a launch on its own.
pub fn resolve_automatic_compat_tool<'a>(
    tools: &'a [DiscoveredTool],
    steam_default: Option<&str>,
    prefer_arm64: bool,
) -> Option<AutomaticCompatTool<'a>> {
    if let Some(mapped) = steam_default.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(found) = named_compat_tool_eligibility(tools, mapped, prefer_arm64)
    {
        return Some(AutomaticCompatTool::SteamMapping(found));
    }
    let tie_key = |t: &DiscoveredTool| (t.name.to_ascii_lowercase(), t.display.to_ascii_lowercase());
    let mut best: Option<&DiscoveredTool> = None;
    for tool in tools {
        if named_compat_tool_eligibility(tools, &tool.name, prefer_arm64).is_err() {
            continue;
        }
        let better = match best {
            None => true,
            Some(current) => {
                let rank = tool_rank(tool, prefer_arm64);
                let best_rank = tool_rank(current, prefer_arm64);
                // Equal-ranked tools (e.g. several Wine Cellar builds with
                // non-numeric names) choose deterministically by name/display,
                // independent of filesystem discovery order.
                rank > best_rank || (rank == best_rank && tie_key(tool) < tie_key(current))
            }
        };
        if better {
            best = Some(tool);
        }
    }
    best.map(AutomaticCompatTool::RankedFallback)
}

fn pick_auto_tool<'a>(
    tools: &'a [DiscoveredTool],
    global_proton: Option<&str>,
    steam_default: Option<&str>,
    prefer_arm64: bool,
) -> Result<&'a DiscoveredTool, String> {
    if let Some(global) = global_proton.map(str::trim).filter(|s| !s.is_empty()) {
        return named_compat_tool_eligibility(tools, global, prefer_arm64).map_err(|_| {
            if let Some(clean) = sanitize_tool_name(Some(global)).filter(|n| !is_reserved_tool_name(n)) {
                format!(
                    "The Proton version '{clean}' selected in Settings is unavailable. Check Settings or choose a version for this game."
                )
            } else {
                "The Proton version selected in Settings is unavailable. Check Settings or choose a version for this game."
                    .to_owned()
            }
        });
    }
    match resolve_automatic_compat_tool(tools, steam_default, prefer_arm64) {
        Some(AutomaticCompatTool::SteamMapping(tool) | AutomaticCompatTool::RankedFallback(tool)) => Ok(tool),
        None => Err(
            "No compatible Proton installation was found. Check the library drive and installed tools."
                .to_owned(),
        ),
    }
}

#[test]
fn w52_arm_default_identity_survives_duplicate_label_then_retires_on_removal() {
    let arm = DiscoveredTool {
        name: "fixture-arm".into(), display: "Shared display".into(),
        origin: CompatToolOrigin::ValveProton, arm64: true,
    };
    let x86 = DiscoveredTool {
        name: "fixture-x86".into(), arm64: false, ..arm.clone()
    };
    for tools in [[x86.clone(), arm.clone()], [arm.clone(), x86.clone()]] {
        for (global, mapped) in [(None, None), (None, Some("fixture-x86")),
            (Some("fixture-arm"), None)]
        {
            assert_eq!(pick_auto_tool(&tools, global, mapped, true).unwrap().name, arm.name);
        }
        assert!(pick_auto_tool(&tools, Some("fixture-x86"), None, true).is_err());
    }
    assert!(pick_auto_tool(std::slice::from_ref(&x86), None, None, true).is_err());
    assert!(pick_auto_tool(std::slice::from_ref(&x86), Some("fixture-arm"), None, true).is_err());
    let ambiguous = DiscoveredTool { name: arm.name.clone(), ..x86 };
    assert!(pick_auto_tool(&[ambiguous, arm], None, None, true).is_err());
}

fn native_runtime(binary: BinaryKind) -> EffectiveRuntime {
    match binary {
        BinaryKind::NativeArm64 => EffectiveRuntime::NativeArm64,
        BinaryKind::LinuxX86_64ViaFex => EffectiveRuntime::LinuxViaFex { is_64bit: true },
        BinaryKind::LinuxX86ViaFex => EffectiveRuntime::LinuxViaFex { is_64bit: false },
        BinaryKind::LinuxScript => EffectiveRuntime::LinuxScript,
        _ => EffectiveRuntime::NativeArm64,
    }
}

fn proton_major_version(canonical_lower: &str) -> Option<u32> {
    let idx = canonical_lower.find("proton")?;
    let after = &canonical_lower[idx + "proton".len()..];
    let leading_digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !leading_digits.is_empty() {
        return leading_digits.parse::<u32>().ok();
    }
    for token in after.split(|c: char| !c.is_ascii_alphanumeric()) {
        if token.is_empty()
            || matches!(
                token,
                "ge"
                    | "wc"
                    | "valve"
                    | "cachyos"
                    | "arm64"
                    | "aarch64"
                    | "x86"
                    | "x64"
                    | "linux"
                    | "custom"
                    | "hotfix"
            )
        {
            continue;
        }
        if token.bytes().all(|b| b.is_ascii_digit()) {
            return token.parse::<u32>().ok();
        }
    }
    None
}

/// Whether a discovered compatibility tool supports Valve/Wine's native Wayland
/// display driver (`PROTON_ENABLE_WAYLAND=1`), such as Proton 11 ARM64, Proton
/// Experimental, Proton 10+, or modern ARM64 Wine Cellar Proton builds.
pub fn tool_supports_proton_wayland(tool_name: &str, arm64: bool) -> bool {
    let trimmed = tool_name.trim();
    if trimmed.is_empty() || is_reserved_tool_name(trimmed) {
        return false;
    }
    let canonical = canonical_tool_alias(trimmed)
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    if !canonical.contains("proton") {
        return false;
    }
    if canonical.contains("experimental") {
        return true;
    }
    if let Some(major) = proton_major_version(&canonical) {
        return major >= 10;
    }
    arm64
}

/// Whether a discovered Proton build ships `winewayland.drv` out of the box
/// (e.g. `proton-cachyos-11.0-arm64`, `GE-Proton11-7-aarch64`, `WC-Proton-GE-10`)
/// and should default to native Wayland on ARM64 unless explicitly opted out.
pub fn tool_ships_winewayland_by_default(tool_name: &str, arm64: bool) -> bool {
    if !tool_supports_proton_wayland(tool_name, arm64) {
        return false;
    }
    let lower = tool_name.trim().to_ascii_lowercase();
    lower.contains("cachyos") || lower.contains("ge-proton") || lower.contains("proton-ge")
}

/// Compute the additive Proton Wayland driver environment variables for a game launch.
///
/// Safety invariants:
/// - Default OFF (`prefer_wayland_proton == false`) returns an empty map (Xwayland fallback intact).
/// - Only activates when `resolution.proton_wayland == ProtonWaylandState::Enabled`.
/// - Requires a valid non-empty `WAYLAND_DISPLAY`, no Gamescope session, and no conflicting Steam Input hook.
/// - Never alters Auto-HDR variables, game language (`LANG`/`LC_ALL`/`STEAM_APP_LANGUAGE`),
///   `DISPLAY` (Xwayland fallback), or existing Steam runtime variables.
pub fn build_proton_wayland_env(
    resolution: &RuntimeResolution,
    ctx: &ProtonWaylandContext<'_>,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if !resolution.proton_wayland.is_enabled() {
        return env;
    }
    let has_wayland = ctx
        .wayland_display
        .map(str::trim)
        .is_some_and(|v| !v.is_empty() && !v.chars().any(char::is_control));
    if !has_wayland || ctx.gamescope_active || ctx.steam_input_active {
        return env;
    }
    env.insert(ENV_PROTON_ENABLE_WAYLAND.to_owned(), "1".to_owned());
    env.insert(ENV_DISABLE_WINE_WAYLAND_OVERLAY.to_owned(), "1".to_owned());
    env
}

/// Merge per-game Proton Wayland driver variables into an existing launch environment
/// without clobbering Auto-HDR, game language, `DISPLAY` (Xwayland fallback), Steam settings,
/// or an explicit user `PROTON_ENABLE_WAYLAND` override already present in `base_env`.
pub fn merge_proton_wayland_env(
    base_env: &BTreeMap<String, String>,
    resolution: &RuntimeResolution,
    ctx: &ProtonWaylandContext<'_>,
) -> BTreeMap<String, String> {
    let mut merged = base_env.clone();
    if merged
        .get(ENV_PROTON_ENABLE_WAYLAND)
        .is_some_and(|v| !v.trim().is_empty())
    {
        return merged;
    }
    for (key, value) in build_proton_wayland_env(resolution, ctx) {
        merged.entry(key).or_insert(value);
    }
    merged
}

/// Wayland-specific Vulkan/WSI and Wine/SDL swapchain variables that must be
/// stripped when launching an Xwayland game (unless explicitly set by the
/// game's own Launch Options) so stale Wayland WSI state never leaks into X11.
pub const WAYLAND_ONLY_WSI_VARS: &[&str] = &[
    ENV_PROTON_NO_WM_DECORATION,
    "DISABLE_WINE_WAYLAND_STEAM_OVERLAY_LAYER",
    "WAYLANDDRV_PRIMARY_MONITOR",
    "ENABLE_HDR_WSI",
    "SDL_VIDEO_WAYLAND_SCALE_TO_DISPLAY",
];

/// X11/Xwayland-specific swapchain/GLX/Vulkan WSI variables that must be
/// stripped when launching a native Wayland game (unless explicitly set by the
/// game's own Launch Options).
pub const XWAYLAND_ONLY_WSI_VARS: &[&str] = &[
    "__GL_SYNC_TO_VBLANK",
    "__GL_VRR_ALLOWED",
    "MESA_GLX_FORCE_SWAPINTERVAL",
    "VK_X11_OVERRIDE_MIN_IMAGE_COUNT",
];

/// Auto HDR and docked display graphics variables that must be preserved
/// across wrapper composition, display routing, and session restoration.
pub const PRESERVED_GRAPHICS_VARS: &[&str] = &[
    "DXVK_HDR",
    "PROTON_ENABLE_HDR",
    "ENABLE_HDR_WSI",
    "WINE_ENABLE_HDR",
    "VK_HDR_ENABLE",
    "WAYLANDDRV_PRIMARY_MONITOR",
    "MESA_VK_WSI_PRESENT_MODE",
    "DXVK_FRAME_RATE",
    "DXVK_CONFIG",
    "VKD3D_CONFIG",
    "WINE_FULLSCREEN_FSR",
    "WINE_FULLSCREEN_FSR_STRENGTH",
    "WINE_FULLSCREEN_INTEGER_SCALING",
    "SDL_VIDEO_WAYLAND_SCALE_TO_DISPLAY",
    "TU_DEBUG",
];

/// Graphics/session-owned keys take precedence even when they occur in a backend list.
pub(super) fn stale_wsi_keys(route: ProtonWaylandPreference) -> impl Iterator<Item = &'static str> {
    let opposite: &[&str] = match route {
        ProtonWaylandPreference::GameDefault => &[],
        ProtonWaylandPreference::PreferWayland => XWAYLAND_ONLY_WSI_VARS,
        ProtonWaylandPreference::UseXwayland => WAYLAND_ONLY_WSI_VARS,
    };
    opposite.iter().copied().filter(|key| !PRESERVED_GRAPHICS_VARS.contains(key))
}

const WAYLAND_RESERVED_VARS: [&str; 4] = [
    ENV_PROTON_ENABLE_WAYLAND,
    "PROTON_USE_WAYLAND",
    "WINE_GRAPHICS_DRIVER",
    "WAYLANDDRV_PRIMARY_MONITOR",
];

/// Compute Proton Wayland / Xwayland environment variables for an explicit three-way
/// per-game preference (`PreferWayland` / `UseXwayland` / `GameDefault`).
///
/// - `GameDefault`: opts supported native-default tools into Wayland when available.
/// - `PreferWayland`: emits `PROTON_ENABLE_WAYLAND=1` and the overlay guard only when the
///   resolved Proton tool supports native Wayland and the session has a valid
///   `WAYLAND_DISPLAY` without Gamescope or Steam Input conflicts.
/// - `UseXwayland`: emits `PROTON_ENABLE_WAYLAND=0`, `PROTON_USE_WAYLAND=0`, and
///   `WINE_GRAPHICS_DRIVER=x11` for Proton runs.
/// - Non-Proton or unavailable runtimes always return an empty map.
pub fn build_proton_wayland_env_for_preference(
    preference: ProtonWaylandPreference,
    resolution: &RuntimeResolution,
    discovered_tools: &[DiscoveredTool],
    ctx: &ProtonWaylandContext<'_>,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    let EffectiveRuntime::WindowsViaProton { tool_name, .. } = &resolution.effective else {
        return env;
    };
    match preference {
        ProtonWaylandPreference::GameDefault => {
            let arm64 = find_discovered(discovered_tools, tool_name).is_some_and(|t| t.arm64);
            let has_wayland = ctx
                .wayland_display
                .map(str::trim)
                .is_some_and(|v| !v.is_empty() && !v.chars().any(char::is_control));
            if resolution.proton_wayland.is_enabled()
                && has_wayland
                && !ctx.gamescope_active
                && !ctx.steam_input_active
                && tool_ships_winewayland_by_default(tool_name, arm64)
            {
                env.insert(ENV_PROTON_ENABLE_WAYLAND.to_owned(), "1".to_owned());
                env.insert(ENV_DISABLE_WINE_WAYLAND_OVERLAY.to_owned(), "1".to_owned());
            }
            env
        }
        ProtonWaylandPreference::PreferWayland => {
            let arm64 = find_discovered(discovered_tools, tool_name).is_some_and(|t| t.arm64);
            let has_wayland = ctx
                .wayland_display
                .map(str::trim)
                .is_some_and(|v| !v.is_empty() && !v.chars().any(char::is_control));
            if has_wayland
                && !ctx.gamescope_active
                && !ctx.steam_input_active
                && tool_supports_proton_wayland(tool_name, arm64)
            {
                env.insert(ENV_PROTON_ENABLE_WAYLAND.to_owned(), "1".to_owned());
                env.insert(ENV_DISABLE_WINE_WAYLAND_OVERLAY.to_owned(), "1".to_owned());
            }
            env
        }
        ProtonWaylandPreference::UseXwayland => {
            env.insert(ENV_PROTON_ENABLE_WAYLAND.to_owned(), "0".to_owned());
            env.insert("PROTON_USE_WAYLAND".to_owned(), "0".to_owned());
            env.insert("WINE_GRAPHICS_DRIVER".to_owned(), "x11".to_owned());
            env
        }
    }
}

/// Merge a three-way per-game Proton display preference (`PreferWayland` /
/// `UseXwayland` / `GameDefault`) into `base_env` without clobbering Auto-HDR,
/// game language, `DISPLAY`, custom user variables, or an explicit user display
/// override already present in `base_env`.
pub fn merge_proton_wayland_env_for_preference(
    base_env: &BTreeMap<String, String>,
    preference: ProtonWaylandPreference,
    resolution: &RuntimeResolution,
    discovered_tools: &[DiscoveredTool],
    ctx: &ProtonWaylandContext<'_>,
) -> BTreeMap<String, String> {
    let mut merged = base_env.clone();
    if WAYLAND_RESERVED_VARS
        .iter()
        .any(|key| merged.contains_key(*key))
    {
        return merged;
    }
    for (key, value) in
        build_proton_wayland_env_for_preference(preference, resolution, discovered_tools, ctx)
    {
        merged.entry(key).or_insert(value);
    }
    merged
}

/// Apply a three-way per-game Proton display preference onto a [`Command`] without
/// overriding explicit display variables already present on `cmd`.
pub fn apply_proton_wayland_to_command(
    cmd: &mut Command,
    preference: ProtonWaylandPreference,
    resolution: &RuntimeResolution,
    discovered_tools: &[DiscoveredTool],
    ctx: &ProtonWaylandContext<'_>,
) {
    // An explicitly empty or removed driver variable is a decision too.
    let explicit = cmd.get_envs().any(|(key, _)| {
        WAYLAND_RESERVED_VARS.iter().any(|&reserved| key == OsStr::new(reserved))
    });
    if explicit {
        return;
    }
    let selected = build_proton_wayland_env_for_preference(preference, resolution, discovered_tools, ctx);
    if selected.is_empty() { return; } // Unsupported/unavailable route: retain the child's own defaults.
    for key in stale_wsi_keys(preference) {
        if !cmd.get_envs().any(|(name, _)| name == OsStr::new(key)) {
            cmd.env_remove(key);
        }
    }
    for (key, value) in selected {
        let already_set = cmd.get_envs().any(|(existing, _)| existing == OsStr::new(&key));
        if !already_set {
            cmd.env(key, value);
        }
    }
}

/// Pure, deterministic per-game runtime and guest-DLL safety resolver.
pub fn resolve_runtime(input: &ResolveInput<'_>, prefer_arm64: bool) -> RuntimeResolution {
    let raw_non_empty = input.config.compat_tool.as_deref().filter(|s| !s.is_empty());
    let choice = sanitize_tool_name(raw_non_empty);
    let no_installed_build = !input.has_native_build && !input.has_windows_build;
    let (effective, selected_tool_valid) = if raw_non_empty.is_some() && choice.is_none() {
        (
            EffectiveRuntime::Unavailable {
                reason: "The saved compatibility preference is invalid or stale. Open Compatibility and choose a valid tool."
                    .to_owned(),
            },
            false,
        )
    } else {
        match choice.as_deref() {
            Some(super::NATIVE) => {
                if input.has_native_build {
                    (native_runtime(input.binary), true)
                } else if no_installed_build {
                    (
                        EffectiveRuntime::Unavailable {
                            reason: "No installed game executable matches the available launch options. Check the library drive and verify the game files."
                                .to_owned(),
                        },
                        false,
                    )
                } else {
                    (
                        EffectiveRuntime::Unavailable {
                            reason: "The installed game files do not match the saved platform. Open Compatibility and choose an installed version."
                                .to_owned(),
                        },
                        false,
                    )
                }
            }
            Some(super::DEFAULT_PROTON) => {
                if no_installed_build {
                    (
                        EffectiveRuntime::Unavailable {
                            reason: "No installed game executable matches the available launch options. Check the library drive and verify the game files."
                                .to_owned(),
                        },
                        false,
                    )
                } else if !input.has_windows_build {
                    (
                        EffectiveRuntime::Unavailable {
                            reason: "The installed game files do not match the saved platform. Open Compatibility and choose an installed version."
                                .to_owned(),
                        },
                        false,
                    )
                } else {
                    match pick_auto_tool(
                        input.discovered_tools,
                        input.global_proton,
                        input.steam_default_tool,
                        prefer_arm64,
                    ) {
                        Ok(tool) => (
                            EffectiveRuntime::WindowsViaProton {
                                tool_name: tool.name.clone(),
                                tool_display: tool.display.clone(),
                                is_64bit: input.binary.pe_is_64bit(),
                            },
                            true,
                        ),
                        Err(reason) => (EffectiveRuntime::Unavailable { reason }, false),
                    }
                }
            }
            Some(named) => {
                if no_installed_build {
                    (
                        EffectiveRuntime::Unavailable {
                            reason: "No installed game executable matches the available launch options. Check the library drive and verify the game files."
                                .to_owned(),
                        },
                        false,
                    )
                } else if !input.has_windows_build {
                    (
                        EffectiveRuntime::Unavailable {
                            reason: "The installed game files do not match the saved platform. Open Compatibility and choose an installed version."
                                .to_owned(),
                        },
                        false,
                    )
                } else if let Ok(tool) = named_compat_tool_eligibility(
                    input.discovered_tools,
                    named,
                    prefer_arm64,
                ) {
                    (
                        EffectiveRuntime::WindowsViaProton {
                            tool_name: tool.name.clone(),
                            tool_display: tool.display.clone(),
                            is_64bit: input.binary.pe_is_64bit(),
                        },
                        true,
                    )
                } else {
                    (
                        EffectiveRuntime::Unavailable {
                            reason: format!(
                                "The selected Proton version '{named}' is unavailable. Reconnect its library drive or select another version in Compatibility."
                            ),
                        },
                        false,
                    )
                }
            }
            None => {
                let run_windows = (!input.has_native_build && input.has_windows_build)
                    || (input.steam_forced_tool && input.has_windows_build);
                if run_windows {
                    match pick_auto_tool(
                        input.discovered_tools,
                        input.global_proton,
                        input.steam_default_tool,
                        prefer_arm64,
                    ) {
                        Ok(tool) => (
                            EffectiveRuntime::WindowsViaProton {
                                tool_name: tool.name.clone(),
                                tool_display: tool.display.clone(),
                                is_64bit: input.binary.pe_is_64bit(),
                            },
                            true,
                        ),
                        Err(reason) => (EffectiveRuntime::Unavailable { reason }, true),
                    }
                } else if input.has_native_build {
                    (native_runtime(input.binary), true)
                } else if input.binary.is_windows() {
                    match pick_auto_tool(
                        input.discovered_tools,
                        input.global_proton,
                        input.steam_default_tool,
                        prefer_arm64,
                    ) {
                        Ok(tool) => (
                            EffectiveRuntime::WindowsViaProton {
                                tool_name: tool.name.clone(),
                                tool_display: tool.display.clone(),
                                is_64bit: input.binary.pe_is_64bit(),
                            },
                            true,
                        ),
                        Err(reason) => (EffectiveRuntime::Unavailable { reason }, true),
                    }
                } else {
                    (
                        EffectiveRuntime::Unavailable {
                            reason: "No installed game executable matches the available launch options. Check the library drive and verify the game files."
                                .to_owned(),
                        },
                        true,
                    )
                }
            }
        }
    };

    let anti_cheat = input
        .anti_cheat
        .map(str::trim)
        .filter(|system| !system.is_empty())
        .map(|system| system.chars().filter(|c| !c.is_control()).collect::<String>());
    let anti_cheat = anti_cheat.filter(|system| !system.trim().is_empty());

    // Guest Steamworks DLL safety: DRM and anti-cheat ALWAYS block unconditionally,
    // regardless of the per-game opt-in state. On ARM64, a verified sibling
    // steamclient32.dll + steamclient64.dll pair auto-activates for clean Windows
    // x86/x64 Proton launches (matching `verified_arm_guest_dll()`).
    let guest_steamclient = if input.has_steam_drm {
        GuestSteamclientState::BlockedDrm
    } else if let Some(ac) = anti_cheat {
        GuestSteamclientState::BlockedAntiCheat(ac)
    } else if !matches!(
        effective,
        EffectiveRuntime::WindowsViaProton { is_64bit: Some(_), .. }
    ) {
        GuestSteamclientState::NotApplicable
    } else if input.verified_guest_pair_present && (input.config.arm_guest_steamclient || prefer_arm64) {
        GuestSteamclientState::Active
    } else if !input.config.arm_guest_steamclient {
        GuestSteamclientState::Off
    } else {
        GuestSteamclientState::MissingVerifiedPair
    };

    let proton_wayland = match &effective {
        EffectiveRuntime::WindowsViaProton { tool_name, .. } => {
            let arm64 = find_discovered(input.discovered_tools, tool_name).is_some_and(|t| t.arm64);
            if input.config.prefer_wayland_proton {
                if tool_supports_proton_wayland(tool_name, arm64) {
                    ProtonWaylandState::Enabled
                } else {
                    ProtonWaylandState::UnsupportedTool
                }
            } else if prefer_arm64 && tool_ships_winewayland_by_default(tool_name, arm64) {
                ProtonWaylandState::Enabled
            } else {
                ProtonWaylandState::Off
            }
        }
        _ => ProtonWaylandState::NotApplicable,
    };

    RuntimeResolution {
        binary: input.binary,
        effective,
        guest_steamclient,
        proton_wayland,
        selected_tool_valid,
    }
}

/// Complete read-only snapshot for the Big Picture "Compatibility & Runtime" panel.
#[derive(Clone, Debug)]
pub struct GameRuntimeSnapshot {
    pub config: AppRuntimeConfig,
    pub tools: Vec<DiscoveredTool>,
    pub tool_registrations: Vec<CompatToolRegistration>,
    /// Presentation only, from the architecture-eligible resolver result
    /// captured with this registry. Never resolve an identity from this label.
    pub default_tool_display: Option<String>,
    pub default_tool_key: Option<String>,
    /// A missing Steam root is not a successful empty compatibility catalog.
    pub compat_catalog_observed: bool,
    pub has_native_build: bool,
    pub has_windows_build: bool,
    pub resolution: RuntimeResolution,
}

fn discovered_steam_mapping(root: &Path, app_id: AppId, tools: &[DiscoveredTool]) -> Option<String> {
    local::compat::mapped_tool(root, app_id)
        .and_then(|(name, _)| match named_compat_tool_eligibility(tools, &name, false) {
            Ok(_) => Some(name),
            // Legacy local numeric IDs may resolve to an existing registration.
            // Do not use that fallback to hide ambiguity or malformed input.
            Err(CompatToolEligibilityError::NotInstalled)
                if name.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                local::compat::named_tool(root, &name)
                    .and_then(|tool| find_discovered(tools, &tool.name))
                    .map(|tool| tool.name.clone())
            }
            Err(_) => None,
        })
}

/// The effective default tool for a metadata-only title. No executable,
/// installation directory or game launch is needed. UI callers should cache.
pub fn inspect_default_compat_tool(app_id: AppId) -> Option<DiscoveredTool> {
    let root = local::find_steam_root()?;
    let global = super::proton_override();
    default_compat_tool_at(&root, app_id, global.as_deref(), cfg!(target_arch = "aarch64")).ok()
}

// Reuse the same metadata-only decision when the native ARM64 session actually launches.
pub(super) fn default_compat_tool_at(
    root: &Path, app_id: AppId, global: Option<&str>, arm64: bool,
) -> Result<DiscoveredTool, String> {
    let tools = discovered_tools_at(root);
    let mapped = discovered_steam_mapping(root, app_id, &tools);
    pick_auto_tool(&tools, global, mapped.as_deref(), arm64).cloned()
}

/// Registry, registration identities and the already resolved, architecture-
/// eligible default label for a metadata-only Properties picker. The label
/// is presentation only; all three use the same discovery pass.
pub fn inspect_metadata_compat_tools(
    app_id: AppId,
) -> (Vec<DiscoveredTool>, Vec<CompatToolRegistration>, Option<DiscoveredTool>, bool) {
    let Some(root) = local::find_steam_root() else { return Default::default() };
    let (tools, registrations) = discover_tool_registry_at(&root);
    let mapped = discovered_steam_mapping(&root, app_id, &tools);
    let global = super::proton_override();
    let default = pick_auto_tool(
        &tools, global.as_deref(), mapped.as_deref(), cfg!(target_arch = "aarch64"),
    ).ok().cloned();
    (tools, registrations, default, true)
}

/// Perform a single bounded, read-only inspection of a game's runtime properties.
/// Callers in UI code should cache this result (never call per frame).
pub fn inspect_game(app: Option<&OwnedApp>, app_id: AppId, install_dir: &Path) -> GameRuntimeSnapshot {
    let config = get(app_id);
    let root = local::find_steam_root();
    let (tools, tool_registrations) = root.as_deref().map(discover_tool_registry_at).unwrap_or_default();
    let steam_forced = root
        .as_deref()
        .is_some_and(|r| local::compat::forced_tool(r, app_id));
    let steam_default = root.as_deref().and_then(|r| discovered_steam_mapping(r, app_id, &tools));
    let global_proton = super::proton_override();
    let (binary, has_native_build, has_windows_build, chosen_exe) =
        detect_game_binary(app, install_dir, config.compat_tool.as_deref(), steam_forced);
    let has_steam_drm = super::steam_drm_marked(app_id)
        || chosen_exe.as_deref().is_some_and(super::has_steam_drm);
    let anti_cheat = app.and_then(|a| super::anti_cheat(a, install_dir));
    let verified_guest_pair_present = verified_guest_pair().is_some();

    let prefer_arm64 = cfg!(target_arch = "aarch64");
    let default_tool = pick_auto_tool(
        &tools,
        global_proton.as_deref(),
        steam_default.as_deref(),
        prefer_arm64,
    )
    .ok();
    let default_tool_display = default_tool.map(|tool| tool.display.clone());
    let default_tool_key = default_tool.map(|tool| tool.name.clone());

    let mut resolution = resolve_runtime(
        &ResolveInput {
            binary,
            has_native_build,
            has_windows_build,
            config: &config,
            global_proton: global_proton.as_deref(),
            discovered_tools: &tools,
            steam_default_tool: steam_default.as_deref(),
            steam_forced_tool: steam_forced,
            has_steam_drm,
            anti_cheat: anti_cheat.as_deref(),
            verified_guest_pair_present,
        },
        prefer_arm64,
    );
    if arm_guest_env_opted_out() && resolution.guest_steamclient == GuestSteamclientState::Active {
        resolution.guest_steamclient = GuestSteamclientState::Off;
    }

    GameRuntimeSnapshot {
        config,
        tools,
        tool_registrations,
        default_tool_display,
        default_tool_key,
        compat_catalog_observed: root.is_some(),
        has_native_build,
        has_windows_build,
        resolution,
    }
}

// ------------------------------------------------------------ G02a never-escalate guard & G05 isolated launch assembly

/// Whether a launch mode result should request an explicit official Steam handoff.
///
/// `G02a` invariant:
/// - Ordinary local/environment errors (`Err(_)`) MUST NEVER escalate to an official
///   Steam handoff (`false`).
/// - Only an explicit `Ok(LaunchMode::OfficialSteam { .. })` (e.g. verified anti-cheat
///   or Steam DRM on a healthy local installation) may request confirmation.
pub fn should_request_steam_handoff_for_mode(mode: &Result<super::LaunchMode, String>) -> bool {
    matches!(mode, Ok(super::LaunchMode::OfficialSteam { .. }))
}

/// Build an actionable `G02a` diagnostic for an ordinary local/environment fault.
/// Guarantees `should_request_steam_handoff == false`, `may_start_steam_or_host == false`,
/// and `mutates_steam_vdf == false`.
pub fn diagnose_ordinary_fault(
    fault: OrdinaryLaunchFault,
    detail: Option<&str>,
) -> LaunchFailureDiagnostic {
    // Structured compatibility messages already validate the identifier and
    // length. Keep the entire protocol string so the UI can localize it.
    if fault == OrdinaryLaunchFault::MissingCompatTool
        && let Some(msg) = detail
        && super::proton_preflight::missing_compat_tool_name(msg).is_some()
    {
        return LaunchFailureDiagnostic::ordinary(fault, msg,
            "Reconnect its library drive or select an installed Proton version in Compatibility.");
    }
    let cleaned_detail = detail
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().filter(|c| !c.is_control()).take(240).collect::<String>())
        .filter(|s| !s.trim().is_empty());

    let (default_msg, recovery) = match fault {
        OrdinaryLaunchFault::MissingCompatTool => (
            "The selected Proton or compatibility tool is unavailable.",
            "Reconnect its library drive or select an installed Proton version in Compatibility.",
        ),
        OrdinaryLaunchFault::UnmountedLibraryOrManifest => (
            "The game folder or library manifest is unavailable.",
            "Reconnect the library drive or SD card and verify the game files without switching drives.",
        ),
        OrdinaryLaunchFault::MissingExecutable => (
            "The game executable or working directory is missing.",
            "Check the library drive and verify the game files.",
        ),
        OrdinaryLaunchFault::UnavailablePrefix => (
            "The Proton prefix is unavailable.",
            "Check free space, permissions, and library mount health before trying again.",
        ),
        OrdinaryLaunchFault::OfflineUnavailable => (
            "Network services are unavailable while offline.",
            "Ordinary local launches do not switch to official Steam; reconnect or launch installed local files.",
        ),
        OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions => (
            "The saved compatibility preference or Launch Options are invalid.",
            "Review Compatibility and Launch Options for this game. Your settings were kept.",
        ),
        OrdinaryLaunchFault::ExternalUrlOrNonDrmError => (
            "Could not launch the external URL or non-DRM target.",
            "Check the target URL or local game files and try again.",
        ),
    };

    LaunchFailureDiagnostic::ordinary(
        fault,
        cleaned_detail.unwrap_or_else(|| default_msg.to_owned()),
        recovery,
    )
}

/// Portable ordinary launch error classifier shared by all platforms.
/// Always enforces `should_request_steam_handoff == false`.
pub(super) fn classify_launch_error_core(error: &str) -> LaunchFailureDiagnostic {
    let lower = error.to_ascii_lowercase();
    if lower.starts_with("no active x86-64 linux handler") || lower.starts_with("no active i386 linux handler")
        || lower.starts_with("the registered linux translator") || lower.starts_with("linux binary translation is disabled")
        || lower.starts_with("the arm64 linux loader requested")
    {
        return LaunchFailureDiagnostic::ordinary(
            OrdinaryLaunchFault::MissingCompatTool,
            error,
            "Check the host loader, the matching FEX/binfmt registration, and its execute permissions.",
        );
    }
    let fault = if lower.starts_with("the selected proton version '")
        || lower.starts_with("the proton version '")
        || lower.starts_with("selected compatibility tool '")
        || lower.starts_with("saved compatibility tool ")
    {
        OrdinaryLaunchFault::MissingCompatTool
    } else if lower.contains("appmanifest")
        || lower.contains("sd card")
        || lower.contains("/run/media/")
        || lower.contains("storage changed")
        || lower.contains("game folder is unavailable")
        || lower.contains("library manifest")
    {
        OrdinaryLaunchFault::UnmountedLibraryOrManifest
    } else if lower.contains("proton")
        || lower.contains("steam linux runtime")
        || lower.contains("compatibility tool")
    {
        if lower.contains("prefix") || lower.contains("compatdata") {
            OrdinaryLaunchFault::UnavailablePrefix
        } else {
            OrdinaryLaunchFault::MissingCompatTool
        }
    } else if lower.contains("prefix") || lower.contains("compatdata") {
        OrdinaryLaunchFault::UnavailablePrefix
    } else if lower.contains("offline")
        || lower.contains("network")
        || lower.contains("internet")
        || lower.contains("connection refused")
        || lower.contains("timed out")
    {
        OrdinaryLaunchFault::OfflineUnavailable
    } else if lower.contains("external url")
        || lower.contains("http://")
        || lower.contains("https://")
        || lower.contains("steam://")
        || lower.contains("non-drm")
        || lower.contains("uri handler")
    {
        OrdinaryLaunchFault::ExternalUrlOrNonDrmError
    } else if lower.contains("launch options")
        || lower.contains("launch wrapper")
        || lower.contains("launch variable")
        || lower.contains("saved platform")
        || lower.contains("saved compatibility preference")
        || lower.contains("null character")
        || lower.contains("conflicting frame-generation")
    {
        OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions
    } else if lower.starts_with("program file unavailable:")
        || lower.contains("executable")
        || lower.contains("working folder")
        || lower.contains("working directory")
        || lower.contains("game files")
        || lower.contains("no launch option")
    {
        OrdinaryLaunchFault::MissingExecutable
    } else {
        OrdinaryLaunchFault::ExternalUrlOrNonDrmError
    };
    diagnose_ordinary_fault(fault, Some(error))
}

/// Classify any ordinary launch error string into an actionable `G02a` diagnostic.
/// Guarantees `should_request_steam_handoff == false`, `may_start_steam_or_host == false`,
/// and `mutates_steam_vdf == false`.
pub fn classify_launch_error_message(error: &str) -> LaunchFailureDiagnostic {
    #[cfg(not(windows))]
    {
        super::odin_launch::diagnose_launch_error(error)
    }
    #[cfg(windows)]
    {
        classify_launch_error_core(error)
    }
}

/// Inspect a [`RuntimeResolution`] and return an actionable `G02a` diagnostic whenever
/// the runtime is [`EffectiveRuntime::Unavailable`]. Never triggers a Steam handoff,
/// never falls back silently to an unrelated tool, and never mutates configs.
pub fn diagnose_runtime_resolution(
    resolution: &RuntimeResolution,
    config: &AppRuntimeConfig,
) -> Option<LaunchFailureDiagnostic> {
    let EffectiveRuntime::Unavailable { reason } = &resolution.effective else {
        return None;
    };
    let lower = reason.to_ascii_lowercase();
    let fault = if lower.contains("saved compatibility preference")
        || lower.contains("saved platform")
    {
        OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions
    } else if lower.contains("proton") || !resolution.selected_tool_valid {
        if lower.contains("no installed game executable") {
            OrdinaryLaunchFault::MissingExecutable
        } else {
            OrdinaryLaunchFault::MissingCompatTool
        }
    } else if lower.contains("executable") || lower.contains("launch options") {
        OrdinaryLaunchFault::MissingExecutable
    } else {
        OrdinaryLaunchFault::MissingCompatTool
    };

    let detail = if fault == OrdinaryLaunchFault::MissingCompatTool
        && !resolution.selected_tool_valid
        && let Some(tool) = sanitize_tool_name(config.compat_tool.as_deref())
        && !is_reserved_tool_name(&tool)
    {
        super::proton_preflight::format_missing_compat_tool(&tool)
    } else {
        reason.clone()
    };

    Some(diagnose_ordinary_fault(fault, Some(&detail)))
}

/// Whether `path` looks like a removable / SD-card mount point (e.g. `/run/media/...`).
pub(super) fn is_removable_library_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    text.starts_with("/run/media/")
        || text.starts_with("/media/")
        || text.starts_with("/mnt/")
}

#[cfg(windows)]
fn check_library_preflight_windows(
    app_id: AppId,
    install_dir: &Path,
    require_manifest: bool,
) -> Result<(), LaunchFailureDiagnostic> {
    if app_id == 0 {
        return Err(diagnose_ordinary_fault(
            OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions,
            Some("App ID 0 is not a valid game."),
        ));
    }
    if std::fs::read_dir(install_dir).is_err() {
        let recovery = if is_removable_library_path(install_dir) {
            "Remount the SD card or removable drive and retry. Aurora will not fall back to another library copy or official Steam."
        } else {
            "Reconnect the library drive or SD card and check folder permissions."
        };
        return Err(LaunchFailureDiagnostic::ordinary(
            OrdinaryLaunchFault::UnmountedLibraryOrManifest,
            "The game folder is unavailable. Check the library drive or SD card.",
            recovery,
        ));
    }
    if require_manifest {
        let steamapps = install_dir
            .parent()
            .filter(|p| p.file_name() == Some(OsStr::new("common")))
            .and_then(Path::parent);
        let manifest_ok = steamapps
            .map(|apps| apps.join(format!("appmanifest_{app_id}.acf")))
            .is_some_and(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() > 0));
        if !manifest_ok {
            return Err(diagnose_ordinary_fault(
                OrdinaryLaunchFault::UnmountedLibraryOrManifest,
                Some("The game library manifest is missing or the library drive is unmounted. Reconnect the SD card or verify the game files."),
            ));
        }
    }
    Ok(())
}

/// Strictly read-only preflight verifying that `install_dir` (and optionally its
/// library-local `appmanifest_<app_id>.acf`) is mounted and readable without
/// creating directories, falling back across drives, or escalating to Steam.
pub fn check_library_path(
    app_id: AppId,
    install_dir: &Path,
    require_manifest: bool,
) -> Result<(), LaunchFailureDiagnostic> {
    #[cfg(not(windows))]
    {
        super::odin_launch::check_library_preflight(app_id, install_dir, require_manifest)
    }
    #[cfg(windows)]
    {
        check_library_preflight_windows(app_id, install_dir, require_manifest)
    }
}

fn is_redirecting_env_var(key: &str, value: &str) -> bool {
    match key {
        "GAMEMODERUNEXEC"
        | "BASH_ENV"
        | "ENV"
        | "LD_PRELOAD"
        | "LD_AUDIT"
        | "STEAMINRUST_STEAMCLIENT32"
        | "STEAMINRUST_STEAMCLIENT64"
        | "AURORA_ARM_GUEST_STEAMCLIENT" => !value.is_empty(),
        "PATH"
        | "STEAM_COMPAT_DATA_PATH"
        | "STEAM_COMPAT_CLIENT_INSTALL_PATH"
        | "STEAM_COMPAT_INSTALL_PATH" => true,
        _ => false,
    }
}

fn canonical_safe_wrapper(word: &str) -> Option<(&'static str, &'static str)> {
    match word {
        "/usr/libexec/armada/armada-game-launch" => Some(("armada", "/usr/libexec/armada/armada-game-launch")),
        "armada-run" | "/usr/bin/armada-run" | "/bin/armada-run" => {
            Some(("armada", "/usr/bin/armada-run"))
        }
        "gamemoderun" | "/usr/bin/gamemoderun" | "/bin/gamemoderun" => {
            Some(("gamemode", "/usr/bin/gamemoderun"))
        }
        "lsfg-vk" | "/usr/bin/lsfg-vk" | "/bin/lsfg-vk" => Some(("lsfg", "/usr/bin/lsfg-vk")),
        "vela" | "/usr/bin/vela" | "/bin/vela" => Some(("vela", "/usr/bin/vela")),
        "vela-run" | "/usr/bin/vela-run" | "/bin/vela-run" => Some(("vela", "/usr/bin/vela-run")),
        "mangohud" | "/usr/bin/mangohud" | "/bin/mangohud" => {
            Some(("mangohud", "/usr/bin/mangohud"))
        }
        _ => None,
    }
}

/// Whether the legacy strict consent policy is selected.
///
/// Mirrors the Decky consent switch: unset, `0` and `false` are the product
/// default (Steam-parity permissive launch wrappers); any other value keeps
/// the original seven-word allowlist and strict environment checks.
pub fn strict_consent() -> bool {
    strict_consent_from_setting(std::env::var_os("AURORA_DECKY_STRICT_CONSENT").as_deref())
}

fn strict_consent_from_setting(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| {
        v != std::ffi::OsStr::new("0") && v != std::ffi::OsStr::new("false")
    })
}

/// Expand a leading `~/` in a wrapper command word for the default
/// Steam-parity policy. The official launcher expands this form; the strict
/// legacy allowlist never accepts it. Rejects empty, relative, or
/// control-character `HOME` values so `~/` can never collapse onto root `/`.
pub(super) fn expand_default_wrapper_home(word: &str, home: Option<&str>) -> String {
    let Some(home) = home.filter(|h| {
        !h.is_empty() && h.starts_with('/') && !h.chars().any(char::is_control)
    }) else {
        return word.to_owned();
    };
    let trimmed = home.trim_end_matches('/');
    if word == "~" {
        return if trimmed.is_empty() { "/".to_owned() } else { trimmed.to_owned() };
    }
    match word.strip_prefix("~/") {
        Some(rest) if trimmed.is_empty() => format!("/{rest}"),
        Some(rest) => format!("{trimmed}/{rest}"),
        None => word.to_owned(),
    }
}

fn has_unclosed_quote(raw: &str) -> bool {
    let mut quote = None;
    for ch in raw.chars() {
        if quote == Some(ch) {
            quote = None;
        } else if quote.is_none() && matches!(ch, '\'' | '"') {
            quote = Some(ch);
        }
    }
    quote.is_some()
}

fn is_env_wrapper_word(word: &str) -> bool {
    matches!(word, "env" | "/usr/bin/env" | "/bin/env")
}

fn is_env_assignment_word(word: &str) -> bool {
    word.split_once('=').is_some_and(|(key, _)| super::is_env_name(key))
}

/// True only for wrapper tokens that represent an executable command path,
/// excluding `KEY=VALUE` env assignments (e.g. `STEAM_DIR=/opt/Steam`,
/// `VELA_BACKUP=/tmp/vela`) and CLI option flags (`--dir=/opt/Steam`).
pub(super) fn is_wrapper_command_word(word: &str) -> bool {
    !word.is_empty() && !word.starts_with('-') && !is_env_assignment_word(word)
}

fn wrapper_base_name_lower(word: &str) -> String {
    word.rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn is_steam_wrapper_word(word: &str) -> bool {
    is_wrapper_command_word(word)
        && matches!(
            wrapper_base_name_lower(word).as_str(),
            "steam" | "steam.exe" | "steam.sh" | "steamwebhelper" | "steamhost"
        )
}

/// Detect Steam/steamwebhelper recursion across wrapper command words as well
/// as `env -S` / `--split-string` payloads, without flagging `KEY=VALUE`
/// assignments or CLI options whose values happen to end in `/steam`.
pub(super) fn wrapper_invokes_steam(wrapper: &[String]) -> bool {
    let mut i = 0;
    while i < wrapper.len() {
        let word = &wrapper[i];
        if is_env_wrapper_word(word) {
            i += 1;
            while let Some(opt) = wrapper.get(i) {
                match opt.as_str() {
                    "--" => {
                        i += 1;
                        break;
                    }
                    "-S" | "--split-string" => {
                        if let Some(payload) = wrapper.get(i + 1) {
                            if super::shell_words(payload)
                                .iter()
                                .any(|w| is_steam_wrapper_word(w))
                            {
                                return true;
                            }
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                    "-u" | "--unset" | "-C" | "--chdir" => {
                        i += if wrapper.get(i + 1).is_some() { 2 } else { 1 };
                    }
                    raw if raw.starts_with("--split-string=") => {
                        let payload = &raw["--split-string=".len()..];
                        if super::shell_words(payload)
                            .iter()
                            .any(|w| is_steam_wrapper_word(w))
                        {
                            return true;
                        }
                        i += 1;
                    }
                    raw if raw.starts_with("-S") && raw.len() > 2 => {
                        let payload = &raw[2..];
                        if super::shell_words(payload)
                            .iter()
                            .any(|w| is_steam_wrapper_word(w))
                        {
                            return true;
                        }
                        i += 1;
                    }
                    raw if raw.starts_with('-') => {
                        i += 1;
                    }
                    _ => break,
                }
            }
            while wrapper.get(i).is_some_and(|w| is_env_assignment_word(w)) {
                i += 1;
            }
            continue;
        }
        if is_steam_wrapper_word(word) {
            return true;
        }
        i += 1;
    }
    false
}

/// Scrub `AURORA_ODIN_SESSION=...` and (on dedicated Wayland sessions)
/// `ENABLE_GAMESCOPE_WSI=1` from `env` wrapper operand lists without modifying
/// non-`env` wrapper arguments or game argv. Drops an `env [--]` prefix only
/// when it had no other flags and all of its assignments were stripped.
pub(super) fn scrub_session_env_in_wrapper(wrapper: &mut Vec<String>, dedicated_wayland: bool) {
    let mut out = Vec::with_capacity(wrapper.len());
    let mut i = 0;
    while i < wrapper.len() {
        if !is_env_wrapper_word(&wrapper[i]) {
            out.push(wrapper[i].clone());
            i += 1;
            continue;
        }
        let mut seg = vec![wrapper[i].clone()];
        i += 1;
        let mut had_other_flags = false;
        while let Some(opt) = wrapper.get(i) {
            match opt.as_str() {
                "--" => {
                    seg.push(opt.clone());
                    i += 1;
                    break;
                }
                "-u" | "--unset" | "-C" | "--chdir" | "-S" | "--split-string" => {
                    had_other_flags = true;
                    seg.push(opt.clone());
                    if let Some(arg) = wrapper.get(i + 1) {
                        seg.push(arg.clone());
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                raw if raw.starts_with('-') => {
                    had_other_flags = true;
                    seg.push(opt.clone());
                    i += 1;
                }
                _ => break,
            }
        }
        let mut had_assignments = false;
        let mut kept_assignments = 0usize;
        while let Some((key, value)) = wrapper
            .get(i)
            .and_then(|w| w.split_once('='))
            .filter(|(k, _)| super::is_env_name(k))
        {
            had_assignments = true;
            let strip = key == "AURORA_ODIN_SESSION"
                || (dedicated_wayland && key == "ENABLE_GAMESCOPE_WSI" && value == "1");
            if !strip {
                seg.push(wrapper[i].clone());
                kept_assignments += 1;
            }
            i += 1;
        }
        if had_other_flags || !had_assignments || kept_assignments > 0 {
            out.extend(seg);
        }
    }
    *wrapper = out;
}

fn env_flag_truthy(value: &str) -> bool {
    value == "1"
        || value.eq_ignore_ascii_case("true")
        || value.eq_ignore_ascii_case("on")
        || value.eq_ignore_ascii_case("yes")
}

fn env_flag_falsy(value: &str) -> bool {
    value == "0"
        || value.eq_ignore_ascii_case("false")
        || value.eq_ignore_ascii_case("off")
        || value.eq_ignore_ascii_case("no")
}

fn evaluate_frame_generation_env(effective: &BTreeMap<&str, &str>) -> (bool, bool) {
    let mut lsfg_on = false;
    let mut lsfg_implicit = false;
    let mut lsfg_off = false;
    let mut vela_on = false;
    for (&key, &value) in effective {
        match key {
            "DISABLE_LSFG_SGSR" | "DISABLE_LSFG_VK" => {
                if value == "0" {
                    lsfg_on = true;
                } else if value == "1" && key == "DISABLE_LSFG_VK" {
                    lsfg_off = true;
                }
            }
            "ENABLE_LSFG_VK" | "ENABLE_LSFG" => {
                if env_flag_truthy(value) {
                    lsfg_on = true;
                } else if env_flag_falsy(value) {
                    lsfg_off = true;
                }
            }
            "LSFG_PROCESS" => {
                if !value.is_empty() {
                    lsfg_implicit = true;
                }
            }
            "LSFG_MULTIPLIER" => {
                if !value.is_empty() && value != "0" && value != "1" {
                    lsfg_implicit = true;
                }
            }
            "ENABLE_VELA" | "VELA_ENABLED" | "VELA_FRAMEGEN" | "VELA_NPUFG" => {
                if env_flag_truthy(value) {
                    vela_on = true;
                }
            }
            "DISABLE_VELA" => {
                if value == "0" {
                    vela_on = true;
                }
            }
            "VELA_MODE" => {
                if !value.is_empty()
                    && !env_flag_falsy(value)
                    && !value.eq_ignore_ascii_case("none")
                    && !value.eq_ignore_ascii_case("disabled")
                {
                    vela_on = true;
                }
            }
            _ => {}
        }
    }
    (lsfg_on || (lsfg_implicit && !lsfg_off), vela_on)
}

fn collect_effective_wrapper_env<'a>(
    base: &mut BTreeMap<&'a str, &'a str>,
    wrapper: &'a [String],
) -> (bool, bool, bool) {
    let mut lsfg_wrapper = false;
    let mut vela_wrapper = false;
    let mut wayland_reserved = false;
    let mut i = 0;
    while i < wrapper.len() {
        let word = &wrapper[i];
        if is_env_wrapper_word(word) {
            i += 1;
            while let Some(opt) = wrapper.get(i) {
                match opt.as_str() {
                    "--" => {
                        i += 1;
                        break;
                    }
                    "-" | "-i" | "--ignore-environment" => {
                        base.clear();
                        wayland_reserved = true;
                        i += 1;
                    }
                    "-u" | "--unset" => {
                        if let Some(name) = wrapper.get(i + 1) {
                            base.remove(name.as_str());
                            if WAYLAND_RESERVED_VARS.contains(&name.as_str()) {
                                wayland_reserved = true;
                            }
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                    "-C" | "--chdir" | "-S" | "--split-string" => {
                        i += if wrapper.get(i + 1).is_some() { 2 } else { 1 };
                    }
                    raw if raw.starts_with("--unset=") => {
                        let name = &raw["--unset=".len()..];
                        base.remove(name);
                        if WAYLAND_RESERVED_VARS.contains(&name) {
                            wayland_reserved = true;
                        }
                        i += 1;
                    }
                    raw if raw.starts_with("-u") && raw.len() > 2 => {
                        let name = &raw[2..];
                        base.remove(name);
                        if WAYLAND_RESERVED_VARS.contains(&name) {
                            wayland_reserved = true;
                        }
                        i += 1;
                    }
                    raw if raw.starts_with('-') => {
                        i += 1;
                    }
                    _ => break,
                }
            }
            while let Some((key, value)) = wrapper
                .get(i)
                .and_then(|w| w.split_once('='))
                .filter(|(k, _)| super::is_env_name(k))
            {
                base.insert(key, value);
                if WAYLAND_RESERVED_VARS.contains(&key) {
                    wayland_reserved = true;
                }
                i += 1;
            }
            continue;
        }
        if is_wrapper_command_word(word) {
            match wrapper_base_name_lower(word).as_str() {
                "lsfg-vk" | "lsfg" => lsfg_wrapper = true,
                "vela" | "vela-run" | "vela-launch" => vela_wrapper = true,
                _ => {}
            }
        }
        i += 1;
    }
    (lsfg_wrapper, vela_wrapper, wayland_reserved)
}

fn frame_generation_flags(key: &str, value: &str, lsfg_on: &mut bool, vela_on: &mut bool) {
    if (matches!(key, "DISABLE_LSFG_SGSR" | "DISABLE_LSFG_VK") && value == "0")
        || (matches!(key, "ENABLE_LSFG_VK" | "ENABLE_LSFG") && env_flag_truthy(value))
    {
        *lsfg_on = true;
    }
    if (matches!(key, "ENABLE_VELA" | "VELA_ENABLED" | "VELA_FRAMEGEN" | "VELA_NPUFG")
        && env_flag_truthy(value))
        || (key == "DISABLE_VELA" && value == "0")
    {
        *vela_on = true;
    }
}

/// Validate per-game Launch Options (`VAR=val wrapper %command% args...`) without
/// mutating saved user settings and without ever escalating to official Steam (`G02a`/`G05`).
///
/// Default mode (`AURORA_DECKY_STRICT_CONSENT` unset/`0`/`false`) matches Steam:
/// any user or plugin `%command%` wrapper and its arguments are accepted, with
/// only three hard guards (NUL/control characters, Steam recursion, and the
/// LSFG + Vela frame-generation conflict). Setting
/// `AURORA_DECKY_STRICT_CONSENT=1` selects the legacy seven-word allowlist and
/// strict environment checks.
pub fn validate_per_game_launch_options(
    raw_options: &str,
) -> Result<ParsedPerGameLaunchOptions, LaunchFailureDiagnostic> {
    validate_per_game_launch_options_with_strict(raw_options, strict_consent())
}

/// Explicit policy-mode entry for callers/tests that must not depend on the
/// process environment. `strict` selects the legacy seven-word allowlist.
pub fn validate_per_game_launch_options_with_strict(
    raw_options: &str,
    strict: bool,
) -> Result<ParsedPerGameLaunchOptions, LaunchFailureDiagnostic> {
    if strict {
        validate_per_game_launch_options_strict(raw_options)
    } else {
        let home = std::env::var("HOME").ok();
        validate_per_game_launch_options_default(raw_options, home.as_deref())
    }
}

/// Product-default Steam-parity validation: accept any user or plugin wrapper
/// command and its arguments. Keep only three hard guards: NUL/control
/// characters (plus unclosed quotes), `steam`/`steamwebhelper` recursion, and
/// the LSFG + Vela conflict.
fn validate_per_game_launch_options_default(
    raw_options: &str,
    home: Option<&str>,
) -> Result<ParsedPerGameLaunchOptions, LaunchFailureDiagnostic> {
    let invalid = |msg: &str| {
        diagnose_ordinary_fault(
            OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions,
            Some(msg),
        )
    };
    if raw_options.contains('\0') {
        return Err(invalid(
            "Launch Options contain a null character. Retype the options for this game and try again. Your settings were kept.",
        ));
    }
    if raw_options.chars().any(|c| c.is_control() && c != '\t') {
        return Err(invalid(
            "Launch Options contain control characters. Retype the options for this game and try again. Your settings were kept.",
        ));
    }
    if has_unclosed_quote(raw_options) {
        return Err(invalid(
            "Invalid Launch Options. Close unmatched quotes before retrying. Your settings were kept.",
        ));
    }
    let parsed = super::UserOptions::parse(raw_options);
    if wrapper_invokes_steam(&parsed.wrapper) {
        return Err(invalid(
            "Steam cannot run as a launch wrapper. Review Launch Options. Your settings were kept.",
        ));
    }

    let mut effective_env: BTreeMap<&str, &str> = BTreeMap::new();
    for (key, value) in &parsed.env {
        effective_env.insert(key.as_str(), value.as_str());
    }
    let (lsfg_wrapper, vela_wrapper, _) =
        collect_effective_wrapper_env(&mut effective_env, &parsed.wrapper);
    let (lsfg_env, vela_env) = evaluate_frame_generation_env(&effective_env);
    if (lsfg_env || lsfg_wrapper) && (vela_env || vela_wrapper) {
        return Err(invalid(
            "Conflicting frame-generation or launch wrappers were requested. Review Launch Options and plugin settings. Your settings were kept.",
        ));
    }

    let mut wrapper_out = Vec::with_capacity(parsed.wrapper.len());
    let mut i = 0;
    while i < parsed.wrapper.len() {
        let word = &parsed.wrapper[i];
        if is_env_wrapper_word(word) {
            i += 1;
            wrapper_out.push("/usr/bin/env".to_owned());
            while let Some(opt) = parsed.wrapper.get(i) {
                match opt.as_str() {
                    "--" => {
                        wrapper_out.push("--".to_owned());
                        i += 1;
                        break;
                    }
                    "-u" | "--unset" | "-C" | "--chdir" | "-S" | "--split-string" => {
                        wrapper_out.push(opt.clone());
                        if let Some(arg) = parsed.wrapper.get(i + 1) {
                            wrapper_out.push(arg.clone());
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                    raw if raw.starts_with('-') => {
                        wrapper_out.push(opt.clone());
                        i += 1;
                    }
                    _ => break,
                }
            }
            while parsed.wrapper.get(i).is_some_and(|w| is_env_assignment_word(w)) {
                wrapper_out.push(parsed.wrapper[i].clone());
                i += 1;
            }
            continue;
        }
        if let Some((kind, canonical)) = canonical_safe_wrapper(word) {
            i += 1;
            wrapper_out.push(canonical.to_owned());
            if kind == "mangohud" && parsed.wrapper.get(i).is_some_and(|w| w == "--dlsym") {
                wrapper_out.push("--dlsym".to_owned());
                i += 1;
            }
            continue;
        }
        wrapper_out.push(expand_default_wrapper_home(word, home));
        i += 1;
    }

    Ok(ParsedPerGameLaunchOptions {
        env: parsed.env,
        wrapper: wrapper_out,
        args: parsed.args,
    })
}

/// Legacy strict policy: the original seven-word allowlist, strict env checks
/// and the frame-generation conflict guard.
fn validate_per_game_launch_options_strict(
    raw_options: &str,
) -> Result<ParsedPerGameLaunchOptions, LaunchFailureDiagnostic> {
    let invalid = |msg: &str| {
        diagnose_ordinary_fault(
            OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions,
            Some(msg),
        )
    };
    if raw_options.contains('\0') {
        return Err(invalid(
            "Launch Options contain a null character. Retype the options for this game and try again. Your settings were kept.",
        ));
    }
    if has_unclosed_quote(raw_options) {
        return Err(invalid(
            "Invalid Launch Options. Close unmatched quotes before retrying. Your settings were kept.",
        ));
    }
    let parsed = super::UserOptions::parse(raw_options);
    for (key, value) in &parsed.env {
        if !super::is_env_name(key)
            || key.chars().any(char::is_control)
            || value.chars().any(char::is_control)
        {
            return Err(invalid(
                "Launch Options contain an invalid environment variable. Review Launch Options. Your settings were kept.",
            ));
        }
        if is_redirecting_env_var(key, value) {
            return Err(invalid(
                "A launch variable could redirect the game. Check Launch Options and the session environment. Your settings were kept.",
            ));
        }
    }

    let mut wrapper_out = Vec::with_capacity(parsed.wrapper.len());
    let mut lsfg_on = false;
    let mut vela_on = false;
    for (key, value) in &parsed.env {
        frame_generation_flags(key, value, &mut lsfg_on, &mut vela_on);
    }

    let mut i = 0;
    while i < parsed.wrapper.len() {
        let word = &parsed.wrapper[i];
        if matches!(word.as_str(), "env" | "/usr/bin/env" | "/bin/env") {
            i += 1;
            wrapper_out.push("/usr/bin/env".to_owned());
            if parsed.wrapper.get(i).is_some_and(|w| w == "--") {
                wrapper_out.push("--".to_owned());
                i += 1;
            }
            while let Some((key, value)) = parsed.wrapper.get(i).and_then(|w| w.split_once('=')) {
                if !super::is_env_name(key)
                    || key.chars().any(char::is_control)
                    || value.chars().any(char::is_control)
                {
                    return Err(invalid(
                        "Aurora cannot verify this launch wrapper. Check Launch Options for commands before %command%. Your settings were kept.",
                    ));
                }
                if is_redirecting_env_var(key, value) {
                    return Err(invalid(
                        "A launch variable could redirect the game. Check Launch Options and the session environment. Your settings were kept.",
                    ));
                }
                frame_generation_flags(key, value, &mut lsfg_on, &mut vela_on);
                wrapper_out.push(parsed.wrapper[i].clone());
                i += 1;
            }
            continue;
        }
        if let Some((kind, canonical)) = canonical_safe_wrapper(word) {
            i += 1;
            if kind == "lsfg" {
                lsfg_on = true;
            } else if kind == "vela" {
                vela_on = true;
            }
            wrapper_out.push(canonical.to_owned());
            if kind == "mangohud" && parsed.wrapper.get(i).is_some_and(|w| w == "--dlsym") {
                wrapper_out.push("--dlsym".to_owned());
                i += 1;
            }
            continue;
        }
        let base = word
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if matches!(
            base.as_str(),
            "steam" | "steam.exe" | "steam.sh" | "steamwebhelper" | "steamhost"
        ) {
            return Err(invalid(
                "Steam cannot run as a launch wrapper. Review Launch Options. Your settings were kept.",
            ));
        }
        return Err(invalid(
            "Aurora cannot verify this launch wrapper. Check Launch Options for commands before %command%. Your settings were kept.",
        ));
    }

    if lsfg_on && vela_on {
        return Err(invalid(
            "Conflicting frame-generation or launch wrappers were requested. Review Launch Options and plugin settings. Your settings were kept.",
        ));
    }

    Ok(ParsedPerGameLaunchOptions {
        env: parsed.env,
        wrapper: wrapper_out,
        args: parsed.args,
    })
}

/// Assemble an isolated, validated per-game launch specification (`G02a` + `G05`).
///
/// Guarantees:
/// - Read-only: never mutates Steam `config.vdf` / `localconfig.vdf` or neighbor configs.
/// - Never falls back across drives when `install_dir` or `appmanifest_<id>.acf` is missing.
/// - Never falls back to an unrelated Proton build when the selected tool is missing/invalid.
/// - Never escalates ordinary faults (including offline mode) to official Steam handoff.
/// - Preserves per-game `PROTON_ENABLE_WAYLAND` display mode (`PreferWayland` / `UseXwayland` /
///   `GameDefault`) cleanly alongside custom launch args and env vars.
pub fn prepare_per_game_launch(
    req: &PerGameLaunchRequest<'_>,
) -> Result<PerGameLaunchSpec, LaunchFailureDiagnostic> {
    check_library_path(req.app_id, req.install_dir, req.require_manifest)?;

    let mut parsed = validate_per_game_launch_options(req.launch_options)?;
    for (key, value) in req.extra_env {
        if !super::is_env_name(key)
            || key.chars().any(char::is_control)
            || value.chars().any(char::is_control)
        {
            return Err(diagnose_ordinary_fault(
                OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions,
                Some("A per-game environment variable is invalid. Review Launch Options. Your settings were kept."),
            ));
        }
        if is_redirecting_env_var(key, value) {
            return Err(diagnose_ordinary_fault(
                OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions,
                Some("A launch variable could redirect the game. Check Launch Options and the session environment. Your settings were kept."),
            ));
        }
    }

    // Enforce cross-boundary LSFG + Vela conflict detection across the merged
    // `(extra_env, launch_options.env, launch_options.wrapper)` before runtime
    // assembly so plugin/session env cannot silently collide with per-game wrappers.
    let mut combined_fg_env: BTreeMap<&str, &str> = BTreeMap::new();
    for (key, value) in req.extra_env {
        combined_fg_env.insert(key.as_str(), value.as_str());
    }
    for (key, value) in &parsed.env {
        combined_fg_env.insert(key.as_str(), value.as_str());
    }
    let (lsfg_wrapper, vela_wrapper, wrapper_reserves_wayland) =
        collect_effective_wrapper_env(&mut combined_fg_env, &parsed.wrapper);
    let (lsfg_env, vela_env) = evaluate_frame_generation_env(&combined_fg_env);
    if (lsfg_env || lsfg_wrapper) && (vela_env || vela_wrapper) {
        return Err(diagnose_ordinary_fault(
            OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions,
            Some("Conflicting frame-generation or launch wrappers were requested. Review Launch Options and plugin settings. Your settings were kept."),
        ));
    }

    let resolution = resolve_runtime(&req.resolve, req.prefer_arm64);
    if let Some(diag) = diagnose_runtime_resolution(&resolution, req.resolve.config) {
        return Err(diag);
    }

    // Ordinary local launches remain valid offline without requesting Steam handoff.
    let _offline_supported = req.offline;

    let mut env = req.extra_env.clone();
    for (key, value) in &parsed.env {
        env.insert(key.clone(), value.clone());
    }
    // Never leak Aurora's host session marker into a game child via extra_env
    // or Launch Options (including nested `env` wrapper invocations).
    env.remove("AURORA_ODIN_SESSION");
    scrub_session_env_in_wrapper(&mut parsed.wrapper, false);
    if !wrapper_reserves_wayland {
        env = merge_proton_wayland_env_for_preference(
            &env,
            req.wayland_preference,
            &resolution,
            req.resolve.discovered_tools,
            &req.wayland_ctx,
        );
    }
    let app_id_str = req.app_id.to_string();
    env.entry("SteamAppId".to_owned()).or_insert_with(|| app_id_str.clone());
    env.entry("SteamGameId".to_owned()).or_insert(app_id_str);

    let proton_tool_name = match &resolution.effective {
        EffectiveRuntime::WindowsViaProton { tool_name, .. } => Some(tool_name.clone()),
        _ => None,
    };

    Ok(PerGameLaunchSpec {
        app_id: req.app_id,
        effective: resolution.effective,
        proton_tool_name,
        wrapper: parsed.wrapper,
        args: parsed.args,
        env,
        wayland_preference: req.wayland_preference,
        guest_steamclient: resolution.guest_steamclient,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{DEFAULT_PROTON, NATIVE};
    use std::io::Cursor;

    fn tool(name: &str, display: &str, origin: CompatToolOrigin, arm64: bool) -> DiscoveredTool {
        DiscoveredTool {
            name: name.into(),
            display: display.into(),
            origin,
            arm64,
        }
    }

    fn windows_input<'a>(
        binary: BinaryKind,
        config: &'a AppRuntimeConfig,
        tools: &'a [DiscoveredTool],
    ) -> ResolveInput<'a> {
        ResolveInput {
            binary,
            has_native_build: false,
            has_windows_build: true,
            config,
            global_proton: None,
            discovered_tools: tools,
            steam_default_tool: None,
            steam_forced_tool: false,
            has_steam_drm: false,
            anti_cheat: None,
            verified_guest_pair_present: false,
        }
    }

    fn sample_elf(class: u8, machine: u16) -> Vec<u8> {
        let mut buf = vec![0u8; 64];
        buf[..4].copy_from_slice(b"\x7fELF");
        buf[4] = class;
        buf[5] = 1; // little-endian
        buf[6] = 1;
        buf[16..18].copy_from_slice(&3u16.to_le_bytes());
        buf[18..20].copy_from_slice(&machine.to_le_bytes());
        buf
    }

    fn sample_pe_dll(bits: u8, is_dll: bool, has_exec_section: bool) -> Vec<u8> {
        let (machine, magic, opt_size) = if bits == 64 {
            (0x8664u16, 0x020bu16, 240usize)
        } else {
            (0x014cu16, 0x010bu16, 224usize)
        };
        let pe_off = 64usize;
        let table_start = pe_off + 24 + opt_size;
        let table_end = table_start + 40;
        let raw_start = table_end;
        let raw_size = 64usize;
        let mut buf = vec![0u8; raw_start + raw_size];
        buf[..2].copy_from_slice(b"MZ");
        buf[60..64].copy_from_slice(&(pe_off as u32).to_le_bytes());
        buf[pe_off..pe_off + 4].copy_from_slice(b"PE\0\0");
        buf[pe_off + 4..pe_off + 6].copy_from_slice(&machine.to_le_bytes());
        buf[pe_off + 6..pe_off + 8].copy_from_slice(&1u16.to_le_bytes());
        buf[pe_off + 20..pe_off + 22].copy_from_slice(&(opt_size as u16).to_le_bytes());
        let chars: u16 = if is_dll { 0x2002 } else { 0x0002 };
        buf[pe_off + 22..pe_off + 24].copy_from_slice(&chars.to_le_bytes());
        buf[pe_off + 24..pe_off + 26].copy_from_slice(&magic.to_le_bytes());
        // Single section header
        buf[table_start..table_start + 5].copy_from_slice(b".text");
        buf[table_start + 16..table_start + 20].copy_from_slice(&(raw_size as u32).to_le_bytes());
        buf[table_start + 20..table_start + 24].copy_from_slice(&(raw_start as u32).to_le_bytes());
        let sec_flags: u32 = if has_exec_section { 0x6000_0020 } else { 0x4000_0040 };
        buf[table_start + 36..table_start + 40].copy_from_slice(&sec_flags.to_le_bytes());
        buf
    }

    fn sample_tools() -> Vec<DiscoveredTool> {
        vec![
            DiscoveredTool {
                name: "proton_11".into(),
                display: "Proton 11.0".into(),
                origin: CompatToolOrigin::ValveProton,
                arm64: false,
            },
            DiscoveredTool {
                name: "proton_11-arm64".into(),
                display: "Proton 11.0 (ARM64)".into(),
                origin: CompatToolOrigin::ValveProton,
                arm64: true,
            },
            DiscoveredTool {
                name: "WC-Proton-GE-10".into(),
                display: "Wine Cellar GE-Proton 10".into(),
                origin: CompatToolOrigin::WineCellar,
                arm64: true,
            },
        ]
    }

    #[test]
    fn binary_detection_identifies_arm64_fex_and_proton_targets() {
        assert_eq!(detect_binary_from_reader(Cursor::new(sample_elf(2, 183))), BinaryKind::NativeArm64);
        assert_eq!(detect_binary_from_reader(Cursor::new(sample_elf(2, 62))), BinaryKind::LinuxX86_64ViaFex);
        assert_eq!(detect_binary_from_reader(Cursor::new(sample_elf(1, 3))), BinaryKind::LinuxX86ViaFex);
        assert_eq!(
            detect_binary_from_reader(Cursor::new(sample_pe_dll(64, false, true))),
            BinaryKind::WindowsX64ViaProtonFex
        );
        assert_eq!(
            detect_binary_from_reader(Cursor::new(sample_pe_dll(32, false, true))),
            BinaryKind::WindowsX86ViaProtonFex
        );
        assert_eq!(detect_binary_from_reader(Cursor::new(b"#!/bin/sh\n")), BinaryKind::LinuxScript);
        assert_eq!(detect_binary_from_reader(Cursor::new(b"not-a-binary")), BinaryKind::Unknown);
    }

    #[test]
    fn runtime_display_snapshot_reopens_atomically_and_degrades_per_app() {
        use crate::perf_profile::ScalingMode;
        use ProtonWaylandPreference::{PreferWayland, UseXwayland};
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let disp = PerGameDisplayPreferences {
            proton_driver: Some(UseXwayland), fex_driver: Some(PreferWayland),
            scaling: Some(ScalingMode::Fit), prefer_direct_scanout: Some(false),
        };
        let cfg = AppRuntimeConfig { compat_tool: Some("proton-test".into()),
            resolution_override: Some("1280x720".into()), ..Default::default() };
        save_runtime_display_to(base, 10, &cfg, disp).unwrap();
        let neighbor = config_path_in(base, 11);
        save_runtime_display_to(base, 11, &cfg, disp).unwrap();
        let neighbor_bytes = std::fs::read(&neighbor).unwrap();
        assert_eq!(load_runtime_display_from(base, 10), (cfg.clone(), disp));
        let path = config_path_in(base, 10);
        let defaults = AppRuntimeConfig::default();
        save_to(base, 10, &defaults).unwrap();
        assert!(path.exists());  // A runtime reset must not erase display-only choices.
        assert_eq!(load_runtime_display_from(base, 10), (defaults.clone(), disp));
        let json = r#"{"resolution_override":"1920x1080","display":{"scaling":"future_mode"}}"#;
        std::fs::write(&path, json).unwrap();
        let legacy = load_runtime_display_from(base, 10);
        assert_eq!(legacy.0.resolution_override.as_deref(), Some("1920x1080"));
        assert_eq!(legacy.1, Default::default());
        std::fs::write(&path, b"{broken").unwrap();
        assert_eq!(load_runtime_display_from(base, 10), Default::default());
        assert_eq!(std::fs::read(&path).unwrap(), b"{broken"); // Read never rewrites.
        assert!(save_runtime_display_to(base, 0, &cfg, disp).is_err());
        let error = save_runtime_display_to(base, 10, &defaults, Default::default()).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(std::fs::read(&path).unwrap(), b"{broken"); // Save never masks corruption.
        std::fs::write(&path, b"{}").unwrap(); // Restore a valid synthetic snapshot.
        save_runtime_display_to(base, 10, &defaults, Default::default()).unwrap();
        assert!(!path.exists());
        assert_eq!(std::fs::read(&neighbor).unwrap(), neighbor_bytes);
    }

    #[test]
    fn runtime_display_edit_rejects_damaged_files_without_touching_disk_or_cache() {
        use crate::perf_profile::ScalingMode;
        use std::io::ErrorKind;

        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let app = 25;
        let neighbor_app = 26;
        let path = config_path_in(base, app);
        let neighbor = config_path_in(base, neighbor_app);
        let cached = PerGameDisplayPreferences {
            proton_driver: Some(ProtonWaylandPreference::PreferWayland),
            scaling: Some(ScalingMode::Fit),
            ..Default::default()
        };
        save_runtime_display_to(base, neighbor_app, &AppRuntimeConfig::default(), cached)
            .unwrap();
        let neighbor_bytes = std::fs::read(&neighbor).unwrap();
        let mut oversized = br#"{"compat_tool":"example-tool","wine_version":"11.0"}"#.to_vec();
        oversized.resize(MAX_CONFIG_BYTES as usize + 1, b' '); // Valid JSON, invalid size.
        let cases = [
            ("truncated", br#"{"compat_tool":"example-tool","wine_version":"11.0""#.to_vec()),
            ("oversized", oversized),
            ("wrong type", br#"{"compat_tool":42,"wine_version":"11.0"}"#.to_vec()),
            ("invalid UTF-8", vec![0xff, 0xfe, b'{']),
        ];
        for (label, original) in cases {
            std::fs::write(&path, &original).unwrap();
            assert_eq!(load_runtime_display_from(base, app), Default::default(), "{label}");
            for (had_cache_entry, reset) in [(true, false), (true, true), (false, false)] {
                let mut cache = BTreeMap::from([(neighbor_app, cached)]);
                if had_cache_entry {
                    cache.insert(app, cached);
                }
                let before = cache.clone();
                let mut applied = false;
                let error = edit_display_file(base, app, &mut cache, |display| {
                    applied = true;
                    *display = if reset {
                        PerGameDisplayPreferences::default()
                    } else {
                        PerGameDisplayPreferences { scaling: Some(ScalingMode::Fit), ..Default::default() }
                    };
                })
                .unwrap_err();
                assert_eq!(error.kind(), ErrorKind::InvalidData, "{label}");
                assert!(!applied, "{label} reached the editor");
                assert_eq!(cache, before, "{label} changed cache");
                assert_eq!(std::fs::read(&path).unwrap(), original, "{label} changed bytes");
            }
            let error = reset_compat_preference_in(base, app).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidData, "{label}");
            assert_eq!(std::fs::read(&path).unwrap(), original, "{label} reset deleted bytes");
        }
        assert_eq!(std::fs::read(&neighbor).unwrap(), neighbor_bytes);
        assert_eq!(std::fs::read_dir(base.join("app-config")).unwrap().count(), 2);
    }

    #[test]
    fn runtime_display_edit_creates_missing_and_preserves_valid_envelope() {
        use crate::perf_profile::ScalingMode;
        use ProtonWaylandPreference::{PreferWayland, UseXwayland};

        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let app = 28;
        let path = config_path_in(base, app);
        let mut cache = BTreeMap::new();
        assert!(!path.exists());
        edit_display_file(base, app, &mut cache, |display| display.scaling = Some(ScalingMode::Fit))
            .unwrap();
        let first = read_runtime_file_inner(&path, true).unwrap();
        assert_eq!(first.runtime, AppRuntimeConfig::default());
        assert_eq!(first.display.scaling, Some(ScalingMode::Fit));
        assert_eq!(cache.get(&app), Some(&first.display));

        let original = RuntimeFile {
            runtime: AppRuntimeConfig {
                compat_tool: Some("example-tool".into()),
                resolution_override: Some("1280x720".into()),
                arm_guest_steamclient: true,
                ..Default::default()
            },
            wine_version: Some("11.0".into()),
            display: PerGameDisplayPreferences {
                proton_driver: Some(UseXwayland),
                fex_driver: Some(PreferWayland),
                prefer_direct_scanout: Some(false),
                ..Default::default()
            },
        };
        let mut bytes = vec![0xef, 0xbb, 0xbf];
        bytes.extend(serde_json::to_vec(&original).unwrap());
        bytes.resize(MAX_CONFIG_BYTES as usize, b' '); // Accept the exact inclusive bound with BOM.
        std::fs::write(&path, bytes).unwrap();
        edit_display_file(base, app, &mut cache, |display| display.scaling = Some(ScalingMode::Fit))
            .unwrap();
        let saved = read_runtime_file_inner(&path, true).unwrap();
        assert_eq!(saved.runtime, original.runtime);
        assert_eq!(saved.wine_version, original.wine_version);
        assert_eq!(
            saved.display,
            PerGameDisplayPreferences { scaling: Some(ScalingMode::Fit), ..original.display }
        );
        assert_eq!(cache.get(&app), Some(&saved.display));
        assert_eq!(load_runtime_display_from(base, app), (saved.runtime, saved.display));
    }

    #[cfg(windows)]
    #[test]
    fn failed_atomic_replace_keeps_previous_snapshot_and_cleans_temporary_file() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let cfg = AppRuntimeConfig { resolution_override: Some("1280x720".into()), ..Default::default() };
        let original = PerGameDisplayPreferences { prefer_direct_scanout: Some(false), ..Default::default() };
        save_runtime_display_to(base, 19, &cfg, original).unwrap();
        let path = config_path_in(base, 19);
        let bytes = std::fs::read(&path).unwrap();
        // Permit reads/writes but not rename/delete of this synthetic target.
        let handle = std::fs::OpenOptions::new().read(true).share_mode(3).open(&path).unwrap();
        let changed = PerGameDisplayPreferences { prefer_direct_scanout: Some(true), ..original };
        assert!(save_runtime_display_to(base, 19, &cfg, changed).is_err());
        drop(handle);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(load_runtime_display_from(base, 19), (cfg, original));
        assert_eq!(std::fs::read_dir(base.join("app-config")).unwrap().count(), 1);
    }

    #[test]
    fn w127_wine_version_survives_legacy_edits_and_clears_only_its_own_field() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let id = 110;
        let kept = AppRuntimeConfig { compat_tool: Some("explicit-arm64-host".into()), ..Default::default() };
        let path = config_path_in(base, id);
        update_file_checked(base, id, |file| { file.wine_version = Some("11.0".into()); Ok(()) }).unwrap();
        save_to(base, id, &kept).unwrap();
        assert_eq!(read_runtime_file_inner(&path, true).unwrap().wine_version.as_deref(), Some("11.0"));
        let original = std::fs::read(&path).unwrap();
        assert!(update_file_checked(base, id, |_| Err(std::io::ErrorKind::InvalidData.into())).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        update_file_checked(base, id, |file| { file.wine_version = None; Ok(()) }).unwrap();
        assert_eq!(load_from(base, id), kept);
        assert!(!std::fs::read_to_string(&path).unwrap().contains("wine_version"));
        assert!(!config_path_in(base, id + 1).exists());
    }

    #[test]
    fn w127_unknown_and_malformed_wine_are_not_a_silent_default() {
        let malformed: RuntimeFile = serde_json::from_str(r#"{"wine_version":42}"#).unwrap();
        assert_eq!(malformed.wine_version.as_deref(), Some(""));
        let tmp = tempfile::tempdir().unwrap();
        let path = config_path_in(tmp.path(), 10);
        assert!(read_runtime_file_inner(&path, true).unwrap().wine_version.is_none());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{").unwrap();
        assert!(read_runtime_file_inner(&path, true).is_err());
    }

    #[test]
    fn distinct_legacy_and_display_updates_do_not_lose_either_field() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let cfg = AppRuntimeConfig { resolution_override: Some("1600x900".into()), ..Default::default() };
        let display = PerGameDisplayPreferences { prefer_direct_scanout: Some(true), ..Default::default() };
        std::thread::scope(|scope| {
            scope.spawn(|| { for _ in 0..8 { save_to(base, 45, &cfg).unwrap(); } });
            scope.spawn(|| { for _ in 0..8 { update_file(base, 45, |f| f.display = display).unwrap(); } });
        });
        assert_eq!(load_runtime_display_from(base, 45), (cfg, display));
        assert_eq!(std::fs::read_dir(base.join("app-config")).unwrap().count(), 1);
    }

    #[test]
    fn per_app_config_persists_locally_and_never_touches_steam_config() {
        let tmp = tempfile::tempdir().unwrap();
        let aurora_cfg = tmp.path().join("aurora");
        let steam_cfg = tmp.path().join("steam/config/config.vdf");
        std::fs::create_dir_all(steam_cfg.parent().unwrap()).unwrap();
        std::fs::write(&steam_cfg, "\"InstallConfigStore\" {}").unwrap();

        // Unconfigured app defaults cleanly (auto tool, guest DLL OFF).
        let initial = load_from(&aurora_cfg, 1145360);
        assert_eq!(initial, AppRuntimeConfig::default());
        assert!(initial.compat_tool.is_none());
        assert!(!initial.arm_guest_steamclient);

        // Save per-game Wine Cellar tool + opt-in toggle.
        let custom = AppRuntimeConfig {
            schema: SCHEMA_VERSION,
            compat_tool: Some("  WC-Proton-GE-10  ".into()),
            arm_guest_steamclient: true,
            prefer_wayland_proton: false,
            resolution_override: None,
            apply_resolution_to_internal: false,
        };
        save_to(&aurora_cfg, 1145360, &custom).unwrap();
        let file = config_path_in(&aurora_cfg, 1145360);
        assert!(file.is_file());

        let loaded = load_from(&aurora_cfg, 1145360);
        assert_eq!(loaded.compat_tool.as_deref(), Some("WC-Proton-GE-10"));
        assert!(loaded.arm_guest_steamclient);

        // Other apps stay isolated at safe defaults.
        assert_eq!(load_from(&aurora_cfg, 620), AppRuntimeConfig::default());

        // Resetting to defaults cleans up the per-app file.
        save_to(&aurora_cfg, 1145360, &AppRuntimeConfig::default()).unwrap();
        assert!(!file.exists());

        // Steam's global config.vdf was never modified.
        assert_eq!(std::fs::read_to_string(&steam_cfg).unwrap(), "\"InstallConfigStore\" {}");
    }

    #[test]
    fn armada_libexec_validates_without_rewriting_or_weakening_legacy_paths() {
        const SYSTEM: &str = "/usr/libexec/armada/armada-game-launch";
        // Legacy strict-mode behavior (AURORA_DECKY_STRICT_CONSENT=1).
        let strict = |raw: &str| validate_per_game_launch_options_with_strict(raw, true);
        let only = strict(&format!("{SYSTEM} %command%")).unwrap();
        assert_eq!(only.wrapper, [SYSTEM]);
        for (engine, canonical) in [("lsfg-vk", "/usr/bin/lsfg-vk"), ("vela", "/usr/bin/vela")] {
            let raw = format!(r#"MANGOHUD=1 {SYSTEM} {engine} %command% "slot two""#);
            let prepared = strict(&raw).unwrap();
            assert_eq!(prepared.wrapper, [SYSTEM, canonical]);
            assert_eq!(prepared.args, ["slot two"]);
            assert!(prepared.env.contains(&("MANGOHUD".into(), "1".into())));
        }
        assert_eq!(canonical_safe_wrapper("armada-run"), Some(("armada", "/usr/bin/armada-run")));
        for bad in ["armada-game-launch", "/tmp/armada-game-launch",
                    "/usr/libexec/armada/../armada/armada-game-launch"] {
            assert!(canonical_safe_wrapper(bad).is_none());
            assert!(strict(&format!("{bad} %command%")).is_err());
        }
    }

    #[test]
    fn strict_consent_setting_matches_decky_consent_switch() {
        use std::ffi::OsStr;
        assert!(!strict_consent_from_setting(None));
        for loose in ["0", "false"] {
            assert!(!strict_consent_from_setting(Some(OsStr::new(loose))), "{loose}");
        }
        for strict in ["1", "true", "anything-else"] {
            assert!(strict_consent_from_setting(Some(OsStr::new(strict))), "{strict}");
        }
    }

    #[test]
    fn strict_consent_keeps_the_legacy_seven_word_wrapper_allowlist() {
        for raw in [
            "vela-launch %command%",
            "~/.local/share/vela/bin/vela-launch %command%",
            "gamescope %command%",
            "/home/armada/mods/wrap.sh --fast %command%",
            "LD_PRELOAD=/tmp/hook.so %command%",
        ] {
            assert!(
                validate_per_game_launch_options_with_strict(raw, true).is_err(),
                "{raw}"
            );
        }
        // The original allowlisted wrappers and conflict rule are unchanged.
        assert!(validate_per_game_launch_options_with_strict(
            "/usr/libexec/armada/armada-game-launch gamemoderun %command%",
            true,
        )
        .is_ok());
        assert!(validate_per_game_launch_options_with_strict("lsfg-vk vela %command%", true).is_err());
    }

    #[test]
    fn default_mode_accepts_vela_launch_and_arbitrary_wrappers() {
        let home = Some("/home/fixture");
        let sora = "~/.local/share/vela/bin/vela-launch /usr/libexec/armada/armada-game-launch %command% -novid";
        let parsed = validate_per_game_launch_options_default(sora, home).unwrap();
        assert_eq!(
            parsed.wrapper,
            [
                "/home/fixture/.local/share/vela/bin/vela-launch",
                "/usr/libexec/armada/armada-game-launch",
            ]
        );
        assert_eq!(parsed.args, ["-novid"]);

        let gamescope = validate_per_game_launch_options_default(
            "gamescope -W 1920 -H 1080 -- %command% --fullscreen",
            home,
        )
        .unwrap();
        assert_eq!(
            gamescope.wrapper,
            ["gamescope", "-W", "1920", "-H", "1080", "--"]
        );
        assert_eq!(gamescope.args, ["--fullscreen"]);

        let custom = validate_per_game_launch_options_default(
            "/home/armada/.local/share/mods/wrapper.sh --fast %command%",
            home,
        )
        .unwrap();
        assert_eq!(
            custom.wrapper,
            ["/home/armada/.local/share/mods/wrapper.sh", "--fast"]
        );

        let env = validate_per_game_launch_options_default(
            "LD_PRELOAD=/tmp/hook.so PATH=/tmp/bin ENABLE_VELA=1 %command%",
            home,
        )
        .unwrap();
        assert!(env.env.contains(&("LD_PRELOAD".into(), "/tmp/hook.so".into())));
        assert!(env.env.contains(&("PATH".into(), "/tmp/bin".into())));
        // The mode is explicit: the same input is accepted only by the default policy.
        assert!(validate_per_game_launch_options_with_strict("gamescope %command%", true).is_err());
        assert!(validate_per_game_launch_options_with_strict("gamescope %command%", false).is_ok());
    }

    #[test]
    fn default_mode_keeps_only_the_three_hard_guards() {
        let home = Some("/home/fixture");
        // 1. NUL and control characters.
        for raw in [
            "foo\0bar %command%",
            "foo\u{1}bar %command%",
            "ENABLE_VELA=1\n%command%",
        ] {
            assert!(validate_per_game_launch_options_default(raw, home).is_err(), "{raw:?}");
        }
        // 2. Steam / steamwebhelper recursion.
        for raw in [
            "steam %command%",
            "/usr/bin/steamwebhelper %command%",
            "env steam %command%",
            "/usr/bin/steam.sh %command%",
        ] {
            assert!(validate_per_game_launch_options_default(raw, home).is_err(), "{raw}");
        }
        // 3. LSFG + Vela frame-generation conflict, from env or wrapper names.
        for raw in [
            "ENABLE_LSFG_VK=1 ENABLE_VELA=1 %command%",
            "lsfg-vk vela %command%",
            "env DISABLE_LSFG_SGSR=0 ENABLE_VELA=1 %command%",
            "lsfg-vk ~/.local/share/vela/bin/vela-launch %command%",
            "lsfg-vk /usr/bin/vela-run %command%",
        ] {
            assert!(validate_per_game_launch_options_default(raw, home).is_err(), "{raw}");
        }
        // A single frame-generation engine is not a conflict.
        assert!(validate_per_game_launch_options_default(
            "~/.local/share/vela/bin/vela-launch %command%",
            home,
        )
        .is_ok());
        assert!(validate_per_game_launch_options_default("lsfg-vk %command%", home).is_ok());
    }

    #[test]
    fn malformed_or_legacy_config_defaults_guest_dll_off() {
        let tmp = tempfile::tempdir().unwrap();
        let path = config_path_in(tmp.path(), 730);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();

        // Missing field defaults to OFF.
        std::fs::write(&path, r#"{"compat_tool":"proton_11-arm64"}"#).unwrap();
        let partial = load_from(tmp.path(), 730);
        assert_eq!(partial.compat_tool.as_deref(), Some("proton_11-arm64"));
        assert!(!partial.arm_guest_steamclient);

        // Corrupt JSON falls back safely to defaults (OFF).
        std::fs::write(&path, b"{not valid json").unwrap();
        assert_eq!(load_from(tmp.path(), 730), AppRuntimeConfig::default());

        // Control characters in compat_tool are stripped safely.
        let bad = AppRuntimeConfig {
            schema: SCHEMA_VERSION,
            compat_tool: Some("proton\0bad".into()),
            arm_guest_steamclient: false,
            prefer_wayland_proton: false,
            resolution_override: None,
            apply_resolution_to_internal: false,
        };
        assert_eq!(bad.sanitized().compat_tool, None);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_per_app_config_is_refused() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside.json");
        std::fs::write(&outside, r#"{"arm_guest_steamclient":true,"compat_tool":"evil"}"#).unwrap();
        let path = config_path_in(tmp.path(), 440);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink(&outside, &path).unwrap();

        assert_eq!(load_from(tmp.path(), 440), AppRuntimeConfig::default());
        assert!(
            save_to(
                tmp.path(),
                440,
                &AppRuntimeConfig {
                    schema: SCHEMA_VERSION,
                    compat_tool: Some("proton_11-arm64".into()),
                    arm_guest_steamclient: false,
                    prefer_wayland_proton: false,
                    resolution_override: None,
                    apply_resolution_to_internal: false,
                },
            )
            .is_err()
        );
        assert!(save_to(tmp.path(), 440, &AppRuntimeConfig::default()).is_err());
    }

    #[test]
    fn default_off_guest_dll_safety_and_drm_anticheat_blocks() {
        let tools = sample_tools();
        let default_cfg = AppRuntimeConfig::default();
        let opted_in = AppRuntimeConfig {
            schema: SCHEMA_VERSION,
            compat_tool: None,
            arm_guest_steamclient: true,
            prefer_wayland_proton: false,
            resolution_override: None,
            apply_resolution_to_internal: false,
        };

        // 1a. ARM64 auto-activation: clean Windows x64 with verified sibling DLL pair
        // reports Active even when per-game opt-in is false (matching verified_arm_guest_dll()).
        let res_arm64_auto = resolve_runtime(
            &ResolveInput {
                binary: BinaryKind::WindowsX64ViaProtonFex,
                has_native_build: false,
                has_windows_build: true,
                config: &default_cfg,
                global_proton: None,
                discovered_tools: &tools,
                steam_default_tool: None,
                steam_forced_tool: false,
                has_steam_drm: false,
                anti_cheat: None,
                verified_guest_pair_present: true,
            },
            true,
        );
        assert_eq!(res_arm64_auto.guest_steamclient, GuestSteamclientState::Active);
        assert!(res_arm64_auto.guest_steamclient.is_active());

        // 1b. Without verified DLL pair (or on non-ARM64 without opt-in), default stays Off.
        let res_default_missing = resolve_runtime(
            &ResolveInput {
                binary: BinaryKind::WindowsX64ViaProtonFex,
                has_native_build: false,
                has_windows_build: true,
                config: &default_cfg,
                global_proton: None,
                discovered_tools: &tools,
                steam_default_tool: None,
                steam_forced_tool: false,
                has_steam_drm: false,
                anti_cheat: None,
                verified_guest_pair_present: false,
            },
            true,
        );
        assert_eq!(res_default_missing.guest_steamclient, GuestSteamclientState::Off);
        assert!(!res_default_missing.guest_steamclient.is_active());

        let res_non_arm64_default = resolve_runtime(
            &ResolveInput {
                binary: BinaryKind::WindowsX64ViaProtonFex,
                has_native_build: false,
                has_windows_build: true,
                config: &default_cfg,
                global_proton: None,
                discovered_tools: &tools,
                steam_default_tool: None,
                steam_forced_tool: false,
                has_steam_drm: false,
                anti_cheat: None,
                verified_guest_pair_present: true,
            },
            false,
        );
        assert_eq!(res_non_arm64_default.guest_steamclient, GuestSteamclientState::Off);
        assert!(!res_non_arm64_default.guest_steamclient.is_active());

        // 2. Opted in + Steam DRM: MUST stay blocked (never bypasses DRM).
        let res_drm = resolve_runtime(
            &ResolveInput {
                binary: BinaryKind::WindowsX64ViaProtonFex,
                has_native_build: false,
                has_windows_build: true,
                config: &opted_in,
                global_proton: None,
                discovered_tools: &tools,
                steam_default_tool: None,
                steam_forced_tool: false,
                has_steam_drm: true,
                anti_cheat: None,
                verified_guest_pair_present: true,
            },
            true,
        );
        assert_eq!(res_drm.guest_steamclient, GuestSteamclientState::BlockedDrm);
        assert!(res_drm.guest_steamclient.is_blocked());
        assert!(!res_drm.guest_steamclient.is_active());

        // 3. Opted in + Anti-cheat: MUST stay blocked (never bypasses anti-cheat).
        let res_ac = resolve_runtime(
            &ResolveInput {
                binary: BinaryKind::WindowsX64ViaProtonFex,
                has_native_build: false,
                has_windows_build: true,
                config: &opted_in,
                global_proton: None,
                discovered_tools: &tools,
                steam_default_tool: None,
                steam_forced_tool: false,
                has_steam_drm: false,
                anti_cheat: Some("Easy Anti-Cheat"),
                verified_guest_pair_present: true,
            },
            true,
        );
        assert_eq!(
            res_ac.guest_steamclient,
            GuestSteamclientState::BlockedAntiCheat("Easy Anti-Cheat".into())
        );
        assert!(res_ac.guest_steamclient.is_blocked());

        // 4. Opted in + Native ARM64: NotApplicable.
        let res_native = resolve_runtime(
            &ResolveInput {
                binary: BinaryKind::NativeArm64,
                has_native_build: true,
                has_windows_build: false,
                config: &opted_in,
                global_proton: None,
                discovered_tools: &tools,
                steam_default_tool: None,
                steam_forced_tool: false,
                has_steam_drm: false,
                anti_cheat: None,
                verified_guest_pair_present: true,
            },
            true,
        );
        assert_eq!(res_native.guest_steamclient, GuestSteamclientState::NotApplicable);

        // 5. Opted in + clean Windows x64 + missing DLL pair: fails closed to MissingVerifiedPair.
        let res_missing = resolve_runtime(
            &ResolveInput {
                binary: BinaryKind::WindowsX64ViaProtonFex,
                has_native_build: false,
                has_windows_build: true,
                config: &opted_in,
                global_proton: None,
                discovered_tools: &tools,
                steam_default_tool: None,
                steam_forced_tool: false,
                has_steam_drm: false,
                anti_cheat: None,
                verified_guest_pair_present: false,
            },
            true,
        );
        assert_eq!(res_missing.guest_steamclient, GuestSteamclientState::MissingVerifiedPair);
        assert!(!res_missing.guest_steamclient.is_active());

        // 6. Opted in + clean Windows x64 + verified DLL pair present: Active!
        let res_active = resolve_runtime(
            &ResolveInput {
                binary: BinaryKind::WindowsX64ViaProtonFex,
                has_native_build: false,
                has_windows_build: true,
                config: &opted_in,
                global_proton: None,
                discovered_tools: &tools,
                steam_default_tool: None,
                steam_forced_tool: false,
                has_steam_drm: false,
                anti_cheat: None,
                verified_guest_pair_present: true,
            },
            true,
        );
        assert_eq!(res_active.guest_steamclient, GuestSteamclientState::Active);
        assert!(res_active.guest_steamclient.is_active());
    }

    #[test]
    fn verified_guest_pair_requires_valid_32_and_64_bit_pe_dlls() {
        let tmp = tempfile::tempdir().unwrap();
        let dll32 = tmp.path().join(GUEST_DLL_NAMES[0]);
        let dll64 = tmp.path().join(GUEST_DLL_NAMES[1]);

        assert!(verified_guest_pair_in(tmp.path()).is_none());

        // Only 64-bit present -> rejected (must have complete 32/64 pair).
        std::fs::write(&dll64, sample_pe_dll(64, true, true)).unwrap();
        assert!(verified_guest_pair_in(tmp.path()).is_none());

        // Swapped bitness (64-bit written as 32-bit) -> rejected.
        std::fs::write(&dll32, sample_pe_dll(64, true, true)).unwrap();
        assert!(verified_guest_pair_in(tmp.path()).is_none());

        // Non-DLL executable -> rejected.
        std::fs::write(&dll32, sample_pe_dll(32, false, true)).unwrap();
        assert!(verified_guest_pair_in(tmp.path()).is_none());

        // Missing executable section -> rejected.
        std::fs::write(&dll32, sample_pe_dll(32, true, false)).unwrap();
        assert!(verified_guest_pair_in(tmp.path()).is_none());

        // Valid 32-bit + 64-bit DLL pair -> accepted!
        std::fs::write(&dll32, sample_pe_dll(32, true, true)).unwrap();
        let pair = verified_guest_pair_in(tmp.path()).expect("valid 32/64 guest pair");
        assert_eq!(pair, (dll32, dll64));
    }

    #[test]
    fn runtime_resolution_handles_auto_proton_wine_cellar_and_missing_pins() {
        let tools = sample_tools();

        // Auto on ARM64 prefers native ARM64 Proton over x86 Proton.
        let win_auto = resolve_runtime(
            &ResolveInput {
                binary: BinaryKind::WindowsX64ViaProtonFex,
                has_native_build: false,
                has_windows_build: true,
                config: &AppRuntimeConfig::default(),
                global_proton: None,
                discovered_tools: &tools,
                steam_default_tool: None,
                steam_forced_tool: false,
                has_steam_drm: false,
                anti_cheat: None,
                verified_guest_pair_present: false,
            },
            true,
        );
        assert_eq!(
            win_auto.effective,
            EffectiveRuntime::WindowsViaProton {
                tool_name: "proton_11-arm64".into(),
                tool_display: "Proton 11.0 (ARM64)".into(),
                is_64bit: Some(true),
            }
        );
        assert!(win_auto.selected_tool_valid);

        // Explicit Wine Cellar tool pin resolves directly.
        let wc_cfg = AppRuntimeConfig {
            schema: SCHEMA_VERSION,
            compat_tool: Some("WC-Proton-GE-10".into()),
            arm_guest_steamclient: false,
            prefer_wayland_proton: false,
            resolution_override: None,
            apply_resolution_to_internal: false,
        };
        let win_wc = resolve_runtime(
            &ResolveInput {
                binary: BinaryKind::WindowsX64ViaProtonFex,
                has_native_build: false,
                has_windows_build: true,
                config: &wc_cfg,
                global_proton: None,
                discovered_tools: &tools,
                steam_default_tool: None,
                steam_forced_tool: false,
                has_steam_drm: false,
                anti_cheat: None,
                verified_guest_pair_present: false,
            },
            true,
        );
        assert_eq!(
            win_wc.effective,
            EffectiveRuntime::WindowsViaProton {
                tool_name: "WC-Proton-GE-10".into(),
                tool_display: "Wine Cellar GE-Proton 10".into(),
                is_64bit: Some(true),
            }
        );

        // Missing explicit pin does NOT silently fall back.
        let stale_cfg = AppRuntimeConfig {
            schema: SCHEMA_VERSION,
            compat_tool: Some("Removed-Proton".into()),
            arm_guest_steamclient: false,
            prefer_wayland_proton: false,
            resolution_override: None,
            apply_resolution_to_internal: false,
        };
        let win_stale = resolve_runtime(
            &ResolveInput {
                binary: BinaryKind::WindowsX64ViaProtonFex,
                has_native_build: false,
                has_windows_build: true,
                config: &stale_cfg,
                global_proton: None,
                discovered_tools: &tools,
                steam_default_tool: None,
                steam_forced_tool: false,
                has_steam_drm: false,
                anti_cheat: None,
                verified_guest_pair_present: false,
            },
            true,
        );
        assert!(matches!(win_stale.effective, EffectiveRuntime::Unavailable { .. }));
        assert!(!win_stale.selected_tool_valid);

        // Linux x86-64 game resolves to LinuxViaFex { is_64bit: true }.
        let fex_linux = resolve_runtime(
            &ResolveInput {
                binary: BinaryKind::LinuxX86_64ViaFex,
                has_native_build: true,
                has_windows_build: false,
                config: &AppRuntimeConfig::default(),
                global_proton: None,
                discovered_tools: &tools,
                steam_default_tool: None,
                steam_forced_tool: false,
                has_steam_drm: false,
                anti_cheat: None,
                verified_guest_pair_present: false,
            },
            true,
        );
        assert_eq!(fex_linux.effective, EffectiveRuntime::LinuxViaFex { is_64bit: true });
        assert!(fex_linux.selected_tool_valid);

        // Legacy proton11_arm64 alias resolves cleanly.
        let alias_cfg = AppRuntimeConfig {
            schema: SCHEMA_VERSION,
            compat_tool: Some("proton11_arm64".into()),
            arm_guest_steamclient: false,
            prefer_wayland_proton: false,
            resolution_override: None,
            apply_resolution_to_internal: false,
        };
        let alias_res = resolve_runtime(
            &ResolveInput {
                binary: BinaryKind::WindowsX64ViaProtonFex,
                has_native_build: false,
                has_windows_build: true,
                config: &alias_cfg,
                global_proton: None,
                discovered_tools: &tools,
                steam_default_tool: None,
                steam_forced_tool: false,
                has_steam_drm: false,
                anti_cheat: None,
                verified_guest_pair_present: false,
            },
            true,
        );
        assert!(matches!(
            alias_res.effective,
            EffectiveRuntime::WindowsViaProton { ref tool_name, .. } if tool_name == "proton_11-arm64"
        ));
    }

    #[cfg(unix)]
    #[test]
    fn wave5_linked_config_directory_cannot_redirect_load_save_or_reset() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let bytes = br#"{"schema":1,"compat_tool":"test-tool"}"#;
        let protected = outside.path().join("123.json");
        std::fs::write(&protected, bytes).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("app-config")).unwrap();
        let defaults = AppRuntimeConfig::default();
        assert_eq!(load_from(root.path(), 123), defaults);
        let cfg = AppRuntimeConfig { arm_guest_steamclient: true, ..defaults.clone() };
        assert!(save_to(root.path(), 123, &cfg).is_err());
        assert!(save_to(root.path(), 123, &defaults).is_err());
        assert_eq!(std::fs::read(protected).unwrap(), bytes);
    }

    #[test]
    fn wave5_missing_translator_is_a_local_runtime_fault() {
        let d = classify_launch_error_core("No active i386 Linux handler matches this game. Check FEX or another 32-bit translator.");
        assert_eq!(d.fault, OrdinaryLaunchFault::MissingCompatTool);
        assert!(d.recovery.contains("FEX"));
        assert!(!d.should_request_steam_handoff && !d.may_start_steam_or_host);
    }

    #[test]
    fn corrupt_oversized_and_wrong_typed_configs_fail_safe_without_affecting_other_apps() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let path_a = config_path_in(base, 730);
        std::fs::create_dir_all(path_a.parent().unwrap()).unwrap();

        let neighbor = AppRuntimeConfig {
            schema: SCHEMA_VERSION,
            compat_tool: Some("proton_11-arm64".into()),
            arm_guest_steamclient: true,
            prefer_wayland_proton: false,
            resolution_override: None,
            apply_resolution_to_internal: false,
        };
        save_to(base, 570, &neighbor).unwrap();
        assert_eq!(load_from(base, 570), neighbor);

        let mut invalid_cases: Vec<(&str, Vec<u8>)> = vec![
            ("empty", Vec::new()),
            ("whitespace", b"  \n\t ".to_vec()),
            ("truncated", b"{\"compat_tool\":\"proton_11-arm64\"".to_vec()),
            (
                "wrong field type",
                b"{\"compat_tool\":123,\"arm_guest_steamclient\":true}".to_vec(),
            ),
            ("array root", b"[1,2,3]".to_vec()),
            ("null root", b"null".to_vec()),
            ("trailing garbage", b"{\"compat_tool\":\"proton_11-arm64\"} trailing".to_vec()),
            ("invalid utf-8", vec![0xff, 0xfe, 0x00, 0x7b]),
            ("oversized", vec![b' '; MAX_CONFIG_BYTES as usize + 1]),
        ];
        for (label, bytes) in invalid_cases.drain(..) {
            std::fs::write(&path_a, &bytes).unwrap();
            assert_eq!(load_from(base, 730), AppRuntimeConfig::default(), "case: {label}");
        }

        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice(br#"{"schema":999,"compat_tool":" @NATIVE ","arm_guest_steamclient":true}"#);
        std::fs::write(&path_a, &bom).unwrap();
        let loaded = load_from(base, 730);
        assert_eq!(loaded.schema, SCHEMA_VERSION);
        assert_eq!(loaded.compat_tool.as_deref(), Some(NATIVE));
        assert!(loaded.arm_guest_steamclient);

        // A directory where the JSON file should be also fails safe.
        let dir_path = config_path_in(base, 731);
        std::fs::create_dir_all(&dir_path).unwrap();
        assert_eq!(load_from(base, 731), AppRuntimeConfig::default());

        // App 0 never reads or writes a per-app file; the valid neighbor is untouched.
        assert_eq!(load_from(base, 0), AppRuntimeConfig::default());
        assert!(save_to(base, 0, &neighbor).is_err());
        assert_eq!(load_from(base, 570), neighbor);
    }

    #[test]
    fn tool_name_sanitization_and_alias_matching_handle_edge_cases() {
        assert_eq!(sanitize_tool_name(None), None);
        assert_eq!(sanitize_tool_name(Some("   ")), None);
        assert_eq!(sanitize_tool_name(Some("proton\0bad")), None);
        assert_eq!(sanitize_tool_name(Some(&"x".repeat(257))), None);
        assert_eq!(
            sanitize_tool_name(Some(&format!("  {}  ", "x".repeat(256)))).map(|s| s.len()),
            Some(256)
        );
        assert_eq!(sanitize_tool_name(Some(" @NATIVE ")).as_deref(), Some(NATIVE));
        assert_eq!(sanitize_tool_name(Some("@Proton")).as_deref(), Some(DEFAULT_PROTON));
        assert_eq!(
            sanitize_tool_name(Some("  WC-Proton-10  ")).as_deref(),
            Some("WC-Proton-10")
        );

        let clean = AppRuntimeConfig {
            schema: 42,
            compat_tool: Some("@NATIVE".into()),
            arm_guest_steamclient: true,
            prefer_wayland_proton: false,
            resolution_override: None,
            apply_resolution_to_internal: false,
        }
        .sanitized();
        assert_eq!(clean.schema, SCHEMA_VERSION);
        assert_eq!(clean.compat_tool.as_deref(), Some(NATIVE));
        assert!(clean.arm_guest_steamclient);
        assert!(!clean.is_default());
        assert!(AppRuntimeConfig::default().sanitized().is_default());

        assert!(tool_name_matches("proton11_arm64", "proton_11-arm64"));
        assert!(tool_name_matches(" PROTON_11_ARM64 ", "proton-11-arm64"));
        assert!(tool_name_matches("proton_experimental_arm64", "proton-experimental-arm64"));
        assert!(tool_name_matches("4628740", "proton_11-arm64"));
        assert!(tool_name_matches("4628710", "proton_11"));
        assert!(tool_name_matches("1493710", "proton_experimental"));
        assert!(tool_name_matches("4427310", "proton-experimental-arm64"));
        assert!(!tool_name_matches("proton_11", "proton_11-arm64"));
        assert!(!tool_name_matches("proton_11-arm64", "proton_11"));
        assert!(!tool_name_matches("", "proton_11"));
        assert!(!tool_name_matches("proton_11", "  "));
    }

    #[test]
    fn discovery_ordering_is_deterministic_and_wine_cellar_entries_sorted() {
        let raw = vec![
            tool("wc-b", "Wine Cellar 10", CompatToolOrigin::WineCellar, true),
            tool("proton_11", "Proton 11", CompatToolOrigin::ValveProton, false),
            tool("custom-a", "Custom A", CompatToolOrigin::CustomCompatTool, false),
            tool("wc-a", "Wine Cellar 9", CompatToolOrigin::WineCellar, true),
            tool(" @native ", "reserved", CompatToolOrigin::ValveProton, true),
            tool("bad\x07name", "control char", CompatToolOrigin::CustomCompatTool, true),
            tool("wc-a", "Wine Cellar 9 duplicate", CompatToolOrigin::WineCellar, true),
            tool("proton_11", "Proton 11 ARM64", CompatToolOrigin::ValveProton, true),
            tool("wc-empty", " \x01 ", CompatToolOrigin::WineCellar, true),
        ];
        let ordered = order_discovered_tools(raw.clone());
        assert_eq!(
            ordered.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            vec!["proton_11", "proton_11", "custom-a", "wc-a", "wc-a", "wc-b", "wc-empty"]
        );
        assert_eq!(ordered[0].display, "Proton 11");
        assert_eq!(ordered[3].display, "Wine Cellar 9");
        assert_eq!(ordered[6].display, "wc-empty");
        assert_eq!(named_compat_tool_eligibility(&ordered, "proton_11", true),
            Err(CompatToolEligibilityError::Ambiguous));
        assert!(ordered.iter().all(|t| !t.name.contains('\x07') && t.name.as_str() != NATIVE));

        let mut reversed = raw;
        reversed.reverse();
        assert_eq!(order_discovered_tools(reversed), ordered);
        assert!(order_discovered_tools(Vec::<DiscoveredTool>::new()).is_empty());

        let tools = vec![
            tool("proton_11-arm64", "Proton 11 ARM64", CompatToolOrigin::ValveProton, true),
            tool("proton-experimental-arm64", "Proton Exp ARM64", CompatToolOrigin::ValveProton, true),
            tool("proton_11", "Proton 11", CompatToolOrigin::ValveProton, false),
            tool("proton_experimental", "Proton Exp", CompatToolOrigin::ValveProton, false),
        ];
        for alias in ["proton11_arm64", "proton_11_arm64", "proton-11-arm64", "proton_11-arm64", "4628740"] {
            assert_eq!(
                find_discovered(&tools, alias).map(|t| t.name.as_str()),
                Some("proton_11-arm64"),
                "alias: {alias}"
            );
        }
        for alias in [
            "proton_experimental_arm64",
            "proton_experimental-arm64",
            "proton-experimental-arm64",
            "protonexperimental_arm64",
            "4427310",
        ] {
            assert_eq!(
                find_discovered(&tools, alias).map(|t| t.name.as_str()),
                Some("proton-experimental-arm64"),
                "alias: {alias}"
            );
        }
        assert_eq!(find_discovered(&tools, "4628710").map(|t| t.name.as_str()), Some("proton_11"));
        assert_eq!(
            find_discovered(&tools, "1493710").map(|t| t.name.as_str()),
            Some("proton_experimental")
        );
        assert_eq!(find_discovered(&tools, "proton_11").map(|t| t.name.as_str()), Some("proton_11"));
        assert_eq!(find_discovered(&tools, "@native"), None);
        assert_eq!(find_discovered(&tools, "  "), None);
    }

    #[test]
    fn w41_compatibility_attests_native_elf_not_label_or_wrapper() {
        let mut native: [u8; 64] = sample_elf(2, 183).try_into().unwrap();
        native[20] = 1;
        native[32] = 64;
        native[52] = 64;
        native[54] = 56;
        native[56] = 1;
        assert!(is_arm64_compat_elf(&native, 120));
        assert!(!is_arm64_compat_elf(&native, 119));
        let mut x86 = native;
        x86[18] = 62;
        assert!(!is_arm64_compat_elf(&x86, 120));
        let mut mock_script = [0u8; 64];
        mock_script[..17].copy_from_slice(b"#!/bin/sh # ARM64");
        assert!(!is_arm64_compat_elf(&mock_script, 120));
    }

    #[test]
    fn w53_explicit_game_pin_retry_rechecks_the_current_directory_not_the_label() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("synthetic-steam");
        let custom = root.join("compatibilitytools.d");
        let key = "proton_11-arm64";
        let lookup = |name: &str, base: &Path| {
            current_arm64_game_pin(name, local::compat::compat_tools_in(&root, [base.to_owned()]))
        };
        let resolve = |base: &Path| lookup("4628740", base);
        let package = |base: &Path, folder: &str, name: &str, machine: u16| {
            let dir = base.join(folder);
            let bin = dir.join("files/bin-arm64");
            std::fs::create_dir_all(&bin).unwrap();
            std::fs::write(dir.join("compatibilitytool.vdf"), format!(
                r#""compatibilitytools" {{ "compat_tools" {{ "{name}" {{ "display_name" "Proton (ARM64)" }} }} }}"#
            )).unwrap();
            std::fs::write(dir.join("proton"), b"#!/bin/sh\n").unwrap();
            let mut elf = sample_elf(2, machine);
            elf[20] = 1;
            elf[32] = 64;
            elf[52] = 64;
            elf[54] = 56;
            elf[56] = 1;
            elf.resize(120, 0);
            std::fs::write(bin.join("wine"), elf).unwrap();
            dir
        };

        // Same label, but the ordinary x86 registration cannot satisfy an ARM pin.
        package(&custom, "ordinary", "proton_11", 62);
        assert!(resolve(&custom).is_none());
        let old = package(&custom, "before", key, 62);
        assert!(resolve(&custom).is_none()); // ARM-looking wrapper, directory and key are not proof.
        #[cfg(not(windows))]
        {
            let err = super::super::odin_launch::tool(Some("4628740"), Some("proton_11"),
                |name| lookup(name, &custom), || panic!("an explicit failed pick cannot fall back")).unwrap_err();
            assert_eq!(super::super::proton_preflight::missing_compat_tool_name(&err), Some("4628740"));
        }
        // A new mounted library has the same pin under a different directory.
        let repaired = root.join("new-library").join("compatibilitytools.d");
        package(&repaired, "also-x86", "proton_11", 62);
        let current = package(&repaired, "after", key, 183);
        let selected = resolve(&repaired).expect("fresh ARM64 registration");
        assert_eq!(selected.dir.canonicalize().unwrap(), current.canonicalize().unwrap());
        assert_ne!(selected.dir.canonicalize().unwrap(), old.canonicalize().unwrap());
        assert!(resolve(&custom).is_none()); // No retained directory/approval from the successful retry.
        package(&repaired, "after", key, 62);
        assert!(resolve(&repaired).is_none()); // Even at the same path, a replaced payload loses admission.
        package(&repaired, "after", key, 183);
        package(&repaired, "competing-alias", "proton11_arm64", 62);
        assert!(resolve(&repaired).is_none()); // A documented alias cannot silently retarget the pin.
    }

    #[test]
    fn w41_named_arm64_requires_unique_attestation_and_never_falls_back() {
        use CompatToolEligibilityError::*;
        let arm = tool("proton_11-arm64", "Proton ARM64", CompatToolOrigin::ValveProton, true);
        let x86 = tool("proton_11", "Misleading ARM64 label", CompatToolOrigin::ValveProton, false);
        let tools = [arm.clone(), x86.clone()];
        assert_eq!(named_compat_tool_eligibility(&tools, "4628740", true), Ok(&arm));
        assert_eq!(named_compat_tool_eligibility(&tools, "4628710", true), Err(IncompatibleArchitecture));
        assert_eq!(named_compat_tool_eligibility(&tools, "4628710", false), Ok(&x86));
        assert_eq!(named_compat_tool_eligibility(&[], &arm.name, true), Err(NotInstalled));
        assert_eq!(named_compat_tool_eligibility(&tools, NATIVE, true), Err(InvalidName));

        let mut cfg = AppRuntimeConfig { compat_tool: Some("4628740".into()), ..Default::default() };
        let mut input = windows_input(BinaryKind::WindowsX64ViaProtonFex, &cfg, &tools);
        input.global_proton = Some("unavailable-global");
        let result = resolve_runtime(&input, true);
        assert!(result.selected_tool_valid);
        assert!(matches!(result.effective, EffectiveRuntime::WindowsViaProton { tool_name, .. } if tool_name == arm.name));

        let aliased = tool("proton11_arm64", "Duplicate alias", CompatToolOrigin::CustomCompatTool, false);
        for duplicates in [[arm.clone(), aliased], [arm.clone(), arm.clone()]] {
            assert_eq!(named_compat_tool_eligibility(&duplicates, &arm.name, true), Err(Ambiguous));
            let result = resolve_runtime(&windows_input(BinaryKind::WindowsX64ViaProtonFex, &cfg, &duplicates), true);
            assert!(!result.selected_tool_valid);
            assert!(matches!(result.effective, EffectiveRuntime::Unavailable { .. }));
        }
        for key in ["proton_11", "removed"] {
            cfg.compat_tool = Some(key.into());
            let mut input = windows_input(BinaryKind::WindowsX64ViaProtonFex, &cfg, &tools);
            input.global_proton = Some("proton_11-arm64");
            let result = resolve_runtime(&input, true);
            assert!(!result.selected_tool_valid);
            assert!(matches!(result.effective, EffectiveRuntime::Unavailable { .. }));
            assert_eq!(cfg.compat_tool.as_deref(), Some(key));
        }
    }

    #[test]
    fn w41_fresh_prewrite_rejects_removed_wrong_arch_and_stale_expected_key() {
        let arm = tool("proton_11-arm64", "Proton ARM64", CompatToolOrigin::ValveProton, true);
        let wrong_arch = DiscoveredTool { arm64: false, ..arm.clone() };
        let prior = Some("previous-saved-tool".to_owned());
        let mut current = prior.clone();
        let expecting = Some(prior.as_deref());
        assert!(named_compat_tool_eligibility(std::slice::from_ref(&arm), &arm.name, true).is_ok());
        for fresh in [Vec::new(), vec![wrong_arch], vec![arm.clone(), arm.clone()]] {
            assert!(apply_compat_tool_choice(&mut current, expecting, Some(&arm.name), true, || fresh).is_err());
            assert_eq!(current, prior);
        }
        assert!(apply_compat_tool_choice(&mut current, Some(None), Some(&arm.name), true,
            || panic!("stale CAS must not consult discovery")).is_err());
        assert_eq!(current, prior);
        let replacement = DiscoveredTool { name: "proton11_arm64".into(), ..arm.clone() };
        assert!(apply_compat_tool_choice(&mut current, expecting, Some(&arm.name), true, || vec![replacement]).is_err());
        assert_eq!(current, prior);
        apply_compat_tool_choice(&mut current, expecting, Some(&arm.name), true, || vec![arm.clone()]).unwrap();
        assert_eq!(current.as_deref(), Some(arm.name.as_str()));
        apply_compat_tool_choice(&mut current, None, Some("4628740"), true, || vec![arm.clone()]).unwrap();
        assert_eq!(current, Some(arm.name));
        for mode in [Some(NATIVE), Some(DEFAULT_PROTON), None] {
            let previous = current.clone();
            apply_compat_tool_choice(&mut current, Some(previous.as_deref()), mode, true,
                || panic!("sentinel must not consult discovery")).unwrap();
            assert_eq!(current.as_deref(), mode);
        }
    }

    #[test]
    fn w52_global_compat_confirmation_checks_exact_registration_and_object_identity() {
        let row=tool("proton_11-arm64","Fixture ARM64",CompatToolOrigin::ValveProton,true);
        let shown=GlobalCompatRegistration{
            registration:CompatToolRegistration{
                name:row.name.clone(),app_id:Some(4_628_740),runtime_app:Some(602),
                install_dir:"fixture/tool-a".into(),command:"fixture/tool-a/proton".into(),
                arguments:vec!["%verb%".into(),"--fixture".into()],
            },
            identity:Some(GlobalCompatFileIdentity{directory:(1,11),command:(1,12)}),
        };
        let catalog=|tools,registrations| GlobalCompatCatalog{tools,registrations};
        let exact=catalog(vec![row.clone()],vec![shown.clone()]);
        assert_eq!(exact.eligible_registration("4628740",true).unwrap(),(&row,&shown));
        assert_eq!(exact.confirm_registration(&row,&shown,true),Some(row.name.clone()));

        // Same displayed key/name/origin/architecture, different actual registration.
        for (field,different) in [
            ("root",CompatToolRegistration{install_dir:"fixture/tool-b".into(),
                command:"fixture/tool-b/proton".into(),..shown.registration.clone()}),
            ("command",CompatToolRegistration{command:"fixture/tool-a/alternate".into(),..shown.registration.clone()}),
            ("arguments",CompatToolRegistration{arguments:vec!["--other".into(),"%verb%".into()],..shown.registration.clone()}),
            ("runtime",CompatToolRegistration{runtime_app:Some(603),..shown.registration.clone()}),
            ("app",CompatToolRegistration{app_id:Some(604),..shown.registration.clone()}),
        ]{
            let changed=GlobalCompatRegistration{registration:different,..shown.clone()};
            assert!(catalog(vec![row.clone()],vec![changed]).confirm_registration(&row,&shown,true).is_none(),"{field}");
        }
        for identity in [
            None,
            Some(GlobalCompatFileIdentity{directory:(2,11),command:(2,12)}),
            Some(GlobalCompatFileIdentity{directory:(1,31),command:(1,12)}),
            Some(GlobalCompatFileIdentity{directory:(1,11),command:(1,32)}),
        ]{
            let changed=GlobalCompatRegistration { identity,..shown.clone() };
            assert!(catalog(vec![row.clone()],vec![changed]).confirm_registration(&row,&shown,true).is_none());
        }
        let bad_arch=DiscoveredTool{arm64:false,..row.clone()};
        assert_eq!(catalog(vec![bad_arch.clone()],vec![shown.clone()]).eligible_registration(&row.name,true),
            Err(CompatToolEligibilityError::IncompatibleArchitecture));
        assert!(catalog(vec![bad_arch],vec![shown.clone()]).confirm_registration(&row,&shown,false).is_none());
        let x86=tool("proton_11","Fixture x86",CompatToolOrigin::ValveProton,false);
        assert!(catalog(vec![x86],vec![shown.clone()]).confirm_registration(&row,&shown,true).is_none());
        assert!(catalog(vec![],vec![shown.clone()]).confirm_registration(&row,&shown,true).is_none());
        assert!(catalog(vec![row.clone()],vec![]).confirm_registration(&row,&shown,true).is_none());
        let alias=DiscoveredTool{name:"4628740".into(),..row.clone()};
        let alias_reg=GlobalCompatRegistration{registration:CompatToolRegistration{name:alias.name.clone(),
            ..shown.registration.clone()},..shown.clone()};
        assert!(catalog(vec![row.clone(),alias.clone()],vec![shown.clone(),alias_reg.clone()])
            .confirm_registration(&row,&shown,true).is_none());
        // A competing registration is not masked even if the visible roster
        // is incomplete, and alias-only cannot substitute the reviewed exact row.
        assert!(catalog(vec![row.clone()],vec![shown.clone(),alias_reg.clone()])
            .confirm_registration(&row,&shown,true).is_none());
        assert!(catalog(vec![row.clone()],vec![alias_reg.clone()]).confirm_registration(&row,&shown,true).is_none());
        assert!(catalog(vec![alias],vec![alias_reg]).confirm_registration(&row,&shown,true).is_none());
        assert!(catalog(vec![row.clone()],vec![shown.clone(),shown.clone()])
            .confirm_registration(&row,&shown,true).is_none());
        assert!(exact.confirm_registration(&DiscoveredTool{display:"Other".into(),..row.clone()},&shown,true).is_none());
        // Only the new picker that actually observes the new exact registration
        // may later confirm it. No old path or parameters are persisted here.
        let remounted=GlobalCompatRegistration{identity:Some(GlobalCompatFileIdentity{
            directory:(2,21),command:(2,22)}),..shown.clone()};
        let fresh=catalog(vec![row.clone()],vec![remounted.clone()]);
        assert!(fresh.confirm_registration(&row,&shown,true).is_none());
        let reviewed = exact.wine_cellar_registration(&row.name).unwrap();
        assert!(!reviewed.is_current(&row.name, &fresh));
        assert_eq!(fresh.confirm_registration(&row,&remounted,true),Some(row.name));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn w53_cumulative_runtime_choices_share_registration_evidence_not_inventory() {
        use std::os::unix::fs::PermissionsExt;

        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        let dirs = root.join("compatibilitytools.d");
        std::fs::create_dir_all(root.join("steamapps")).unwrap();
        let key = "fixture-arm64";
        let install = |folder: &str| {
            let dir = dirs.join(folder);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("compatibilitytool.vdf"), format!(
                r#""compatibilitytools" {{ "compat_tools" {{ "{key}" {{ "display_name" "Common title" }} }} }}"#
            )).unwrap();
            let exe = dir.join("proton");
            std::fs::write(&exe, fake_elf64_so(183, 3)).unwrap();
            std::fs::set_permissions(exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        };
        let candidates = || local::compat::compat_registration_candidates_in(root, [dirs.clone()]);
        let props = || registry_from_candidates(candidates());
        install("first");
        let shown = global_compat_catalog_from_root(root, [dirs.clone()]);
        let (row, global_witness) = shown.eligible_registration(key, true).unwrap();
        let cellar = wine_cellar_catalog_from_candidates(candidates());
        let cellar_witness = cellar.wine_cellar_registration(key).unwrap();
        let (_, registrations) = props();
        let prop_witness = compat_tool_registration(&registrations, Some(key)).unwrap();
        assert_eq!(&global_witness.registration, prop_witness);
        assert!(cellar_witness.is_current(key, &shown));
        let mut pin = None;
        apply_witnessed_compat_tool_choice(&mut pin, None, Some(key), Some(prop_witness),
            true, &props, || true).unwrap();
        assert_eq!(pin.as_deref(), Some(key));

        install("also-registered");
        // Ordinary inventory remains concise and is not evidence for a write.
        assert_eq!(local::compat::compat_tools_in(root, [dirs.clone()]).len(), 1);
        let now = global_compat_catalog_from_root(root, [dirs.clone()]);
        assert_eq!(now.eligible_registration(key, true).unwrap_err(), CompatToolEligibilityError::Ambiguous);
        assert!(now.confirm_registration(row, global_witness, true).is_none());
        let now_cellar = wine_cellar_catalog_from_candidates(candidates());
        assert!(now_cellar.wine_cellar_registration(key).is_none());
        assert!(!cellar_witness.is_current(key, &now_cellar));
        let mut existing_pin = Some("previous".to_owned());
        assert!(apply_witnessed_compat_tool_choice(&mut existing_pin, Some("previous"), Some(key),
            Some(prop_witness), true, props, || true).is_err());
        assert_eq!(existing_pin.as_deref(), Some("previous"));
    }

    #[test]
    fn w53_wine_cellar_named_selection_requires_current_eligible_registration() {
        use crate::compat::{commit_wine_cellar_game_choice, CompatWriteError, ToolChoice};

        let row = tool("proton_11-arm64", "Same visible label", CompatToolOrigin::WineCellar, true);
        let reg = GlobalCompatRegistration {
            registration: CompatToolRegistration {
                name: row.name.clone(), app_id: None, runtime_app: Some(500),
                install_dir: "synthetic/tool".into(), command: "synthetic/tool/proton".into(),
                arguments: vec![],
            },
            identity: Some(GlobalCompatFileIdentity { directory: (1, 8), command: (1, 9) }),
        };
        let make = |tools, registrations| GlobalCompatCatalog { tools, registrations };
        let original = make(vec![row.clone()], vec![reg.clone()]);
        let reviewed = original.wine_cellar_registration(&row.name).unwrap();
        let named = ToolChoice::Named(row.name.clone());
        let other = GlobalCompatRegistration {
            identity: Some(GlobalCompatFileIdentity { directory: (1, 10), command: (1, 11) }),
            ..reg.clone()
        };
        let alias = DiscoveredTool { name: "4628740".into(), ..row.clone() };
        let alias_reg = GlobalCompatRegistration {
            registration: CompatToolRegistration { name: alias.name.clone(), ..reg.registration.clone() },
            ..other.clone()
        };
        let x64 = make(vec![DiscoveredTool { arm64:false, ..row.clone() }], vec![reg.clone()]);
        let ambiguous = make(vec![row.clone(), row.clone()], vec![reg.clone(), other.clone()]);
        let alias_collision = make(vec![row.clone(), alias], vec![reg.clone(), alias_reg]);
        let replaced = make(vec![row.clone()], vec![other]);
        for blocked in [&x64, &ambiguous, &alias_collision] {
            assert!(blocked.wine_cellar_registration(&row.name).is_none());
        }
        let mut pin = Some("old-pin".to_owned());
        for live in [Some(x64), Some(ambiguous), Some(alias_collision), Some(replaced.clone()),
            Some(GlobalCompatCatalog::default()), None] {
            assert_eq!(commit_wine_cellar_game_choice(&named, Some(&reviewed), true,
                || live, |v| { pin = v; Ok(()) }), Err(CompatWriteError::SelectionRegistrationChanged));
            assert_eq!(pin.as_deref(), Some("old-pin"));
        }
        assert_eq!(commit_wine_cellar_game_choice(&named, None, true,
            || panic!("no receipt"), |_| panic!("no write without a receipt")),
            Err(CompatWriteError::SelectionRegistrationChanged));
        // Reopening/reviewing the replacement, not replay of the old ticket,
        // admits the new physical row. The original unchanged row also succeeds.
        for live in [original, replaced] {
            let witness = live.wine_cellar_registration(&row.name).unwrap();
            commit_wine_cellar_game_choice(&named, Some(&witness), true,
                || Some(live), |v| { pin = v; Ok(()) }).unwrap();
            assert_eq!(pin.as_deref(), Some(row.name.as_str()));
        }
        commit_wine_cellar_game_choice(&ToolChoice::Default, None, true,
            || panic!("no catalog for reset"), |v| { pin = v; Ok(()) }).unwrap();
        assert!(pin.is_none());
    }

    #[test]
    fn w52_gap5_witness_rejects_same_key_and_label_when_registration_changes() {
        let row = tool("fixture-arm64", "Fixture tool", CompatToolOrigin::ValveProton, true);
        let key = Some(row.name.as_str());
        let shown = CompatToolRegistration {
            name: row.name.clone(), app_id: Some(601), runtime_app: Some(602),
            install_dir: "fixture/tool-a".into(), command: "fixture/tool-a/proton".into(),
            arguments: vec!["%verb%".into()],
        };
        let previous = Some(NATIVE.to_owned());
        let mut current = previous.clone();
        let expected = previous.as_deref();
        let changed = [
            CompatToolRegistration { app_id: Some(603), ..shown.clone() },
            CompatToolRegistration {
                install_dir: "fixture/tool-b".into(), command: "fixture/tool-b/proton".into(),
                ..shown.clone()
            },
            CompatToolRegistration { runtime_app: Some(604), ..shown.clone() },
            CompatToolRegistration { command: "fixture/tool-a/alternate".into(), ..shown.clone() },
            CompatToolRegistration { arguments: vec!["--other".into()], ..shown.clone() },
        ];
        for replacement in changed {
            let result = apply_witnessed_compat_tool_choice(
                &mut current, expected, key, Some(&shown), true,
                || (vec![row.clone()], vec![replacement]),
                || panic!("replacement must be rejected before the final copy check"),
            );
            assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
            assert_eq!(current, previous);
        }
        for (tools, witnesses) in [
            (vec![row.clone()], Vec::new()),
            (vec![row.clone(), row.clone()], vec![shown.clone(), shown.clone()]),
            (vec![DiscoveredTool { arm64: false, ..row.clone() }], vec![shown.clone()]),
        ] {
            assert!(apply_witnessed_compat_tool_choice(
                &mut current, expected, key, Some(&shown), true, || (tools, witnesses), || true,
            ).is_err());
            assert_eq!(current, previous);
        }
        let fresh = || (vec![row.clone()], vec![shown.clone()]);
        assert!(apply_witnessed_compat_tool_choice(
            &mut current, expected, key, None, true, fresh, || true,
        ).is_err());
        assert!(apply_witnessed_compat_tool_choice(
            &mut current, None, key, Some(&shown), true,
            || panic!("stale previous preference must not scan the registry"), || true,
        ).is_err());
        let scanned = std::cell::Cell::new(false);
        assert!(apply_witnessed_compat_tool_choice(
            &mut current, expected, key, Some(&shown), true,
            || { scanned.set(true); fresh() },
            || { assert!(scanned.get()); false },
        ).is_err());
        assert_eq!(current, previous);
        apply_witnessed_compat_tool_choice(
            &mut current, expected, key, Some(&shown), true, fresh, || true,
        ).unwrap();
        assert_eq!(current.as_deref(), key);

        for mode in [Some(NATIVE), Some(DEFAULT_PROTON), None] {
            let from = current.clone();
            apply_witnessed_compat_tool_choice(
                &mut current, from.as_deref(), mode, None, true,
                || panic!("a mode or reset does not require a named registration"), || true,
            ).unwrap();
            assert_eq!(current.as_deref(), mode);
        }
    }

    #[test]
    fn w11_native_default_proton_does_not_select_x86_or_guess_an_uninstalled_tool() {
        let x86 = tool("proton_11", "Proton 11", CompatToolOrigin::ValveProton, false);
        let arm = tool("proton_11-arm64", "Proton 11 ARM64", CompatToolOrigin::ValveProton, true);
        let only_x86 = [x86.clone()];
        assert!(pick_auto_tool(&only_x86, None, Some("4628710"), true).is_err());
        assert_eq!(pick_auto_tool(&only_x86, None, None, false).unwrap(), &x86);
        let both = [x86, arm.clone()];
        assert_eq!(pick_auto_tool(&both, None, Some("4628710"), true).unwrap(), &arm);
        assert_eq!(pick_auto_tool(&both, Some("4628740"), None, true).unwrap(), &arm);
        assert!(pick_auto_tool(&both, Some("4628710"), None, true).is_err());
        assert!(pick_auto_tool(&both, Some("removed"), None, true).is_err());
    }

    #[test]
    fn auto_tool_selection_is_order_independent_and_handles_stale_mappings() {
        let cfg = AppRuntimeConfig::default();
        let wc_only = vec![
            tool("WC-Proton-9", "Wine Cellar 9", CompatToolOrigin::WineCellar, true),
            tool("WC-Proton-10", "Wine Cellar 10", CompatToolOrigin::WineCellar, true),
        ];
        let binary = BinaryKind::WindowsX64ViaProtonFex;
        let forward = resolve_runtime(&windows_input(binary, &cfg, &wc_only), true);
        let reversed_tools = [wc_only[1].clone(), wc_only[0].clone()];
        let reversed = resolve_runtime(&windows_input(binary, &cfg, &reversed_tools), true);
        assert_eq!(forward, reversed);
        assert!(matches!(
            forward.effective,
            EffectiveRuntime::WindowsViaProton { ref tool_name, .. } if tool_name == "WC-Proton-10"
        ));
        assert!(forward.selected_tool_valid);

        // A stale Steam mapping falls back to the deterministic installed-tool choice.
        let mut stale_mapping = windows_input(binary, &cfg, &wc_only);
        stale_mapping.steam_default_tool = Some("Deleted-Proton");
        let res = resolve_runtime(&stale_mapping, true);
        assert!(matches!(
            res.effective,
            EffectiveRuntime::WindowsViaProton { ref tool_name, .. } if tool_name == "WC-Proton-10"
        ));
        assert!(res.selected_tool_valid);

        // A stale global Settings choice is reported as unavailable, not silently ignored.
        let mut stale_global = windows_input(binary, &cfg, &wc_only);
        stale_global.global_proton = Some("Deleted-Proton");
        let res = resolve_runtime(&stale_global, true);
        assert!(matches!(
            res.effective,
            EffectiveRuntime::Unavailable { ref reason } if reason.contains("Settings")
        ));
        assert!(res.selected_tool_valid);

        // A stale explicit per-game pin never falls back to another installed tool.
        let stale_pin = AppRuntimeConfig {
            compat_tool: Some("Removed-Proton".into()),
            ..AppRuntimeConfig::default()
        };
        let res = resolve_runtime(&windows_input(binary, &stale_pin, &wc_only), true);
        assert!(matches!(res.effective, EffectiveRuntime::Unavailable { .. }));
        assert!(!res.selected_tool_valid);

        // Every documented ARM64 alias resolves to the canonical tool without rewriting config.
        let tools = sample_tools();
        for alias in ["proton11_arm64", "proton_11_arm64", "proton-11-arm64"] {
            let alias_cfg = AppRuntimeConfig {
                compat_tool: Some(alias.into()),
                ..AppRuntimeConfig::default()
            };
            let res = resolve_runtime(&windows_input(binary, &alias_cfg, &tools), true);
            assert!(
                matches!(res.effective, EffectiveRuntime::WindowsViaProton { ref tool_name, .. } if tool_name == "proton_11-arm64"),
                "alias: {alias}"
            );
            assert!(res.selected_tool_valid);
        }

        // Hand-edited sentinel casing still selects the native build.
        let native_cfg = AppRuntimeConfig {
            compat_tool: Some("@NATIVE".into()),
            arm_guest_steamclient: true,
            ..AppRuntimeConfig::default()
        };
        let native_input = ResolveInput {
            binary: BinaryKind::NativeArm64,
            has_native_build: true,
            has_windows_build: true,
            config: &native_cfg,
            global_proton: Some("Deleted-Proton"),
            discovered_tools: &tools,
            steam_default_tool: None,
            steam_forced_tool: false,
            has_steam_drm: false,
            anti_cheat: None,
            verified_guest_pair_present: true,
        };
        let res = resolve_runtime(&native_input, true);
        assert_eq!(res.effective, EffectiveRuntime::NativeArm64);
        assert!(res.selected_tool_valid);
        assert_eq!(res.guest_steamclient, GuestSteamclientState::NotApplicable);
    }

    #[test]
    fn detect_binary_rejects_truncated_malformed_and_non_file_inputs() {
        assert_eq!(detect_binary_from_reader(Cursor::new(Vec::<u8>::new())), BinaryKind::Unknown);
        let elf = sample_elf(2, 183);
        assert_eq!(
            detect_binary_from_reader(Cursor::new(elf[..19].to_vec())),
            BinaryKind::Unknown
        );
        let mut big_endian = sample_elf(2, 183);
        big_endian[5] = 2;
        assert_eq!(detect_binary_from_reader(Cursor::new(big_endian)), BinaryKind::Unknown);
        assert_eq!(
            detect_binary_from_reader(Cursor::new(sample_elf(2, 40))),
            BinaryKind::Unknown
        );
        assert_eq!(
            detect_binary_from_reader(Cursor::new(sample_pe_dll(64, false, true)[..63].to_vec())),
            BinaryKind::Unknown
        );
        let mut bad_pe = sample_pe_dll(64, false, true);
        bad_pe[60..64].copy_from_slice(&16u32.to_le_bytes());
        assert_eq!(detect_binary_from_reader(Cursor::new(bad_pe)), BinaryKind::Unknown);
        let mut huge_pe = vec![0u8; 64];
        huge_pe[..2].copy_from_slice(b"MZ");
        huge_pe[60..64].copy_from_slice(&(16u32 * 1024 * 1024 + 1).to_le_bytes());
        assert_eq!(detect_binary_from_reader(Cursor::new(huge_pe)), BinaryKind::Unknown);
        let mut bad_sig = sample_pe_dll(64, false, true);
        bad_sig[64..68].copy_from_slice(b"PX\0\0");
        assert_eq!(detect_binary_from_reader(Cursor::new(bad_sig)), BinaryKind::Unknown);
        let mut arm = sample_pe_dll(64, false, true);
        arm[68..70].copy_from_slice(&0xaa64u16.to_le_bytes());
        assert_eq!(
            detect_binary_from_reader(Cursor::new(arm)),
            BinaryKind::WindowsArm64ViaProton
        );
        assert_eq!(
            detect_binary_from_reader(Cursor::new(b"#!".to_vec())),
            BinaryKind::LinuxScript
        );

        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(detect_binary(&tmp.path().join("missing")), BinaryKind::Unknown);
        assert_eq!(detect_binary(tmp.path()), BinaryKind::Unknown);
        let exe = tmp.path().join("game");
        std::fs::write(&exe, sample_elf(2, 183)).unwrap();
        assert_eq!(detect_binary(&exe), BinaryKind::NativeArm64);
    }

    #[test]
    fn guest_pe_validation_covers_bounds_bits_and_section_edges() {
        let valid64 = sample_pe_dll(64, true, true);
        let len64 = valid64.len() as u64;
        let pe = 64usize;
        let opt_size = 240usize;
        let table_start = pe + 24 + opt_size;
        let table_end = table_start + 40;
        assert!(validate_guest_pe_prefix(&valid64, len64, 64));
        assert!(!validate_guest_pe_prefix(&valid64, len64, 32));
        assert!(!validate_guest_pe_prefix(&valid64, len64, 16));
        assert!(!validate_guest_pe_prefix(&valid64, 0, 64));
        assert!(!validate_guest_pe_prefix(&valid64, MAX_GUEST_DLL + 1, 64));
        assert!(!validate_guest_pe_prefix(&valid64[..63], len64, 64));
        assert!(!validate_guest_pe_prefix(b"short", len64, 64));
        assert!(!validate_guest_pe_prefix(&valid64, len64 - 1, 64));

        let mut wrong_sig = valid64.clone();
        wrong_sig[pe..pe + 4].copy_from_slice(b"PX\0\0");
        assert!(!validate_guest_pe_prefix(&wrong_sig, len64, 64));
        let mut small_opt = valid64.clone();
        small_opt[pe + 20..pe + 22].copy_from_slice(&(96u16).to_le_bytes());
        assert!(!validate_guest_pe_prefix(&small_opt, len64, 64));
        let mut zero_sections = valid64.clone();
        zero_sections[pe + 6..pe + 8].copy_from_slice(&0u16.to_le_bytes());
        assert!(!validate_guest_pe_prefix(&zero_sections, len64, 64));
        let mut too_many_sections = valid64.clone();
        too_many_sections[pe + 6..pe + 8].copy_from_slice(&97u16.to_le_bytes());
        assert!(!validate_guest_pe_prefix(&too_many_sections, len64, 64));
        let mut wrong_magic = valid64.clone();
        wrong_magic[pe + 24..pe + 26].copy_from_slice(&0x010bu16.to_le_bytes());
        assert!(!validate_guest_pe_prefix(&wrong_magic, len64, 64));
        let mut bad_offset = valid64.clone();
        bad_offset[60..64].copy_from_slice(&(valid64.len() as u32).to_le_bytes());
        assert!(!validate_guest_pe_prefix(&bad_offset, len64, 64));

        let non_dll = sample_pe_dll(64, false, true);
        assert!(!validate_guest_pe_prefix(&non_dll, non_dll.len() as u64, 64));
        let no_exec = sample_pe_dll(64, true, false);
        assert!(!validate_guest_pe_prefix(&no_exec, no_exec.len() as u64, 64));

        let mut start_before_table = valid64.clone();
        start_before_table[table_start + 20..table_start + 24]
            .copy_from_slice(&((table_end as u32) - 1).to_le_bytes());
        assert!(!validate_guest_pe_prefix(&start_before_table, len64, 64));
        let mut end_past_file = valid64.clone();
        end_past_file[table_start + 16..table_start + 20].copy_from_slice(&1000u32.to_le_bytes());
        assert!(!validate_guest_pe_prefix(&end_past_file, len64, 64));

        let valid32 = sample_pe_dll(32, true, true);
        let len32 = valid32.len() as u64;
        assert!(validate_guest_pe_prefix(&valid32, len32, 32));
        assert!(!validate_guest_pe_prefix(&valid32, len32, 64));
    }

    #[test]
    fn guest_pair_rejects_directories_and_launch_gate_stays_sealed_for_app_zero() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(GUEST_DLL_NAMES[0])).unwrap();
        std::fs::create_dir(tmp.path().join(GUEST_DLL_NAMES[1])).unwrap();
        assert!(verified_guest_pair_in(tmp.path()).is_none());

        let exe = tmp.path().join("game.exe");
        std::fs::write(&exe, sample_pe_dll(64, false, true)).unwrap();
        assert_eq!(arm_guest_dll_for_launch(0, &exe, true, false, false), None);
        assert_eq!(arm_guest_dll_for_launch(0, &exe, false, false, false), None);
        assert_eq!(arm_guest_dll_for_launch(0, &exe, true, true, false), None);
        assert_eq!(arm_guest_dll_for_launch(0, &exe, true, false, true), None);
        assert_eq!(
            arm_guest_dll_for_launch(0, &tmp.path().join("missing.exe"), true, false, false),
            None
        );
        assert_eq!(verified_arm_guest_dll(0, true), None);
        assert_eq!(verified_arm_guest_dll(0, false), None);
    }

    #[test]
    fn verified_arm_guest_dll_auto_activates_for_valid_pair_and_respects_env_opt_out() {
        use std::ffi::OsStr;

        let tmp = tempfile::tempdir().unwrap();
        let dll32 = tmp.path().join(GUEST_DLL_NAMES[0]);
        let dll64 = tmp.path().join(GUEST_DLL_NAMES[1]);
        std::fs::write(&dll32, sample_pe_dll(32, true, true)).unwrap();
        std::fs::write(&dll64, sample_pe_dll(64, true, true)).unwrap();

        // Auto-activates when verified sibling PE pair is present and no env opt-out is set.
        assert_eq!(
            verified_arm_guest_dll_in(tmp.path(), 553420, true, None, None),
            Some(dll64.clone())
        );
        assert_eq!(
            verified_arm_guest_dll_in(tmp.path(), 553420, false, None, None),
            Some(dll32.clone())
        );
        assert_eq!(
            verified_arm_guest_dll_in(tmp.path(), 553420, true, Some(OsStr::new("1")), None),
            Some(dll64)
        );

        // App ID 0 stays sealed.
        assert_eq!(verified_arm_guest_dll_in(tmp.path(), 0, true, None, None), None);
        assert_eq!(verified_arm_guest_dll_in(tmp.path(), 0, false, None, None), None);

        // Explicit env opt-outs disable activation cleanly.
        for off in ["0", "false", "FALSE", "off", "no"] {
            assert_eq!(
                verified_arm_guest_dll_in(tmp.path(), 553420, true, Some(OsStr::new(off)), None),
                None,
                "AURORA_ARM_GUEST_STEAMCLIENT={off} must disable guest DLL"
            );
        }
        assert_eq!(
            verified_arm_guest_dll_in(tmp.path(), 553420, true, None, Some(OsStr::new("0"))),
            None
        );
        assert_eq!(
            verified_arm_guest_dll_in(tmp.path(), 553420, false, None, Some(OsStr::new("0"))),
            None
        );
    }

    #[test]
    fn per_app_configs_isolate_neighbors_and_high_shortcut_like_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let cfg_a = AppRuntimeConfig {
            schema: SCHEMA_VERSION,
            compat_tool: Some(NATIVE.into()),
            arm_guest_steamclient: false,
            prefer_wayland_proton: false,
            resolution_override: None,
            apply_resolution_to_internal: false,
        };
        let cfg_b = AppRuntimeConfig {
            schema: SCHEMA_VERSION,
            compat_tool: None,
            arm_guest_steamclient: true,
            prefer_wayland_proton: false,
            resolution_override: None,
            apply_resolution_to_internal: false,
        };
        let shortcut_like = 0x8000_0010u32;
        save_to(base, 730, &cfg_a).unwrap();
        save_to(base, 731, &cfg_b).unwrap();
        save_to(base, shortcut_like, &cfg_a).unwrap();

        assert_eq!(load_from(base, 730), cfg_a);
        assert_eq!(load_from(base, 731), cfg_b);
        assert_eq!(load_from(base, shortcut_like), cfg_a);
        assert_eq!(load_from(base, 1145360), AppRuntimeConfig::default());
        assert_ne!(config_path_in(base, 730), config_path_in(base, shortcut_like));

        // Removing one app's config leaves its neighbors untouched.
        save_to(base, 730, &AppRuntimeConfig::default()).unwrap();
        assert!(!config_path_in(base, 730).exists());
        assert_eq!(load_from(base, 731), cfg_b);
        assert_eq!(load_from(base, shortcut_like), cfg_a);
        save_to(base, shortcut_like, &AppRuntimeConfig::default()).unwrap();
        assert_eq!(load_from(base, shortcut_like), AppRuntimeConfig::default());
        assert_eq!(load_from(base, 731), cfg_b);
    }

    #[test]
    fn runtime_resolution_handles_guest_edges_and_block_precedence() {
        let tools = sample_tools();
        let binary = BinaryKind::WindowsX64ViaProtonFex;
        let opted_in = AppRuntimeConfig {
            compat_tool: None,
            arm_guest_steamclient: true,
            ..AppRuntimeConfig::default()
        };

        // Empty/control-only anti-cheat markers are not treated as a detection.
        let mut input = windows_input(binary, &opted_in, &tools);
        input.anti_cheat = Some("  \x07  ");
        input.verified_guest_pair_present = true;
        let res = resolve_runtime(&input, true);
        assert_eq!(res.guest_steamclient, GuestSteamclientState::Active);

        // Detected anti-cheat is cleaned and still blocks opt-in.
        input.anti_cheat = Some(" Easy\x07 Anti-Cheat ");
        let res = resolve_runtime(&input, true);
        assert_eq!(
            res.guest_steamclient,
            GuestSteamclientState::BlockedAntiCheat("Easy Anti-Cheat".into())
        );

        // DRM takes precedence over anti-cheat and blocks unconditionally.
        input.has_steam_drm = true;
        input.anti_cheat = Some("VAC");
        let res = resolve_runtime(&input, true);
        assert_eq!(res.guest_steamclient, GuestSteamclientState::BlockedDrm);

        // 32-bit Windows executables can use the verified 32-bit half of the pair.
        let mut input32 = windows_input(BinaryKind::WindowsX86ViaProtonFex, &opted_in, &tools);
        input32.verified_guest_pair_present = true;
        let res = resolve_runtime(&input32, true);
        assert_eq!(res.guest_steamclient, GuestSteamclientState::Active);
        assert!(matches!(
            res.effective,
            EffectiveRuntime::WindowsViaProton { is_64bit: Some(false), .. }
        ));

        // Windows ARM64 binaries are not covered by the guest x86/x64 DLL pair.
        let mut arm_input = windows_input(BinaryKind::WindowsArm64ViaProton, &opted_in, &tools);
        arm_input.verified_guest_pair_present = true;
        let res = resolve_runtime(&arm_input, true);
        assert_eq!(res.guest_steamclient, GuestSteamclientState::NotApplicable);
        assert!(matches!(
            res.effective,
            EffectiveRuntime::WindowsViaProton { is_64bit: None, .. }
        ));

        // Empty tool lists report unavailable; only Automatic remains a valid choice.
        let no_tools: Vec<DiscoveredTool> = Vec::new();
        let res = resolve_runtime(&windows_input(binary, &AppRuntimeConfig::default(), &no_tools), true);
        assert!(matches!(res.effective, EffectiveRuntime::Unavailable { .. }));
        assert!(res.selected_tool_valid);
        let default_proton_cfg = AppRuntimeConfig {
            compat_tool: Some(DEFAULT_PROTON.into()),
            ..AppRuntimeConfig::default()
        };
        let res = resolve_runtime(&windows_input(binary, &default_proton_cfg, &no_tools), true);
        assert!(matches!(res.effective, EffectiveRuntime::Unavailable { .. }));
        assert!(!res.selected_tool_valid);

        // Steam-forced tool selection prefers the Windows build when both exist.
        let both_cfg = AppRuntimeConfig::default();
        let mut forced = ResolveInput {
            binary,
            has_native_build: true,
            has_windows_build: true,
            config: &both_cfg,
            global_proton: None,
            discovered_tools: &tools,
            steam_default_tool: None,
            steam_forced_tool: true,
            has_steam_drm: false,
            anti_cheat: None,
            verified_guest_pair_present: false,
        };
        let res = resolve_runtime(&forced, true);
        assert!(matches!(
            res.effective,
            EffectiveRuntime::WindowsViaProton { ref tool_name, .. } if tool_name == "proton_11-arm64"
        ));
        assert!(res.selected_tool_valid);
        forced.steam_forced_tool = false;
        forced.binary = BinaryKind::LinuxScript;
        let res = resolve_runtime(&forced, true);
        assert_eq!(res.effective, EffectiveRuntime::LinuxScript);
        assert!(res.selected_tool_valid);
    }

    #[test]
    fn proton_wayland_opt_in_persists_per_game_and_defaults_off() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();

        // Default config has prefer_wayland_proton = false.
        let def = AppRuntimeConfig::default();
        assert!(!def.prefer_wayland_proton);
        assert!(def.is_default());

        // Legacy JSON without prefer_wayland_proton loads safely as false.
        let legacy_path = config_path_in(base, 1091500);
        std::fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();
        std::fs::write(&legacy_path, r#"{"compat_tool":"proton_11-arm64"}"#).unwrap();
        let legacy = load_from(base, 1091500);
        assert!(!legacy.prefer_wayland_proton);

        // Enabling only prefer_wayland_proton marks config non-default and persists locally.
        let opted = AppRuntimeConfig {
            prefer_wayland_proton: true,
            ..AppRuntimeConfig::default()
        };
        assert!(!opted.is_default());
        save_to(base, 1145360, &opted).unwrap();
        let loaded = load_from(base, 1145360);
        assert!(loaded.prefer_wayland_proton);
        assert!(!loaded.arm_guest_steamclient);
        assert!(loaded.compat_tool.is_none());

        // Neighboring apps remain at safe default OFF.
        assert!(!load_from(base, 620).prefer_wayland_proton);

        // Disabling returns to default and removes the per-app file.
        save_to(base, 1145360, &AppRuntimeConfig::default()).unwrap();
        assert!(!config_path_in(base, 1145360).exists());
    }

    #[test]
    fn proton_wayland_tool_support_and_runtime_resolution_rules() {
        assert!(tool_supports_proton_wayland("proton_11-arm64", true));
        assert!(tool_supports_proton_wayland("proton11_arm64", true));
        assert!(tool_supports_proton_wayland("4628740", true));
        assert!(tool_supports_proton_wayland("proton-experimental-arm64", true));
        assert!(tool_supports_proton_wayland("proton_experimental", false));
        assert!(tool_supports_proton_wayland("proton_10", false));
        assert!(tool_supports_proton_wayland("WC-Proton-GE-10", true));
        assert!(tool_supports_proton_wayland("GE-Proton10-4", false));
        assert!(!tool_supports_proton_wayland("proton_9", false));
        assert!(!tool_supports_proton_wayland("proton_8", false));
        assert!(!tool_supports_proton_wayland("WC-Proton-9", true));
        assert!(!tool_supports_proton_wayland("GE-Proton9-20", false));
        assert!(!tool_supports_proton_wayland("wine-9.0", false));
        assert!(!tool_supports_proton_wayland(NATIVE, false));
        assert!(!tool_supports_proton_wayland(DEFAULT_PROTON, false));
        assert!(!tool_supports_proton_wayland("", false));

        let mut tools = sample_tools();
        tools.push(tool("proton_9", "Proton 9.0", CompatToolOrigin::ValveProton, false));
        let binary = BinaryKind::WindowsX64ViaProtonFex;

        // Default OFF on Proton 11 ARM64.
        let off = resolve_runtime(&windows_input(binary, &AppRuntimeConfig::default(), &tools), true);
        assert_eq!(off.proton_wayland, ProtonWaylandState::Off);
        assert!(!off.proton_wayland.is_enabled());

        // Opt-in ON on Proton 11 ARM64 -> Enabled.
        let opted = AppRuntimeConfig {
            prefer_wayland_proton: true,
            ..AppRuntimeConfig::default()
        };
        let on = resolve_runtime(&windows_input(binary, &opted, &tools), true);
        assert_eq!(on.proton_wayland, ProtonWaylandState::Enabled);
        assert!(on.proton_wayland.is_enabled());

        // Opt-in ON with legacy Proton 9 -> UnsupportedTool (Xwayland fallback stays available).
        let legacy_cfg = AppRuntimeConfig {
            compat_tool: Some("proton_9".into()),
            prefer_wayland_proton: true,
            ..AppRuntimeConfig::default()
        };
        // This fixture is x86: an ARM-only selector must reject it before driver resolution.
        let input = windows_input(binary, &legacy_cfg, &tools);
        let wrong_arch = resolve_runtime(&input, true);
        assert!(matches!(wrong_arch.effective, EffectiveRuntime::Unavailable { .. }));
        assert_eq!(wrong_arch.proton_wayland, ProtonWaylandState::NotApplicable);
        let legacy = resolve_runtime(&input, false);
        assert_eq!(legacy.proton_wayland, ProtonWaylandState::UnsupportedTool);
        assert!(!legacy.proton_wayland.is_enabled());

        tools.push(tool("WC-Proton-9", "WC-Proton 9 (ARM64)", CompatToolOrigin::WineCellar, true));
        let legacy_arm_cfg = AppRuntimeConfig { compat_tool: Some("WC-Proton-9".into()), ..legacy_cfg };
        let legacy_arm = resolve_runtime(&windows_input(binary, &legacy_arm_cfg, &tools), true);
        assert_eq!(legacy_arm.proton_wayland, ProtonWaylandState::UnsupportedTool);
        assert!(!legacy_arm.proton_wayland.is_enabled());

        // Native Linux build -> NotApplicable even if flag was previously set.
        let native_res = resolve_runtime(
            &ResolveInput {
                binary: BinaryKind::NativeArm64,
                has_native_build: true,
                has_windows_build: false,
                config: &opted,
                global_proton: None,
                discovered_tools: &tools,
                steam_default_tool: None,
                steam_forced_tool: false,
                has_steam_drm: false,
                anti_cheat: None,
                verified_guest_pair_present: false,
            },
            true,
        );
        assert_eq!(native_res.proton_wayland, ProtonWaylandState::NotApplicable);

        // CachyOS / GE-Proton ARM64 builds ship winewayland.drv and auto-enable on ARM64.
        assert!(tool_ships_winewayland_by_default("proton-cachyos-11.0-arm64", true));
        assert!(tool_ships_winewayland_by_default("GE-Proton11-7-aarch64", true));
        assert!(!tool_ships_winewayland_by_default("proton_11-arm64", true));
        assert!(!tool_ships_winewayland_by_default("GE-Proton9-20", false));

        tools.push(tool(
            "proton-cachyos-11.0-arm64",
            "Proton CachyOS 11.0 (ARM64)",
            CompatToolOrigin::CustomCompatTool,
            true,
        ));
        let cachy_cfg = AppRuntimeConfig {
            compat_tool: Some("proton-cachyos-11.0-arm64".into()),
            prefer_wayland_proton: false,
            ..AppRuntimeConfig::default()
        };
        let cachy_res = resolve_runtime(&windows_input(binary, &cachy_cfg, &tools), true);
        assert_eq!(cachy_res.proton_wayland, ProtonWaylandState::Enabled);

        let ctx = ProtonWaylandContext {
            wayland_display: Some("wayland-1"),
            gamescope_active: false,
            steam_input_active: false,
        };
        let auto_env = build_proton_wayland_env_for_preference(
            ProtonWaylandPreference::GameDefault,
            &cachy_res,
            &tools,
            &ctx,
        );
        assert_eq!(auto_env.get(ENV_PROTON_ENABLE_WAYLAND).map(String::as_str), Some("1"));
        assert!(!auto_env.contains_key(ENV_PROTON_NO_WM_DECORATION)); // Driver selection does not choose SSD/CSD.
        let opt_out = build_proton_wayland_env_for_preference(
            ProtonWaylandPreference::UseXwayland,
            &cachy_res,
            &tools,
            &ctx,
        );
        assert_eq!(opt_out.get(ENV_PROTON_ENABLE_WAYLAND).map(String::as_str), Some("0"));
        assert_eq!(opt_out.get("WINE_GRAPHICS_DRIVER").map(String::as_str), Some("x11"));
        assert!(!opt_out.contains_key(ENV_PROTON_NO_WM_DECORATION));
    }

    #[test]
    fn w31a_scrub_matches_selected_route_and_never_removes_explicit_or_graphics_keys() {
        use ProtonWaylandPreference::{GameDefault, PreferWayland, UseXwayland};
        assert_eq!(stale_wsi_keys(GameDefault).count(), 0);
        for route in [PreferWayland, UseXwayland] {
            assert!(stale_wsi_keys(route).all(|key| !PRESERVED_GRAPHICS_VARS.contains(&key)));
        }
        let tools = sample_tools();
        let res = resolve_runtime(&windows_input(BinaryKind::WindowsX64ViaProtonFex, &AppRuntimeConfig::default(), &tools), true);
        let ctx = ProtonWaylandContext { wayland_display: Some("wayland-1"), gamescope_active: false, steam_input_active: false };
        let mut cmd = Command::new("not-run");
        cmd.env("VK_X11_OVERRIDE_MIN_IMAGE_COUNT", "").env("ENABLE_HDR_WSI", "keep");
        apply_proton_wayland_to_command(&mut cmd, PreferWayland, &res, &tools, &ctx);
        assert!(cmd.get_envs().any(|(k, v)| k == "__GL_SYNC_TO_VBLANK" && v.is_none()));
        assert!(cmd.get_envs().any(|(k, v)| k == "VK_X11_OVERRIDE_MIN_IMAGE_COUNT" && v == Some(OsStr::new(""))));
        assert!(cmd.get_envs().any(|(k, v)| k == "ENABLE_HDR_WSI" && v == Some(OsStr::new("keep"))));
        let mut opted_out = Command::new("not-run");
        opted_out.env_remove("WINE_GRAPHICS_DRIVER");
        apply_proton_wayland_to_command(&mut opted_out, UseXwayland, &res, &tools, &ctx);
        assert_eq!(opted_out.get_envs().count(), 1);
    }

    #[test]
    fn w42a_wayland_decoration_is_unset_unless_the_game_explicitly_sets_it() {
        let tools = sample_tools();
        let cfg = AppRuntimeConfig { prefer_wayland_proton: true, ..AppRuntimeConfig::default() };
        let input = windows_input(BinaryKind::WindowsX64ViaProtonFex, &cfg, &tools);
        let res = resolve_runtime(&input, true);
        let ctx = ProtonWaylandContext {
            wayland_display: Some("wayland-1"), gamescope_active: false, steam_input_active: false,
        };
        let pref = ProtonWaylandPreference::PreferWayland;
        for explicit in [None, Some("0"), Some("1")] {
            let mut base = BTreeMap::new();
            let mut child = Command::new("/not-run");
            if let Some(value) = explicit {
                base.insert(ENV_PROTON_NO_WM_DECORATION.to_owned(), value.to_owned());
                child.env(ENV_PROTON_NO_WM_DECORATION, value);
            }
            for merged in [
                merge_proton_wayland_env(&base, &res, &ctx),
                merge_proton_wayland_env_for_preference(&base, pref, &res, &tools, &ctx),
            ] {
                assert_eq!(merged.get(ENV_PROTON_ENABLE_WAYLAND).map(String::as_str), Some("1"));
                assert_eq!(merged.get(ENV_PROTON_NO_WM_DECORATION).map(String::as_str), explicit);
            }
            apply_proton_wayland_to_command(&mut child, pref, &res, &tools, &ctx);
            // Distinguish an untouched key from an explicit env_remove, too.
            assert_eq!(
                child.get_envs().find(|(key, _)| *key == OsStr::new(ENV_PROTON_NO_WM_DECORATION)).map(|(_, v)| v),
                explicit.map(|v| Some(OsStr::new(v))),
            );
        }
    }

    #[test]
    fn proton_wayland_env_preserves_hdr_language_xwayland_and_respects_guards() {
        let tools = sample_tools();
        let binary = BinaryKind::WindowsX64ViaProtonFex;
        let wayland_ctx = ProtonWaylandContext {
            wayland_display: Some("wayland-1"),
            gamescope_active: false,
            steam_input_active: false,
        };

        let mut base = BTreeMap::new();
        base.insert("DISPLAY".into(), ":0".into());
        base.insert("DXVK_HDR".into(), "1".into());
        base.insert("PROTON_ENABLE_HDR".into(), "1".into());
        base.insert("ENABLE_HDR_WSI".into(), "1".into());
        base.insert("LANG".into(), "ja_JP.UTF-8".into());
        base.insert("STEAM_APP_LANGUAGE".into(), "japanese".into());
        base.insert("SteamAppId".into(), "1145360".into());
        base.insert("STEAM_COMPAT_DATA_PATH".into(), "/home/user/.steam/compatdata/1145360".into());

        // 1. Default OFF emits nothing and leaves base env untouched (Xwayland fallback intact).
        let off_res = resolve_runtime(&windows_input(binary, &AppRuntimeConfig::default(), &tools), true);
        assert!(build_proton_wayland_env(&off_res, &wayland_ctx).is_empty());
        assert_eq!(merge_proton_wayland_env(&base, &off_res, &wayland_ctx), base);

        // 2. Opt-in ON on Proton 11 ARM64 sets PROTON_ENABLE_WAYLAND=1 + overlay guard
        //    while preserving Auto-HDR, game language, DISPLAY (Xwayland fallback), and Steam vars.
        let opted = AppRuntimeConfig {
            prefer_wayland_proton: true,
            ..AppRuntimeConfig::default()
        };
        let on_res = resolve_runtime(&windows_input(binary, &opted, &tools), true);
        let merged = merge_proton_wayland_env(&base, &on_res, &wayland_ctx);
        assert_eq!(merged.get(ENV_PROTON_ENABLE_WAYLAND).map(String::as_str), Some("1"));
        assert_eq!(merged.get(ENV_DISABLE_WINE_WAYLAND_OVERLAY).map(String::as_str), Some("1"));
        assert!(!merged.contains_key(ENV_PROTON_NO_WM_DECORATION));
        assert_eq!(merged.get("DISPLAY").map(String::as_str), Some(":0"));
        assert_eq!(merged.get("DXVK_HDR").map(String::as_str), Some("1"));
        assert_eq!(merged.get("PROTON_ENABLE_HDR").map(String::as_str), Some("1"));
        assert_eq!(merged.get("ENABLE_HDR_WSI").map(String::as_str), Some("1"));
        assert_eq!(merged.get("LANG").map(String::as_str), Some("ja_JP.UTF-8"));
        assert_eq!(merged.get("STEAM_APP_LANGUAGE").map(String::as_str), Some("japanese"));
        assert_eq!(merged.get("SteamAppId").map(String::as_str), Some("1145360"));
        assert_eq!(
            merged.get("STEAM_COMPAT_DATA_PATH").map(String::as_str),
            Some("/home/user/.steam/compatdata/1145360")
        );

        // 3. Explicit user PROTON_ENABLE_WAYLAND=0 override is never overwritten.
        let mut user_override = base.clone();
        user_override.insert(ENV_PROTON_ENABLE_WAYLAND.into(), "0".into());
        let kept = merge_proton_wayland_env(&user_override, &on_res, &wayland_ctx);
        assert_eq!(kept.get(ENV_PROTON_ENABLE_WAYLAND).map(String::as_str), Some("0"));
        assert!(!kept.contains_key(ENV_DISABLE_WINE_WAYLAND_OVERLAY));

        // 4. Missing/invalid WAYLAND_DISPLAY, Gamescope, or Steam Input suppresses activation safely.
        for blocked_ctx in [
            ProtonWaylandContext { wayland_display: None, gamescope_active: false, steam_input_active: false },
            ProtonWaylandContext { wayland_display: Some("   "), gamescope_active: false, steam_input_active: false },
            ProtonWaylandContext { wayland_display: Some("wayland\x07-1"), gamescope_active: false, steam_input_active: false },
            ProtonWaylandContext { wayland_display: Some("wayland-1"), gamescope_active: true, steam_input_active: false },
            ProtonWaylandContext { wayland_display: Some("wayland-1"), gamescope_active: false, steam_input_active: true },
        ] {
            assert!(build_proton_wayland_env(&on_res, &blocked_ctx).is_empty());
            assert_eq!(merge_proton_wayland_env(&base, &on_res, &blocked_ctx), base);
        }
    }

    #[test]
    fn g02a_missing_selected_proton_returns_actionable_error_without_steam_escalation() {
        let tmp = tempfile::tempdir().unwrap();
        let aurora_cfg = tmp.path().join("aurora");
        let steam_cfg = tmp.path().join("steam/config/config.vdf");
        let local_cfg = tmp.path().join("steam/userdata/1001/config/localconfig.vdf");
        std::fs::create_dir_all(steam_cfg.parent().unwrap()).unwrap();
        std::fs::create_dir_all(local_cfg.parent().unwrap()).unwrap();
        let steam_cfg_bytes = b"\"InstallConfigStore\" { \"Software\" { \"Valve\" { \"Steam\" {} } } }";
        let local_cfg_bytes = b"\"UserLocalConfigStore\" { \"Software\" { \"Valve\" { \"Steam\" {} } } }";
        std::fs::write(&steam_cfg, steam_cfg_bytes).unwrap();
        std::fs::write(&local_cfg, local_cfg_bytes).unwrap();

        let game_dir = tmp.path().join("steamapps/common/GameA");
        std::fs::create_dir_all(&game_dir).unwrap();
        std::fs::write(
            tmp.path().join("steamapps/appmanifest_553420.acf"),
            "\"AppState\" { \"appid\" \"553420\" \"installdir\" \"GameA\" }",
        )
        .unwrap();

        // Game A selects a Proton version that was later deleted/renamed; Game B stays valid.
        let cfg_a = AppRuntimeConfig {
            schema: SCHEMA_VERSION,
            compat_tool: Some("Proton-Deleted-10".into()),
            arm_guest_steamclient: false,
            prefer_wayland_proton: true,
            resolution_override: None,
            apply_resolution_to_internal: false,
        };
        let cfg_b = AppRuntimeConfig {
            schema: SCHEMA_VERSION,
            compat_tool: Some("WC-Proton-GE-10".into()),
            arm_guest_steamclient: false,
            prefer_wayland_proton: false,
            resolution_override: None,
            apply_resolution_to_internal: false,
        };
        save_to(&aurora_cfg, 553420, &cfg_a).unwrap();
        save_to(&aurora_cfg, 1145360, &cfg_b).unwrap();

        let tools = sample_tools();
        let empty_env = BTreeMap::new();
        let req = PerGameLaunchRequest {
            app_id: 553420,
            install_dir: &game_dir,
            require_manifest: true,
            offline: false,
            launch_options: "%command% -windowed",
            extra_env: &empty_env,
            wayland_preference: ProtonWaylandPreference::PreferWayland,
            wayland_ctx: ProtonWaylandContext {
                wayland_display: Some("wayland-1"),
                gamescope_active: false,
                steam_input_active: false,
            },
            resolve: windows_input(BinaryKind::WindowsX64ViaProtonFex, &cfg_a, &tools),
            prefer_arm64: true,
        };

        let diag = prepare_per_game_launch(&req).unwrap_err();
        assert_eq!(diag.fault, OrdinaryLaunchFault::MissingCompatTool);
        assert!(!diag.should_request_steam_handoff);
        assert!(!diag.may_start_steam_or_host);
        assert!(!diag.mutates_steam_vdf);
        assert!(diag.message.contains("Proton-Deleted-10"));
        assert!(!diag.recovery.is_empty());
        assert!(!should_request_steam_handoff_for_mode(&Err(diag.full_message())));

        // Neither Game A's saved config, Game B's config, nor Steam's VDF files were mutated.
        assert_eq!(load_from(&aurora_cfg, 553420), cfg_a);
        assert_eq!(load_from(&aurora_cfg, 1145360), cfg_b);
        assert_eq!(std::fs::read(&steam_cfg).unwrap(), steam_cfg_bytes);
        assert_eq!(std::fs::read(&local_cfg).unwrap(), local_cfg_bytes);
    }

    #[test]
    fn g02a_unmounted_sd_card_and_missing_manifest_never_escalate_or_fallback_across_drives() {
        let tmp = tempfile::tempdir().unwrap();
        // A healthy internal copy exists on another drive, but the selected SD copy is unmounted.
        let internal_copy = tmp.path().join("internal/steamapps/common/Hades");
        std::fs::create_dir_all(&internal_copy).unwrap();
        std::fs::write(
            tmp.path().join("internal/steamapps/appmanifest_1145360.acf"),
            "\"AppState\" { \"appid\" \"1145360\" \"installdir\" \"Hades\" }",
        )
        .unwrap();

        let unmounted_sd = Path::new("/run/media/mmcblk0p1/SteamLibrary/steamapps/common/Hades");
        let tools = sample_tools();
        let cfg = AppRuntimeConfig::default();
        let empty_env = BTreeMap::new();
        let sd_req = PerGameLaunchRequest {
            app_id: 1145360,
            install_dir: unmounted_sd,
            require_manifest: true,
            offline: false,
            launch_options: "",
            extra_env: &empty_env,
            wayland_preference: ProtonWaylandPreference::GameDefault,
            wayland_ctx: ProtonWaylandContext::default(),
            resolve: windows_input(BinaryKind::WindowsX64ViaProtonFex, &cfg, &tools),
            prefer_arm64: true,
        };
        let sd_diag = prepare_per_game_launch(&sd_req).unwrap_err();
        assert_eq!(sd_diag.fault, OrdinaryLaunchFault::UnmountedLibraryOrManifest);
        assert!(!sd_diag.should_request_steam_handoff);
        assert!(!sd_diag.may_start_steam_or_host);
        assert!(!sd_diag.mutates_steam_vdf);
        assert!(sd_diag.recovery.contains("SD card"));

        // Even when the game folder exists, a missing appmanifest_<id>.acf in that library fails closed.
        let no_manifest_dir = tmp.path().join("sd_stub/steamapps/common/Hades");
        std::fs::create_dir_all(&no_manifest_dir).unwrap();
        let manifest_diag = check_library_path(1145360, &no_manifest_dir, true).unwrap_err();
        assert_eq!(manifest_diag.fault, OrdinaryLaunchFault::UnmountedLibraryOrManifest);
        assert!(!manifest_diag.should_request_steam_handoff);
        assert!(!manifest_diag.may_start_steam_or_host);
        assert!(!manifest_diag.mutates_steam_vdf);
        assert!(!tmp.path().join("sd_stub/steamapps/compatdata").exists());
    }

    #[test]
    fn g02a_stale_preferences_broken_wrappers_invalid_env_offline_and_url_errors_never_escalate() {
        let tmp = tempfile::tempdir().unwrap();
        let game_dir = tmp.path().join("steamapps/common/Demo");
        std::fs::create_dir_all(&game_dir).unwrap();
        let tools = sample_tools();

        // 1. Corrupt/stale compat_tool preference never falls back silently to auto.
        for corrupt_tool in ["   ", "proton\0bad"] {
            let corrupt_cfg = AppRuntimeConfig {
                compat_tool: Some(corrupt_tool.into()),
                ..AppRuntimeConfig::default()
            };
            let res = resolve_runtime(
                &windows_input(BinaryKind::WindowsX64ViaProtonFex, &corrupt_cfg, &tools),
                true,
            );
            assert!(!res.selected_tool_valid);
            let diag = diagnose_runtime_resolution(&res, &corrupt_cfg).expect("must diagnose");
            assert_eq!(diag.fault, OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions);
            assert!(!diag.should_request_steam_handoff);
            assert!(!diag.may_start_steam_or_host);
            assert!(!diag.mutates_steam_vdf);
        }

        // 2. Broken wrappers, steam wrappers, conflicting framegen, and redirecting env vars.
        for bad_opts in [
            "steam %command%",
            "/usr/bin/steamhost %command%",
            "/missing/broken-wrapper %command% -novid",
            "lsfg-vk vela %command%",
            "env DISABLE_LSFG_SGSR=0 ENABLE_VELA=1 %command%",
            "LD_PRELOAD=/tmp/evil.so %command%",
            "STEAM_COMPAT_DATA_PATH=/tmp/other %command%",
            "PATH=/tmp/bin %command%",
            "AURORA_ARM_GUEST_STEAMCLIENT=1 %command%",
            "FOO=bar\0baz %command%",
            "env BAD-KEY=1 %command%",
        ] {
            // Legacy strict-mode behavior (AURORA_DECKY_STRICT_CONSENT=1).
            let diag = validate_per_game_launch_options_with_strict(bad_opts, true).unwrap_err();
            assert_eq!(
                diag.fault,
                OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions,
                "opts: {bad_opts}"
            );
            assert!(!diag.should_request_steam_handoff, "opts: {bad_opts}");
            assert!(!diag.may_start_steam_or_host, "opts: {bad_opts}");
            assert!(!diag.mutates_steam_vdf, "opts: {bad_opts}");
        }

        // 3. Invalid extra_env is rejected without Steam escalation.
        let mut bad_extra = BTreeMap::new();
        bad_extra.insert("LD_PRELOAD".into(), "/tmp/hook.so".into());
        let cfg = AppRuntimeConfig::default();
        let req = PerGameLaunchRequest {
            app_id: 553420,
            install_dir: &game_dir,
            require_manifest: false,
            offline: true,
            launch_options: "%command%",
            extra_env: &bad_extra,
            wayland_preference: ProtonWaylandPreference::GameDefault,
            wayland_ctx: ProtonWaylandContext::default(),
            resolve: windows_input(BinaryKind::WindowsX64ViaProtonFex, &cfg, &tools),
            prefer_arm64: true,
        };
        let extra_diag = prepare_per_game_launch(&req).unwrap_err();
        assert_eq!(extra_diag.fault, OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions);
        assert!(!extra_diag.should_request_steam_handoff);

        // 4. Offline network failure and external URL / non-DRM errors NEVER escalate to Steam.
        for (msg, expected_fault) in [
            (
                "Network unavailable while offline during launch",
                OrdinaryLaunchFault::OfflineUnavailable,
            ),
            (
                "Could not open external URL https://example.invalid/launcher",
                OrdinaryLaunchFault::ExternalUrlOrNonDrmError,
            ),
            (
                "Non-DRM launch target exited with permission error",
                OrdinaryLaunchFault::ExternalUrlOrNonDrmError,
            ),
        ] {
            let diag = classify_launch_error_message(msg);
            assert_eq!(diag.fault, expected_fault, "msg: {msg}");
            assert!(!diag.should_request_steam_handoff, "msg: {msg}");
            assert!(!diag.may_start_steam_or_host, "msg: {msg}");
            assert!(!diag.mutates_steam_vdf, "msg: {msg}");
            assert!(!should_request_steam_handoff_for_mode(&Err(msg.into())));
        }

        // Only an explicit OfficialSteam mode (verified anti-cheat / Steam DRM) may request handoff.
        assert!(should_request_steam_handoff_for_mode(&Ok(
            super::super::LaunchMode::OfficialSteam {
                anti_cheat: "Valve Anti-Cheat".into(),
            }
        )));
        assert!(!should_request_steam_handoff_for_mode(&Ok(
            super::super::LaunchMode::NoSteam {
                reason: "Native Linux version".into(),
            }
        )));
    }

    #[test]
    fn g05_per_game_proton_args_env_and_wayland_modes_stay_isolated_across_app_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let aurora_cfg = tmp.path().join("aurora");
        let steam_cfg = tmp.path().join("steam/config/config.vdf");
        let local_cfg = tmp.path().join("steam/userdata/42/config/localconfig.vdf");
        std::fs::create_dir_all(steam_cfg.parent().unwrap()).unwrap();
        std::fs::create_dir_all(local_cfg.parent().unwrap()).unwrap();
        let steam_vdf = b"\"InstallConfigStore\" { \"CompatToolMapping\" {} }";
        let local_vdf = b"\"UserLocalConfigStore\" { \"apps\" {} }";
        std::fs::write(&steam_cfg, steam_vdf).unwrap();
        std::fs::write(&local_cfg, local_vdf).unwrap();

        let dir_a = tmp.path().join("steamapps/common/GameA");
        let dir_b = tmp.path().join("steamapps/common/GameB");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::write(
            tmp.path().join("steamapps/appmanifest_553420.acf"),
            "\"AppState\" { \"appid\" \"553420\" \"installdir\" \"GameA\" }",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("steamapps/appmanifest_1145360.acf"),
            "\"AppState\" { \"appid\" \"1145360\" \"installdir\" \"GameB\" }",
        )
        .unwrap();

        let cfg_a = AppRuntimeConfig {
            schema: SCHEMA_VERSION,
            compat_tool: Some("proton_11-arm64".into()),
            arm_guest_steamclient: false,
            prefer_wayland_proton: true,
            resolution_override: None,
            apply_resolution_to_internal: false,
        };
        let cfg_b = AppRuntimeConfig {
            schema: SCHEMA_VERSION,
            compat_tool: Some("WC-Proton-GE-10".into()),
            arm_guest_steamclient: false,
            prefer_wayland_proton: false,
            resolution_override: None,
            apply_resolution_to_internal: false,
        };
        save_to(&aurora_cfg, 553420, &cfg_a).unwrap();
        save_to(&aurora_cfg, 1145360, &cfg_b).unwrap();

        let tools = sample_tools();
        let wayland_ctx = ProtonWaylandContext {
            wayland_display: Some("wayland-1"),
            gamescope_active: false,
            steam_input_active: false,
        };

        let extra_a = BTreeMap::from([
            ("DXVK_HDR".into(), "1".into()),
            ("DISPLAY".into(), ":0".into()),
        ]);
        let extra_b = BTreeMap::from([
            ("LANG".into(), "ja_JP.UTF-8".into()),
            ("DISPLAY".into(), ":0".into()),
        ]);

        // Game A: Proton 11 ARM64 + PreferWayland + custom env/args + offline=true.
        let spec_a = prepare_per_game_launch(&PerGameLaunchRequest {
            app_id: 553420,
            install_dir: &dir_a,
            require_manifest: true,
            offline: true,
            launch_options: r#"FEX_TSOENABLED=1 DXVK_HUD=fps gamemoderun %command% -windowed --lang "en-US""#,
            extra_env: &extra_a,
            wayland_preference: ProtonWaylandPreference::PreferWayland,
            wayland_ctx,
            resolve: windows_input(BinaryKind::WindowsX64ViaProtonFex, &cfg_a, &tools),
            prefer_arm64: true,
        })
        .unwrap();

        // Game B: Wine Cellar GE-Proton 10 + UseXwayland + distinct env/args.
        let spec_b = prepare_per_game_launch(&PerGameLaunchRequest {
            app_id: 1145360,
            install_dir: &dir_b,
            require_manifest: true,
            offline: false,
            launch_options: r#"PROTON_LOG=1 MANGOHUD=1 %command% -novid"#,
            extra_env: &extra_b,
            wayland_preference: ProtonWaylandPreference::UseXwayland,
            wayland_ctx,
            resolve: windows_input(BinaryKind::WindowsX64ViaProtonFex, &cfg_b, &tools),
            prefer_arm64: true,
        })
        .unwrap();

        // Game B (WC-Proton-GE-10 on ARM64) with GameDefault auto-enables native Wayland
        // because GE-Proton ships winewayland.drv by default, while keeping custom env/args.
        let spec_b_default = prepare_per_game_launch(&PerGameLaunchRequest {
            app_id: 1145360,
            install_dir: &dir_b,
            require_manifest: true,
            offline: false,
            launch_options: r#"PROTON_LOG=1 %command% -skipintro"#,
            extra_env: &extra_b,
            wayland_preference: ProtonWaylandPreference::GameDefault,
            wayland_ctx,
            resolve: windows_input(BinaryKind::WindowsX64ViaProtonFex, &cfg_b, &tools),
            prefer_arm64: true,
        })
        .unwrap();

        // Stock Valve Proton (proton_11-arm64) with prefer_wayland_proton=false and
        // GameDefault leaves PROTON_ENABLE_WAYLAND unset while keeping custom env/args.
        let cfg_a_default = AppRuntimeConfig {
            prefer_wayland_proton: false,
            ..cfg_a.clone()
        };
        let spec_a_stock_default = prepare_per_game_launch(&PerGameLaunchRequest {
            app_id: 553420,
            install_dir: &dir_a,
            require_manifest: true,
            offline: false,
            launch_options: r#"PROTON_LOG=1 %command% -skipintro"#,
            extra_env: &extra_a,
            wayland_preference: ProtonWaylandPreference::GameDefault,
            wayland_ctx,
            resolve: windows_input(BinaryKind::WindowsX64ViaProtonFex, &cfg_a_default, &tools),
            prefer_arm64: true,
        })
        .unwrap();

        // Verify Game A exact Proton, Wayland, args, and env.
        assert_eq!(spec_a.proton_tool_name.as_deref(), Some("proton_11-arm64"));
        assert_eq!(spec_a.wrapper, vec!["/usr/bin/gamemoderun"]);
        assert_eq!(spec_a.args, vec!["-windowed", "--lang", "en-US"]);
        assert_eq!(spec_a.env.get(ENV_PROTON_ENABLE_WAYLAND).map(String::as_str), Some("1"));
        assert_eq!(spec_a.env.get(ENV_DISABLE_WINE_WAYLAND_OVERLAY).map(String::as_str), Some("1"));
        assert!(!spec_a.env.contains_key(ENV_PROTON_NO_WM_DECORATION));
        assert_eq!(spec_a.env.get("FEX_TSOENABLED").map(String::as_str), Some("1"));
        assert_eq!(spec_a.env.get("DXVK_HUD").map(String::as_str), Some("fps"));
        assert_eq!(spec_a.env.get("DXVK_HDR").map(String::as_str), Some("1"));
        assert_eq!(spec_a.env.get("SteamAppId").map(String::as_str), Some("553420"));
        assert!(!spec_a.env.contains_key("PROTON_LOG"));
        assert!(!spec_a.env.contains_key("MANGOHUD"));

        // Verify Game B exact Proton, UseXwayland, args, and env (zero bleed from Game A).
        assert_eq!(spec_b.proton_tool_name.as_deref(), Some("WC-Proton-GE-10"));
        assert!(spec_b.wrapper.is_empty());
        assert_eq!(spec_b.args, vec!["-novid"]);
        assert_eq!(spec_b.env.get(ENV_PROTON_ENABLE_WAYLAND).map(String::as_str), Some("0"));
        assert_eq!(spec_b.env.get("PROTON_USE_WAYLAND").map(String::as_str), Some("0"));
        assert_eq!(spec_b.env.get("WINE_GRAPHICS_DRIVER").map(String::as_str), Some("x11"));
        assert!(!spec_b.env.contains_key(ENV_DISABLE_WINE_WAYLAND_OVERLAY));
        assert!(!spec_b.env.contains_key(ENV_PROTON_NO_WM_DECORATION));
        assert_eq!(spec_b.env.get("PROTON_LOG").map(String::as_str), Some("1"));
        assert_eq!(spec_b.env.get("MANGOHUD").map(String::as_str), Some("1"));
        assert_eq!(spec_b.env.get("LANG").map(String::as_str), Some("ja_JP.UTF-8"));
        assert_eq!(spec_b.env.get("SteamAppId").map(String::as_str), Some("1145360"));
        assert!(!spec_b.env.contains_key("FEX_TSOENABLED"));
        assert!(!spec_b.env.contains_key("DXVK_HDR"));

        // Verify GameDefault auto-enables native Wayland for WC-Proton-GE-10 on ARM64,
        // while leaving stock Proton (proton_11-arm64, prefer_wayland_proton=false) untouched.
        assert_eq!(
            spec_b_default.env.get(ENV_PROTON_ENABLE_WAYLAND).map(String::as_str),
            Some("1")
        );
        assert_eq!(
            spec_b_default.env.get(ENV_DISABLE_WINE_WAYLAND_OVERLAY).map(String::as_str),
            Some("1")
        );
        assert!(!spec_b_default.env.contains_key("WINE_GRAPHICS_DRIVER"));
        assert_eq!(spec_b_default.args, vec!["-skipintro"]);
        assert_eq!(spec_b_default.env.get("PROTON_LOG").map(String::as_str), Some("1"));

        assert!(!spec_a_stock_default.env.contains_key(ENV_PROTON_ENABLE_WAYLAND));
        assert!(!spec_a_stock_default.env.contains_key("WINE_GRAPHICS_DRIVER"));
        assert_eq!(spec_a_stock_default.args, vec!["-skipintro"]);
        assert_eq!(spec_a_stock_default.env.get("PROTON_LOG").map(String::as_str), Some("1"));

        // Explicit user PROTON_ENABLE_WAYLAND=0 in Launch Options wins over PreferWayland.
        let spec_a_override = prepare_per_game_launch(&PerGameLaunchRequest {
            app_id: 553420,
            install_dir: &dir_a,
            require_manifest: true,
            offline: false,
            launch_options: "PROTON_ENABLE_WAYLAND=0 %command% -safe",
            extra_env: &extra_a,
            wayland_preference: ProtonWaylandPreference::PreferWayland,
            wayland_ctx,
            resolve: windows_input(BinaryKind::WindowsX64ViaProtonFex, &cfg_a, &tools),
            prefer_arm64: true,
        })
        .unwrap();
        assert_eq!(
            spec_a_override.env.get(ENV_PROTON_ENABLE_WAYLAND).map(String::as_str),
            Some("0")
        );
        assert!(!spec_a_override.env.contains_key(ENV_DISABLE_WINE_WAYLAND_OVERLAY));
        assert_eq!(spec_a_override.args, vec!["-safe"]);

        // Persisted configs stay isolated and original Steam VDF files are untouched.
        assert_eq!(load_from(&aurora_cfg, 553420), cfg_a);
        assert_eq!(load_from(&aurora_cfg, 1145360), cfg_b);
        assert_eq!(std::fs::read(&steam_cfg).unwrap(), steam_vdf);
        assert_eq!(std::fs::read(&local_cfg).unwrap(), local_vdf);
    }

    #[test]
    fn missing_pinned_tool_keeps_the_localizable_action_through_error_propagation() {
        let tools = sample_tools();
        let cfg = AppRuntimeConfig { compat_tool: Some("GE-Proton-Removed".into()), ..Default::default() };
        let res = resolve_runtime(&windows_input(BinaryKind::WindowsX64ViaProtonFex, &cfg, &tools), true);
        let diag = diagnose_runtime_resolution(&res, &cfg).unwrap();
        assert_eq!(diag.fault, OrdinaryLaunchFault::MissingCompatTool);
        assert_eq!(super::super::proton_preflight::missing_compat_tool_name(&diag.full_message()),
            Some("GE-Proton-Removed"));
        assert!(!diag.may_start_steam_or_host && !diag.mutates_steam_vdf);
        // The canonical payload may exceed the generic free-form log cap. A
        // truncated suffix would silently disable localization and reset actions.
        let long_name = "測".repeat(240);
        let canonical = super::super::proton_preflight::format_missing_compat_tool(&long_name);
        assert_eq!(classify_launch_error_core(&canonical).full_message(), canonical);
    }

    #[test]
    fn g02a_and_g05_missing_custom_and_global_proton_name_the_tool_and_never_escalate() {
        let tools = sample_tools();

        // Missing custom per-game Proton names the exact missing tool in resolve_runtime
        // AND classifies as MissingCompatTool even when the tool name contains "prefix" or "sd card".
        for missing_name in ["GE-Proton10-Deleted", "Custom-Proton-prefix-sd-card"] {
            let cfg = AppRuntimeConfig {
                schema: SCHEMA_VERSION,
                compat_tool: Some(missing_name.into()),
                arm_guest_steamclient: false,
                prefer_wayland_proton: false,
                resolution_override: None,
                apply_resolution_to_internal: false,
            };
            let res = resolve_runtime(
                &windows_input(BinaryKind::WindowsX64ViaProtonFex, &cfg, &tools),
                true,
            );
            assert!(!res.selected_tool_valid);
            let EffectiveRuntime::Unavailable { ref reason } = res.effective else {
                panic!("expected Unavailable for missing tool {missing_name}");
            };
            assert!(reason.contains(missing_name), "reason must name missing tool: {reason}");
            assert!(reason.contains("Compatibility"), "reason must include repair path: {reason}");

            let diag = classify_launch_error_message(reason);
            assert_eq!(diag.fault, OrdinaryLaunchFault::MissingCompatTool);
            assert!(diag.message.contains(missing_name));
            assert!(!diag.should_request_steam_handoff);
            assert!(!diag.may_start_steam_or_host);
            assert!(!diag.mutates_steam_vdf);
            assert!(!should_request_steam_handoff_for_mode(&Err(diag.full_message())));
        }

        // Missing global Proton in Settings also names the missing tool without falling back.
        let default_cfg = AppRuntimeConfig::default();
        let mut global_input = windows_input(BinaryKind::WindowsX64ViaProtonFex, &default_cfg, &tools);
        global_input.global_proton = Some("Proton-Global-Removed-9");
        let global_res = resolve_runtime(&global_input, true);
        let EffectiveRuntime::Unavailable { ref reason } = global_res.effective else {
            panic!("expected Unavailable for missing global tool");
        };
        assert!(reason.contains("Proton-Global-Removed-9"), "reason: {reason}");
        assert!(reason.contains("Settings"), "reason: {reason}");
        let global_diag = classify_launch_error_message(reason);
        assert_eq!(global_diag.fault, OrdinaryLaunchFault::MissingCompatTool);
        assert!(!global_diag.should_request_steam_handoff);
        assert!(!global_diag.may_start_steam_or_host);
        assert!(!global_diag.mutates_steam_vdf);
    }

    #[test]
    fn g02a_all_ordinary_failure_categories_return_repair_path_and_never_escalate_to_steam() {
        let cases = [
            (
                "The game executable is missing. Verify the game files.",
                OrdinaryLaunchFault::MissingExecutable,
            ),
            (
                "The selected Proton version 'GE-Proton9-99' is unavailable. Reconnect its library drive or select another version in Compatibility.",
                OrdinaryLaunchFault::MissingCompatTool,
            ),
            (
                "Network services are unavailable while offline. Ordinary local launches do not switch to official Steam.",
                OrdinaryLaunchFault::OfflineUnavailable,
            ),
            (
                "The game folder is unavailable on /run/media/sd/SteamLibrary.",
                OrdinaryLaunchFault::UnmountedLibraryOrManifest,
            ),
            (
                "The saved compatibility preference is invalid or stale. Open Compatibility and choose a valid tool.",
                OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions,
            ),
            (
                "Could not open external URL 'https://example.invalid/launch' as a local game executable.",
                OrdinaryLaunchFault::ExternalUrlOrNonDrmError,
            ),
            (
                "Could not open external URL 'steam://rungameid/553420' as a local game executable.",
                OrdinaryLaunchFault::ExternalUrlOrNonDrmError,
            ),
        ];

        for (error_text, expected_fault) in cases {
            let diag = classify_launch_error_message(error_text);
            assert_eq!(diag.fault, expected_fault, "error: {error_text}");
            assert!(!diag.message.trim().is_empty(), "error: {error_text}");
            assert!(!diag.recovery.trim().is_empty(), "error: {error_text}");
            assert!(!diag.should_request_steam_handoff, "error: {error_text}");
            assert!(!diag.may_start_steam_or_host, "error: {error_text}");
            assert!(!diag.mutates_steam_vdf, "error: {error_text}");
            assert!(
                !should_request_steam_handoff_for_mode(&Err(diag.full_message())),
                "error: {error_text}"
            );
        }
    }

    #[test]
    fn g02a_06_reset_compat_preference_clears_only_aurora_tool_override() {
        let dir = tempfile::tempdir().expect("tempdir");
        let app_id: AppId = 553420;
        let initial = AppRuntimeConfig {
            schema: SCHEMA_VERSION,
            compat_tool: Some("GE-Proton9-Removed".into()),
            arm_guest_steamclient: true,
            prefer_wayland_proton: true,
            resolution_override: None,
            apply_resolution_to_internal: false,
        };
        save_to(dir.path(), app_id, &initial).expect("save initial config");
        assert_eq!(load_from(dir.path(), app_id).compat_tool.as_deref(), Some("GE-Proton9-Removed"));

        let reset = reset_compat_preference_in(dir.path(), app_id).expect("reset compat preference");
        assert_eq!(reset.compat_tool, None);
        assert!(reset.arm_guest_steamclient);
        assert!(reset.prefer_wayland_proton);

        let reloaded = load_from(dir.path(), app_id);
        assert_eq!(reloaded, reset);
        assert!(config_path_in(dir.path(), app_id).is_file());
    }

    fn fake_elf64_so(machine: u16, e_type: u16) -> Vec<u8> {
        let mut buf = vec![0u8; 64 + 56];
        buf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        buf[16..18].copy_from_slice(&e_type.to_le_bytes());
        buf[18..20].copy_from_slice(&machine.to_le_bytes());
        buf[20..24].copy_from_slice(&1u32.to_le_bytes());
        buf[32..40].copy_from_slice(&64u64.to_le_bytes());
        buf[52..54].copy_from_slice(&64u16.to_le_bytes());
        buf[54..56].copy_from_slice(&56u16.to_le_bytes());
        buf[56..58].copy_from_slice(&1u16.to_le_bytes());
        buf
    }

    #[test]
    fn verified_linux_guest_so_validates_matching_elf64_and_rejects_bad_images() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let arm_path = tmp.path().join(LINUX_GUEST_SO_AARCH64);
        let x64_path = tmp.path().join(LINUX_GUEST_SO_X86_64);
        std::fs::create_dir_all(arm_path.parent().unwrap()).unwrap();
        std::fs::create_dir_all(x64_path.parent().unwrap()).unwrap();

        // Missing files return None.
        assert_eq!(verified_linux_guest_so_in(tmp.path(), BinaryKind::NativeArm64), None);
        assert_eq!(verified_linux_guest_so_in(tmp.path(), BinaryKind::LinuxX86_64ViaFex), None);

        // Valid ET_DYN ELF64 images for EM_AARCH64(183) and EM_X86_64(62) pass.
        std::fs::write(&arm_path, fake_elf64_so(183, 3)).unwrap();
        std::fs::write(&x64_path, fake_elf64_so(62, 3)).unwrap();
        assert_eq!(
            verified_linux_guest_so_in(tmp.path(), BinaryKind::NativeArm64),
            Some(arm_path.clone())
        );
        assert_eq!(
            verified_linux_guest_so_in(tmp.path(), BinaryKind::LinuxX86_64ViaFex),
            Some(x64_path.clone())
        );
        assert_eq!(verified_linux_guest_so_in(tmp.path(), BinaryKind::WindowsX64ViaProtonFex), None);
        assert_eq!(verified_linux_guest_so_in(tmp.path(), BinaryKind::LinuxX86ViaFex), None);
        assert_eq!(verified_linux_guest_so_in(tmp.path(), BinaryKind::Unknown), None);

        // Wrong architecture (swapped), non-ET_DYN, and truncated images fail closed.
        std::fs::write(&arm_path, fake_elf64_so(62, 3)).unwrap();
        assert_eq!(verified_linux_guest_so_in(tmp.path(), BinaryKind::NativeArm64), None);
        std::fs::write(&arm_path, fake_elf64_so(183, 2)).unwrap();
        assert_eq!(verified_linux_guest_so_in(tmp.path(), BinaryKind::NativeArm64), None);
        std::fs::write(&x64_path, &fake_elf64_so(62, 3)[..64]).unwrap();
        assert_eq!(verified_linux_guest_so_in(tmp.path(), BinaryKind::LinuxX86_64ViaFex), None);

        #[cfg(unix)]
        {
            let real_arm = tmp.path().join("real-arm.so");
            std::fs::write(&real_arm, fake_elf64_so(183, 3)).unwrap();
            std::fs::remove_file(&arm_path).unwrap();
            std::os::unix::fs::symlink(&real_arm, &arm_path).unwrap();
            assert_eq!(verified_linux_guest_so_in(tmp.path(), BinaryKind::NativeArm64), None);
        }
    }

    #[test]
    fn resolve_linux_binary_kind_resolves_sh_wrapper_targets_for_x86_64_and_aarch64() {
        let tmp = tempfile::tempdir().expect("tempdir");

        // 1. VVVVVV-style shell wrapper referencing ./x86_64/VVVVVV
        let x64_game_dir = tmp.path().join("vvvvvv");
        std::fs::create_dir_all(x64_game_dir.join("x86_64")).unwrap();
        let x64_script = x64_game_dir.join("VVVVVV.sh");
        std::fs::write(&x64_script, b"#!/bin/sh\ncd \"$(dirname \"$0\")\"\nexec ./x86_64/VVVVVV \"$@\"\n").unwrap();
        std::fs::write(x64_game_dir.join("x86_64/VVVVVV"), sample_elf(2, 62)).unwrap();
        assert_eq!(detect_binary(&x64_script), BinaryKind::LinuxScript);
        assert_eq!(
            resolve_linux_binary_kind(&x64_script, &x64_game_dir),
            BinaryKind::LinuxX86_64ViaFex
        );

        // 2. Wrapper using $DIR/bin/runner and $(dirname "$0")/bin/runner for aarch64
        let arm_game_dir = tmp.path().join("arm_indie");
        std::fs::create_dir_all(arm_game_dir.join("bin")).unwrap();
        let arm_script = arm_game_dir.join("launch.sh");
        std::fs::write(
            &arm_script,
            b"#!/usr/bin/env bash\nDIR=\"$(dirname \"$0\")\"\nexec \"$DIR/bin/game.arm64\" --fullscreen \"$@\"\n",
        )
        .unwrap();
        std::fs::write(arm_game_dir.join("bin/game.arm64"), sample_elf(2, 183)).unwrap();
        assert_eq!(
            resolve_linux_binary_kind(&arm_script, &arm_game_dir),
            BinaryKind::NativeArm64
        );

        // 3. Generic script with no explicit path falls back to bounded 1-level scan (linux64/libsteam_api.so)
        let scan_dir = tmp.path().join("scan_game");
        std::fs::create_dir_all(scan_dir.join("linux64")).unwrap();
        let generic_script = scan_dir.join("start.sh");
        std::fs::write(&generic_script, b"#!/bin/sh\n# launcher\necho starting\n").unwrap();
        std::fs::write(scan_dir.join("linux64/libsteam_api.so"), fake_elf64_so(62, 3)).unwrap();
        assert_eq!(
            resolve_linux_binary_kind(&generic_script, &scan_dir),
            BinaryKind::LinuxX86_64ViaFex
        );

        // 4. Direct ELF64 binary returns immediately without scanning
        let direct_arm = x64_game_dir.join("direct_arm64");
        std::fs::write(&direct_arm, sample_elf(2, 183)).unwrap();
        assert_eq!(
            resolve_linux_binary_kind(&direct_arm, &x64_game_dir),
            BinaryKind::NativeArm64
        );
    }

    #[test]
    fn resolve_linux_binary_kind_fails_closed_on_dual_arch_traversal_and_symlinks() {
        let tmp = tempfile::tempdir().expect("tempdir");

        // 1. Dual-arch script references both x86_64 and aarch64 -> fail closed to LinuxScript
        let dual_dir = tmp.path().join("dual_script");
        std::fs::create_dir_all(&dual_dir).unwrap();
        let dual_sh = dual_dir.join("run.sh");
        std::fs::write(
            &dual_sh,
            b"#!/bin/sh\nif [ \"$(uname -m)\" = aarch64 ]; then exec ./game.arm64; else exec ./game.x86_64; fi\n",
        )
        .unwrap();
        std::fs::write(dual_dir.join("game.arm64"), sample_elf(2, 183)).unwrap();
        std::fs::write(dual_dir.join("game.x86_64"), sample_elf(2, 62)).unwrap();
        assert_eq!(resolve_linux_binary_kind(&dual_sh, &dual_dir), BinaryKind::LinuxScript);

        // 2. Dual-arch install dir during bounded 1-level scan -> fail closed to LinuxScript
        let dual_scan = tmp.path().join("dual_scan");
        std::fs::create_dir_all(dual_scan.join("x86_64")).unwrap();
        std::fs::create_dir_all(dual_scan.join("aarch64")).unwrap();
        let scan_sh = dual_scan.join("run.sh");
        std::fs::write(&scan_sh, b"#!/bin/sh\necho launch\n").unwrap();
        std::fs::write(dual_scan.join("x86_64/game"), sample_elf(2, 62)).unwrap();
        std::fs::write(dual_scan.join("aarch64/game"), sample_elf(2, 183)).unwrap();
        assert_eq!(resolve_linux_binary_kind(&scan_sh, &dual_scan), BinaryKind::LinuxScript);

        // 3. Parent-directory traversal (`../`) and absolute paths are rejected
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let outside_elf = outside.join("evil_x64");
        std::fs::write(&outside_elf, sample_elf(2, 62)).unwrap();
        let trav_dir = tmp.path().join("trav_game");
        std::fs::create_dir_all(&trav_dir).unwrap();
        let trav_sh = trav_dir.join("run.sh");
        std::fs::write(
            &trav_sh,
            format!("#!/bin/sh\nexec ../outside/evil_x64 \"$@\"\nexec {} \"$@\"\n", outside_elf.display()),
        )
        .unwrap();
        assert_eq!(resolve_linux_binary_kind(&trav_sh, &trav_dir), BinaryKind::LinuxScript);

        // 4. Symlink targets and symlinked subdirs are rejected (O_NOFOLLOW + symlink_metadata)
        #[cfg(unix)]
        {
            let sym_dir = tmp.path().join("sym_game");
            std::fs::create_dir_all(&sym_dir).unwrap();
            let sym_sh = sym_dir.join("run.sh");
            std::fs::write(&sym_sh, b"#!/bin/sh\nexec ./linked_bin \"$@\"\nexec ./bin/evil_x64 \"$@\"\n").unwrap();
            std::os::unix::fs::symlink(&outside_elf, sym_dir.join("linked_bin")).unwrap();
            std::os::unix::fs::symlink(&outside, sym_dir.join("bin")).unwrap();
            assert_eq!(resolve_linux_binary_kind(&sym_sh, &sym_dir), BinaryKind::LinuxScript);

            // Symlinked wrapper script itself fails closed
            let link_sh = sym_dir.join("link_run.sh");
            std::os::unix::fs::symlink(&sym_sh, &link_sh).unwrap();
            assert_eq!(resolve_linux_binary_kind(&link_sh, &sym_dir), BinaryKind::LinuxScript);
        }
    }

    #[test]
    fn p09b_06_08_launch_config_backup_migration_and_verified_rollback_preserves_neighbors_and_vdf() {
        // FIPS 180-4 SHA-256 test vector.
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("aurora");
        let steam_vdf = tmp.path().join("steam/config/config.vdf");
        std::fs::create_dir_all(steam_vdf.parent().unwrap()).unwrap();
        let vdf_bytes = b"\"InstallConfigStore\" { \"CompatToolMapping\" {} }\n";
        std::fs::write(&steam_vdf, vdf_bytes).unwrap();

        let sora_cfg = AppRuntimeConfig {
            schema: SCHEMA_VERSION,
            compat_tool: Some("proton_11-arm64".into()),
            arm_guest_steamclient: false,
            prefer_wayland_proton: true,
            resolution_override: Some("1280x720".into()),
            apply_resolution_to_internal: false,
        };
        let tunic_neighbor = AppRuntimeConfig {
            schema: SCHEMA_VERSION,
            compat_tool: Some("WC-Proton-GE-10".into()),
            arm_guest_steamclient: true,
            prefer_wayland_proton: false,
            resolution_override: Some("Default".into()),
            apply_resolution_to_internal: false,
        };
        save_to(&base, 3447040, &sora_cfg).unwrap();
        save_to(&base, 553420, &tunic_neighbor).unwrap();
        let sora_original_bytes = std::fs::read(config_path_in(&base, 3447040)).unwrap();
        let tunic_original_bytes = std::fs::read(config_path_in(&base, 553420)).unwrap();
        assert!(!config_path_in(&base, 210970).exists());

        // Capture isolated pre-update backup for Sora (existing) + App 210970 (absent),
        // persist to disk, reload, and verify cryptographic integrity.
        let backup_file = tmp.path().join("backups/vela-pre-update.json");
        let captured =
            LaunchConfigBackup::capture_apps(&base, "vela-0.25.1-to-0.32.1", &[210970, 3447040, 3447040])
                .unwrap();
        assert_eq!(captured.entries.len(), 2);
        captured.save_to_file(&backup_file).unwrap();
        let reloaded = LaunchConfigBackup::load_from_file(&backup_file).unwrap();
        assert_eq!(reloaded, captured);
        assert!(reloaded.verify_matches(&base).unwrap());

        // Simulate Vela migration mutating 3447040 and creating a new 210970 config.
        let migrated_sora = AppRuntimeConfig {
            resolution_override: Some("Default".into()),
            ..sora_cfg.clone()
        };
        save_to(&base, 3447040, &migrated_sora).unwrap();
        save_to(
            &base,
            210970,
            &AppRuntimeConfig {
                resolution_override: Some("Native".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!reloaded.verify_matches(&base).unwrap());
        assert!(config_path_in(&base, 210970).is_file());

        // P09b.08 rollback restores 3447040 byte-for-byte, removes newly created 210970,
        // and leaves neighbor 553420 and Steam config.vdf completely untouched.
        assert_eq!(reloaded.rollback_to(&base).unwrap(), 2);
        assert!(reloaded.verify_matches(&base).unwrap());
        assert_eq!(std::fs::read(config_path_in(&base, 3447040)).unwrap(), sora_original_bytes);
        assert!(!config_path_in(&base, 210970).exists());
        assert_eq!(std::fs::read(config_path_in(&base, 553420)).unwrap(), tunic_original_bytes);
        assert_eq!(std::fs::read(&steam_vdf).unwrap(), vdf_bytes);

        // Automatic rollback when a mid-migration step fails leaves zero residual mutations.
        let err = LaunchConfigBackup::migrate_with_rollback(
            &base,
            "vela-failed-migration",
            &[3447040, 210970],
            |dir| -> Result<(), &'static str> {
                save_to(dir, 3447040, &migrated_sora).unwrap();
                save_to(dir, 210970, &migrated_sora).unwrap();
                Err("checksum mismatch mid-migration")
            },
        )
        .unwrap_err();
        match err {
            LaunchConfigMigrationError::MigrationFailed {
                error,
                rollback_error,
            } => {
                assert_eq!(error, "checksum mismatch mid-migration");
                assert!(rollback_error.is_none());
            }
            LaunchConfigMigrationError::Backup(e) => panic!("unexpected backup error: {e}"),
        }
        assert_eq!(std::fs::read(config_path_in(&base, 3447040)).unwrap(), sora_original_bytes);
        assert!(!config_path_in(&base, 210970).exists());
        assert_eq!(std::fs::read(config_path_in(&base, 553420)).unwrap(), tunic_original_bytes);

        // Tampered or truncated backup manifests fail closed without touching live configs.
        let mut tampered = reloaded.clone();
        tampered.entries[1].raw_bytes = Some(b"{\"tampered\":true}".to_vec());
        assert!(tampered.verify_integrity().is_err());
        assert!(tampered.rollback_to(&base).is_err());
        let raw_backup = std::fs::read_to_string(&backup_file).unwrap();
        let bad_backup_file = tmp.path().join("backups/tampered.json");
        std::fs::write(&bad_backup_file, raw_backup.replace("vela-0.25.1-to-0.32.1", "vela-tampered"))
            .unwrap();
        assert!(LaunchConfigBackup::load_from_file(&bad_backup_file).is_err());
        assert_eq!(std::fs::read(config_path_in(&base, 3447040)).unwrap(), sora_original_bytes);

        // capture_all discovers all existing valid app configs cleanly.
        let all = LaunchConfigBackup::capture_all(&base, "full-pre-update").unwrap();
        assert_eq!(
            all.entries.iter().map(|e| e.app_id).collect::<Vec<_>>(),
            vec![553420, 3447040]
        );
        assert!(all.verify_matches(&base).unwrap());
    }

    #[test]
    fn default_and_strict_launch_options_hardening_quotes_home_vela_npufg_and_cross_env_isolation() {
        // 1. Safe HOME expansion rejects empty, relative, and control-char values.
        assert_eq!(
            expand_default_wrapper_home("~/.local/share/vela/bin/vela-launch", Some("")),
            "~/.local/share/vela/bin/vela-launch"
        );
        assert_eq!(
            expand_default_wrapper_home("~/.local/share/vela/bin/vela-launch", Some("relative/home")),
            "~/.local/share/vela/bin/vela-launch"
        );
        assert_eq!(
            expand_default_wrapper_home("~/.local/share/vela/bin/vela-launch", Some("/home/bad\nuser")),
            "~/.local/share/vela/bin/vela-launch"
        );
        assert_eq!(
            expand_default_wrapper_home("~/.local/share/vela/bin/vela-launch", Some("/home/fixture/")),
            "/home/fixture/.local/share/vela/bin/vela-launch"
        );

        // 2. Unclosed quotes fail closed in BOTH default and strict modes.
        for bad_quote in ["FOO='unclosed %command%", r#"~/.local/share/vela/bin/vela-launch "%command%"#] {
            assert!(validate_per_game_launch_options_default(bad_quote, Some("/home/fixture")).is_err());
            assert!(validate_per_game_launch_options_with_strict(bad_quote, true).is_err());
        }

        // 3. Default mode: last-assignment-wins, env -u, VELA_NPUFG conflict, and non-command paths.
        assert!(validate_per_game_launch_options_default(
            "ENABLE_VELA=1 ENABLE_VELA=0 lsfg-vk %command%",
            Some("/home/fixture"),
        )
        .is_ok());
        assert!(validate_per_game_launch_options_default(
            "ENABLE_VELA=1 env -u ENABLE_VELA lsfg-vk %command%",
            Some("/home/fixture"),
        )
        .is_ok());
        assert!(validate_per_game_launch_options_default(
            "VELA_NPUSR=1 VELA_NPUFG=0 lsfg-vk %command%",
            Some("/home/fixture"),
        )
        .is_ok());
        assert!(validate_per_game_launch_options_default(
            "VELA_NPUFG=1 lsfg-vk %command%",
            Some("/home/fixture"),
        )
        .is_err());
        assert!(validate_per_game_launch_options_with_strict("VELA_NPUFG=1 lsfg-vk %command%", true).is_err());
        assert!(validate_per_game_launch_options_default(
            "env STEAM_DIR=/opt/Steam ~/.local/share/vela/bin/vela-launch %command%",
            Some("/home/fixture"),
        )
        .is_ok());
        assert!(validate_per_game_launch_options_default(
            "gamescope --backup=/tmp/vela lsfg-vk %command%",
            Some("/home/fixture"),
        )
        .is_ok());
        assert!(validate_per_game_launch_options_default(
            r#"env -S "steam -silent" %command%"#,
            Some("/home/fixture"),
        )
        .is_err());

        // 4. prepare_per_game_launch catches cross-boundary extra_env vs wrapper conflicts,
        //    scrubs AURORA_ODIN_SESSION, and respects env wrapper Wayland overrides.
        let tmp = tempfile::tempdir().unwrap();
        let game_dir = tmp.path().join("steamapps/common/Sora");
        std::fs::create_dir_all(&game_dir).unwrap();
        let tools = sample_tools();
        let cfg = AppRuntimeConfig {
            compat_tool: Some("proton_11-arm64".into()),
            prefer_wayland_proton: true,
            ..Default::default()
        };
        let wayland_ctx = ProtonWaylandContext {
            wayland_display: Some("wayland-1"),
            gamescope_active: false,
            steam_input_active: false,
        };

        let conflict_extra = BTreeMap::from([("VELA_NPUFG".into(), "1".into())]);
        let conflict_req = PerGameLaunchRequest {
            app_id: 3447040,
            install_dir: &game_dir,
            require_manifest: false,
            offline: true,
            launch_options: "lsfg-vk %command%",
            extra_env: &conflict_extra,
            wayland_preference: ProtonWaylandPreference::PreferWayland,
            wayland_ctx,
            resolve: windows_input(BinaryKind::WindowsX64ViaProtonFex, &cfg, &tools),
            prefer_arm64: true,
        };
        let diag = prepare_per_game_launch(&conflict_req).unwrap_err();
        assert_eq!(diag.fault, OrdinaryLaunchFault::InvalidLaunchPreferenceOrOptions);
        assert!(!diag.should_request_steam_handoff);

        let clean_extra = BTreeMap::from([("AURORA_ODIN_SESSION".into(), "1".into())]);
        let clean_req = PerGameLaunchRequest {
            app_id: 3447040,
            install_dir: &game_dir,
            require_manifest: false,
            offline: true,
            launch_options: "env AURORA_ODIN_SESSION=1 PROTON_ENABLE_WAYLAND=0 %command% -novid",
            extra_env: &clean_extra,
            wayland_preference: ProtonWaylandPreference::PreferWayland,
            wayland_ctx,
            resolve: windows_input(BinaryKind::WindowsX64ViaProtonFex, &cfg, &tools),
            prefer_arm64: true,
        };
        let spec = prepare_per_game_launch(&clean_req).unwrap();
        assert!(!spec.env.contains_key("AURORA_ODIN_SESSION"));
        assert!(!spec.wrapper.iter().any(|w| w.starts_with("AURORA_ODIN_SESSION=")));
        assert!(!spec.env.contains_key(ENV_PROTON_ENABLE_WAYLAND));
        assert!(!spec.env.contains_key(ENV_DISABLE_WINE_WAYLAND_OVERLAY));
    }

    #[test]
    fn w54w_override_lifecycle_is_local() {
        // Real per-app envelope transactions, an explicitly supplied synthetic root.
        // App identifiers are local fixture values, never installed games.
        let root = tempfile::tempdir().unwrap();
        let (steam, shortcut, android): (AppId, AppId, AppId) = (11, 0x8000_0012, 0x8000_0013);
        let mut tools = sample_tools();
        let arm = "proton_11-arm64";
        let wc = "WC-Proton-GE-10";
        let android_pin = "lepton_armada";
        let installed = AppRuntimeConfig {
            compat_tool: Some(wc.into()), prefer_wayland_proton: true,
            resolution_override: Some("1280x720".into()), ..Default::default()
        };
        save_to(root.path(), steam, &installed).unwrap();
        save_to(root.path(), shortcut, &AppRuntimeConfig {
            compat_tool: Some(arm.into()), ..Default::default()
        }).unwrap();
        save_to(root.path(), android, &AppRuntimeConfig {
            compat_tool: Some(android_pin.into()), ..Default::default()
        }).unwrap();
        let other_bytes = |id| std::fs::read(config_path_in(root.path(), id)).unwrap();
        let shortcut_bytes = other_bytes(shortcut);
        let android_bytes = other_bytes(android);
        let unchanged_others = || {
            assert_eq!(other_bytes(shortcut), shortcut_bytes);
            assert_eq!(other_bytes(android), android_bytes);
            assert_eq!(load_from(root.path(), shortcut).compat_tool.as_deref(), Some(arm));
            assert_eq!(load_from(root.path(), android).compat_tool.as_deref(), Some(android_pin));
        };
        let resolve = |cfg: &AppRuntimeConfig, global: Option<&str>, mapped: Option<&str>, roster: &[DiscoveredTool] | {
            let mut input = windows_input(BinaryKind::WindowsX64ViaProtonFex, cfg, roster);
            input.global_proton = global;
            input.steam_default_tool = mapped;
            resolve_runtime(&input, true)
        };
        let key = |res: RuntimeResolution| match res.effective {
            EffectiveRuntime::WindowsViaProton { tool_name, .. } => tool_name,
            other => panic!("expected Proton tool, got {other:?}"),
        };
        // An exact saved per-game pin wins even if the global choice becomes unavailable.
        for global in [None, Some(arm), Some("removed-global")] {
            assert_eq!(key(resolve(&load_from(root.path(), steam), global, Some(arm), &tools)), wc);
            unchanged_others();
        }
        // Registry removal must not silently switch a pinned title to a valid
        // global or Steam mapping. Keep settings intact and expose recovery.
        tools.retain(|t| t.name != wc);
        let before = other_bytes(steam);
        let stale = load_from(root.path(), steam);
        let unavailable = resolve(&stale, Some(arm), Some(arm), &tools);
        assert!(!unavailable.selected_tool_valid);
        assert!(matches!(&unavailable.effective, EffectiveRuntime::Unavailable { reason } if reason.contains(wc)));
        let diagnostic = diagnose_runtime_resolution(&unavailable, &stale).unwrap();
        assert_eq!(diagnostic.fault, OrdinaryLaunchFault::MissingCompatTool);
        assert!(diagnostic.full_message().contains(wc));
        assert!(!diagnostic.should_request_steam_handoff && !diagnostic.may_start_steam_or_host && !diagnostic.mutates_steam_vdf);
        let rejected = update_file_checked(root.path(), steam, |file| {
            apply_compat_tool_choice(&mut file.runtime.compat_tool, Some(Some(wc)), Some("removed-tool"),
                true, || tools.clone())
        });
        assert!(rejected.is_err());
        assert_eq!(other_bytes(steam), before);
        unchanged_others();

        // Reset explicitly, never as a side effect of failure. Preserve remaining
        // per-game fields and other titles; the next resolve observes current global.
        let reset = reset_compat_preference_in(root.path(), steam).unwrap();
        assert_eq!(reset, AppRuntimeConfig { compat_tool: None, ..installed.clone() });
        assert_eq!(load_from(root.path(), steam), reset);
        assert_eq!(key(resolve(&reset, Some(arm), None, &tools)), arm);
        let global_missing = resolve(&reset, Some("removed-global"), Some(arm), &tools);
        assert!(matches!(&global_missing.effective, EffectiveRuntime::Unavailable { reason } if reason.contains("Settings")));
        let diagnostic = diagnose_runtime_resolution(&global_missing, &reset).unwrap();
        assert_eq!(diagnostic.fault, OrdinaryLaunchFault::MissingCompatTool);
        assert!(diagnostic.full_message().contains("removed-global"));
        assert!(!diagnostic.should_request_steam_handoff && !diagnostic.may_start_steam_or_host && !diagnostic.mutates_steam_vdf);
        assert_eq!(key(resolve(&reset, None, Some("4628740"), &tools)), arm);
        assert_eq!(load_from(root.path(), steam), reset);
        unchanged_others();

        // A dual-build title uses its native ARM binary despite a stale Windows
        // default unless the explicit Steam policy forces the Windows build.
        let mut dual = windows_input(BinaryKind::NativeArm64, &reset, &tools);
        dual.has_native_build = true;
        dual.global_proton = Some("removed-global");
        assert_eq!(resolve_runtime(&dual, true).effective, EffectiveRuntime::NativeArm64);
        dual.steam_forced_tool = true;
        dual.binary = BinaryKind::WindowsX64ViaProtonFex;
        assert!(matches!(resolve_runtime(&dual, true).effective, EffectiveRuntime::Unavailable { .. }));
        dual.global_proton = None;
        dual.steam_default_tool = Some("4628740");
        assert_eq!(key(resolve_runtime(&dual, true)), arm);
        unchanged_others();
    }


    #[test]
    fn w54w_scoped_shortcuts_do_not_inherit_other_app_pins() {
        let root = tempfile::tempdir().unwrap();
        let (windows, android): (AppId, AppId) = (0x8000_0021, 0x8000_0022);
        for (id, pin) in [(windows, "proton_11-arm64"), (android, "lepton_armada")] {
            save_to(root.path(), id, &AppRuntimeConfig {
                compat_tool: Some(pin.into()), ..Default::default()
            }).unwrap();
        }
        let saved = |id| load_from(root.path(), id).compat_tool;
        use super::super::shortcut_compat_choice as pin;
        use super::super::non_steam_shortcut_compat_pin as route;
        // The live shortcut path uses the caller's scoped choice rather than
        // falling back to a coincidentally matching numeric shortcut id.
        let win = pin(Some(Some("proton_11-arm64")), || saved(android));
        assert_eq!(route(true, win.as_deref()), Ok(Some(Some("proton_11-arm64"))));
        let apk = pin(Some(Some("lepton_armada")), || saved(windows));
        assert_eq!(route(false, apk.as_deref()), Ok(Some(Some("lepton_armada"))));
        let automatic_win = pin(Some(None), || saved(android));
        assert_eq!(route(true, automatic_win.as_deref()), Ok(Some(None)));
        let automatic_apk = pin(Some(None), || saved(windows));
        assert_eq!(route(false, automatic_apk.as_deref()), Ok(None));
        let legacy_win = pin(None, || saved(windows));
        assert_eq!(route(true, legacy_win.as_deref()), Ok(Some(Some("proton_11-arm64"))));
        let legacy_apk = pin(None, || saved(android));
        assert_eq!(route(false, legacy_apk.as_deref()), Ok(Some(Some("lepton_armada"))));
        let apk_bytes = std::fs::read(config_path_in(root.path(), android)).unwrap();
        reset_compat_preference_in(root.path(), windows).unwrap();
        assert_eq!(saved(windows), None);
        assert_eq!(saved(android).as_deref(), Some("lepton_armada"));
        assert_eq!(std::fs::read(config_path_in(root.path(), android)).unwrap(), apk_bytes);
    }

}
