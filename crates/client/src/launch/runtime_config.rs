//! Per-game Compatibility & Runtime configuration, binary inspection,
//! offline-verified ARM64 guest Steamworks DLL safety, and runtime resolution.
//!
//! All per-game selections persist exclusively under Aurora's local per-app
//! config directory (`<aurora_config_dir>/app-config/<app_id>.json`) and never
//! mutate Steam's global `config.vdf` or `CompatToolMapping`.

use model::{AppId, LaunchOption, OwnedApp};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Environment variable signalling per-game opt-in to Aurora's offline-verified
/// 32/64-bit Steamworks compatibility layer on ARM64. Default is OFF.
pub const ENV_ARM_GUEST_STEAMCLIENT: &str = "AURORA_ARM_GUEST_STEAMCLIENT";

/// Schema version for per-app runtime config files.
pub const SCHEMA_VERSION: u32 = 1;

/// Fixed filenames of the offline-verified 32/64-bit guest DLL pair
/// (matching `tools/odin3-guest-pair.py` / `tools/odin3_client.py`).
pub const GUEST_DLL_NAMES: [&str; 2] = ["steamclient32.dll", "steamclient64.dll"];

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
}

impl Default for AppRuntimeConfig {
    fn default() -> Self {
        Self {
            schema: SCHEMA_VERSION,
            compat_tool: None,
            arm_guest_steamclient: false,
        }
    }
}

impl AppRuntimeConfig {
    pub fn is_default(&self) -> bool {
        self.compat_tool.is_none() && !self.arm_guest_steamclient
    }

    pub fn sanitized(mut self) -> Self {
        self.schema = SCHEMA_VERSION;
        self.compat_tool = sanitize_tool_name(self.compat_tool.as_deref());
        self
    }
}

fn sanitize_tool_name(name: Option<&str>) -> Option<String> {
    let trimmed = name?.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_owned())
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

/// Complete runtime inspection result for UI display and preflight resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeResolution {
    pub binary: BinaryKind,
    pub effective: EffectiveRuntime,
    pub guest_steamclient: GuestSteamclientState,
    pub selected_tool_valid: bool,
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

/// Path to Aurora's local per-app runtime config file under `base_dir`.
pub fn config_path_in(base_dir: &Path, app_id: AppId) -> PathBuf {
    base_dir.join("app-config").join(format!("{app_id}.json"))
}

/// Load per-app runtime config from `base_dir` (read-only, refuses symlinks, fails safe to defaults).
pub fn load_from(base_dir: &Path, app_id: AppId) -> AppRuntimeConfig {
    if app_id == 0 {
        return AppRuntimeConfig::default();
    }
    let path = config_path_in(base_dir, app_id);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return AppRuntimeConfig::default();
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_CONFIG_BYTES {
        return AppRuntimeConfig::default();
    }
    let Ok(bytes) = std::fs::read(&path) else {
        return AppRuntimeConfig::default();
    };
    serde_json::from_slice::<AppRuntimeConfig>(&bytes)
        .map(AppRuntimeConfig::sanitized)
        .unwrap_or_default()
}

/// Persist per-app runtime config under `base_dir` using private atomic writes.
/// Removes the per-app file when all fields return to safe defaults.
pub fn save_to(base_dir: &Path, app_id: AppId, cfg: &AppRuntimeConfig) -> std::io::Result<()> {
    if app_id == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "app_id 0 cannot have a per-app runtime config",
        ));
    }
    let normalized = cfg.clone().sanitized();
    let path = config_path_in(base_dir, app_id);
    if normalized.is_default() {
        if let Ok(meta) = std::fs::symlink_metadata(&path)
            && meta.file_type().is_symlink()
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "refusing to remove symlinked app config",
            ));
        }
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        };
    }
    let json = serde_json::to_vec_pretty(&normalized)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    crate::store::write_private(&path, &json)
}

/// Read the cached (or lazily loaded) per-app runtime config from Aurora's config directory.
pub fn get(app_id: AppId) -> AppRuntimeConfig {
    if app_id == 0 {
        return AppRuntimeConfig::default();
    }
    if let Some(cached) = CACHE.lock().unwrap().get(&app_id).cloned() {
        return cached;
    }
    let mut loaded = load_from(&crate::store::config_dir(), app_id);
    if loaded.compat_tool.is_none() {
        loaded.compat_tool = super::app_proton_in_memory(app_id);
    }
    let mut guard = CACHE.lock().unwrap();
    guard.entry(app_id).or_insert_with(|| loaded).clone()
}

/// Return the persisted compatibility tool from Aurora's per-app config if present.
pub(super) fn saved_compat_tool(app_id: AppId) -> Option<String> {
    if app_id == 0 {
        return None;
    }
    if let Some(cached) = CACHE.lock().unwrap().get(&app_id) {
        return cached.compat_tool.clone();
    }
    let loaded = load_from(&crate::store::config_dir(), app_id);
    let tool = loaded.compat_tool.clone();
    CACHE.lock().unwrap().insert(app_id, loaded);
    tool
}

/// Keep the in-memory cache aligned when legacy callers update `set_app_proton`.
pub(super) fn sync_cached_compat_tool(app_id: AppId, tool: Option<String>) {
    if app_id == 0 {
        return;
    }
    let sanitized = sanitize_tool_name(tool.as_deref());
    let mut cache = CACHE.lock().unwrap();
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
    let normalized = cfg.sanitized();
    save_to(&crate::store::config_dir(), app_id, &normalized)?;
    CACHE.lock().unwrap().insert(app_id, normalized.clone());
    super::set_app_proton(app_id, normalized.compat_tool.clone());
    *super::MODE_CACHE.lock().unwrap() = None;
    crate::preferences_changed();
    Ok(normalized)
}

/// Update and persist only the per-game compatibility tool override.
pub fn set_compat_tool(app_id: AppId, tool: Option<String>) -> std::io::Result<AppRuntimeConfig> {
    let mut cfg = get(app_id);
    cfg.compat_tool = sanitize_tool_name(tool.as_deref());
    save(app_id, cfg)
}

/// Update and persist only the per-game `AURORA_ARM_GUEST_STEAMCLIENT` opt-in toggle.
pub fn set_arm_guest_steamclient(app_id: AppId, enabled: bool) -> std::io::Result<AppRuntimeConfig> {
    let mut cfg = get(app_id);
    cfg.arm_guest_steamclient = enabled;
    save(app_id, cfg)
}

/// Whether the user has explicitly opted this game into `AURORA_ARM_GUEST_STEAMCLIENT`.
/// Defaults to `false` (OFF).
pub fn arm_guest_steamclient_opted_in(app_id: AppId) -> bool {
    get(app_id).arm_guest_steamclient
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
    let cap = (meta.len() as usize).min(MAX_PE_HEAD);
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
    validate_guest_pe_prefix(&head, meta.len(), bits)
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

/// Return the verified guest DLL for `app_id` only if the user explicitly opted
/// in for this game AND both 32-bit and 64-bit guest DLLs pass PE verification.
pub fn verified_arm_guest_dll(app_id: AppId, is64: bool) -> Option<PathBuf> {
    if app_id == 0 || !arm_guest_steamclient_opted_in(app_id) {
        return None;
    }
    let (dll32, dll64) = verified_guest_pair()?;
    Some(if is64 { dll64 } else { dll32 })
}

/// Launch-time gate for `AURORA_ARM_GUEST_STEAMCLIENT`.
/// Enforces:
/// - Default OFF (requires explicit per-game opt-in),
/// - NEVER bypasses Steam DRM,
/// - NEVER bypasses anti-cheat,
/// - Only applies to Windows x86/x64 executables running under Proton,
/// - Requires a valid offline-verified 32/64-bit DLL pair beside Aurora.
#[cfg_attr(windows, allow(dead_code))]
#[allow(dead_code)]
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

/// Discover installed Proton and Wine Cellar compatibility tools (deduplicated).
pub fn discovered_tools() -> Vec<DiscoveredTool> {
    let Some(root) = local::find_steam_root() else {
        return Vec::new();
    };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for tool in local::compat::compat_tools(&root) {
        if matches!(tool.name.as_str(), "" | super::NATIVE | super::DEFAULT_PROTON) {
            continue;
        }
        if !seen.insert(tool.name.to_ascii_lowercase()) {
            continue;
        }
        let origin = if tool.app_id.is_some() {
            CompatToolOrigin::ValveProton
        } else if tool.is_wine_cellar() {
            CompatToolOrigin::WineCellar
        } else {
            CompatToolOrigin::CustomCompatTool
        };
        let arm64 = tool.is_arm64();
        out.push(DiscoveredTool {
            name: tool.name,
            display: tool.display,
            origin,
            arm64,
        });
    }
    out
}

fn find_discovered<'a>(tools: &'a [DiscoveredTool], name: &str) -> Option<&'a DiscoveredTool> {
    tools.iter().find(|t| t.name.eq_ignore_ascii_case(name)).or_else(|| {
        if name.eq_ignore_ascii_case("proton11_arm64") {
            tools.iter().find(|t| t.name.eq_ignore_ascii_case("proton_11-arm64"))
        } else {
            None
        }
    })
}

fn pick_auto_tool<'a>(
    tools: &'a [DiscoveredTool],
    global_proton: Option<&str>,
    steam_default: Option<&str>,
    prefer_arm64: bool,
) -> Result<&'a DiscoveredTool, String> {
    if let Some(global) = global_proton.map(str::trim).filter(|s| !s.is_empty()) {
        return find_discovered(tools, global).ok_or_else(|| {
            "The Proton version selected in Settings is unavailable. Check Settings or choose a version for this game."
                .to_owned()
        });
    }
    if let Some(mapped) = steam_default.map(str::trim).filter(|s| !s.is_empty())
        && let Some(found) = find_discovered(tools, mapped)
    {
        return Ok(found);
    }
    let rank = |t: &&DiscoveredTool| {
        let arch_match = t.arm64 == prefer_arm64;
        if matches!(t.name.as_str(), "proton_experimental" | "proton-experimental-arm64") {
            return (arch_match, 2u8, 0u32);
        }
        let base = t.name.strip_suffix("-arm64").unwrap_or(&t.name);
        let version: u32 = base.strip_prefix("proton_").and_then(|v| v.parse().ok()).unwrap_or(0);
        (arch_match, u8::from(version > 0), version)
    };
    tools.iter().max_by_key(rank).ok_or_else(|| {
        "No compatible Proton installation was found. Check the library drive and installed tools."
            .to_owned()
    })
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

/// Pure, deterministic per-game runtime and guest-DLL safety resolver.
pub fn resolve_runtime(input: &ResolveInput<'_>, prefer_arm64: bool) -> RuntimeResolution {
    let choice = sanitize_tool_name(input.config.compat_tool.as_deref());
    let (effective, selected_tool_valid) = match choice.as_deref() {
        Some(super::NATIVE) => {
            if input.has_native_build {
                (native_runtime(input.binary), true)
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
            if !input.has_windows_build {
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
            if !input.has_windows_build {
                (
                    EffectiveRuntime::Unavailable {
                        reason: "The installed game files do not match the saved platform. Open Compatibility and choose an installed version."
                            .to_owned(),
                    },
                    false,
                )
            } else if let Some(tool) = find_discovered(input.discovered_tools, named) {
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
                        reason: "The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility."
                            .to_owned(),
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
    };

    // Guest Steamworks DLL safety: DRM and anti-cheat ALWAYS block unconditionally,
    // regardless of the per-game opt-in state.
    let guest_steamclient = if input.has_steam_drm {
        GuestSteamclientState::BlockedDrm
    } else if let Some(ac) = input.anti_cheat {
        GuestSteamclientState::BlockedAntiCheat(ac.to_owned())
    } else if !matches!(
        effective,
        EffectiveRuntime::WindowsViaProton { is_64bit: Some(_), .. }
    ) {
        GuestSteamclientState::NotApplicable
    } else if !input.config.arm_guest_steamclient {
        GuestSteamclientState::Off
    } else if !input.verified_guest_pair_present {
        GuestSteamclientState::MissingVerifiedPair
    } else {
        GuestSteamclientState::Active
    };

    RuntimeResolution {
        binary: input.binary,
        effective,
        guest_steamclient,
        selected_tool_valid,
    }
}

/// Complete read-only snapshot for the Big Picture "Compatibility & Runtime" panel.
#[derive(Clone, Debug)]
pub struct GameRuntimeSnapshot {
    pub config: AppRuntimeConfig,
    pub tools: Vec<DiscoveredTool>,
    pub default_tool_display: Option<String>,
    pub has_native_build: bool,
    pub has_windows_build: bool,
    pub resolution: RuntimeResolution,
}

/// Perform a single bounded, read-only inspection of a game's runtime properties.
/// Callers in UI code should cache this result (never call per frame).
pub fn inspect_game(app: Option<&OwnedApp>, app_id: AppId, install_dir: &Path) -> GameRuntimeSnapshot {
    let config = get(app_id);
    let tools = discovered_tools();
    let root = local::find_steam_root();
    let steam_forced = root
        .as_deref()
        .is_some_and(|r| local::compat::forced_tool(r, app_id));
    let steam_default = root
        .as_deref()
        .and_then(|r| local::compat::tool_for(r, app_id))
        .map(|t| t.name);
    let global_proton = super::proton_override();
    let (binary, has_native_build, has_windows_build, chosen_exe) =
        detect_game_binary(app, install_dir, config.compat_tool.as_deref(), steam_forced);
    let has_steam_drm = super::steam_drm_marked(app_id)
        || chosen_exe.as_deref().is_some_and(super::has_steam_drm);
    let anti_cheat = app.and_then(|a| super::anti_cheat(a, install_dir));
    let verified_guest_pair_present = verified_guest_pair().is_some();

    let prefer_arm64 = cfg!(target_arch = "aarch64");
    let default_tool_display = pick_auto_tool(
        &tools,
        global_proton.as_deref(),
        steam_default.as_deref(),
        prefer_arm64,
    )
    .ok()
    .map(|t| t.display.clone());

    let resolution = resolve_runtime(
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

    GameRuntimeSnapshot {
        config,
        tools,
        default_tool_display,
        has_native_build,
        has_windows_build,
        resolution,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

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
        };

        // 1. Default OFF: even on clean Windows x64 with verified DLL pair present, guest layer stays OFF.
        let res_default = resolve_runtime(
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
        assert_eq!(res_default.guest_steamclient, GuestSteamclientState::Off);
        assert!(!res_default.guest_steamclient.is_active());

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
}
