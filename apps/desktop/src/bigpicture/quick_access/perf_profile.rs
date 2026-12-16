//! Per-game and global Performance & Display profile persistence and QAM controls (S04).
//!
//! Design invariants:
//! - Per-game profiles are bound strictly to a non-zero `AppId`. Turning off
//!   "Use per-game profile", exiting a game, or switching to another game
//!   immediately falls back to the global profile (or the new game's own
//!   enabled profile) with zero cross-game leakage.
//! - Persistence uses atomic temp-file + sync + rename under Aurora's config
//!   directory (`perf_profiles.json`), refusing symlinks and safely falling
//!   back to defaults on corrupt/truncated/unreadable files.
//! - Runtime/MangoHud environment export is a pure function that preserves
//!   Auto-HDR, Armada Control, LSFG-VK, and Vela variables untouched, and
//!   never touches Odin 3 NPU Power settings (100% read-only invariant).

use super::{DrawerRows, Frame, Step, choice, game_name, paint, qa_id, stepped, toggle_value};
use egui::{Align2, Id, pos2, vec2};
use i18n::t;
use model::AppId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use ui::{icons, widgets as w};

pub const SCHEMA_VERSION: u32 = 1;
pub const PROFILES_FILENAME: &str = "perf_profiles.json";
const MAX_PROFILE_BYTES: u64 = 1024 * 1024;

/// Auto-HDR and Wayland/display routing variables that performance profile export
/// must never overwrite, alter, or remove.
pub const PROTECTED_AUTO_HDR_VARS: &[&str] = &[
    "DXVK_HDR",
    "PROTON_ENABLE_HDR",
    "ENABLE_HDR_WSI",
    "WINE_ENABLE_HDR",
    "VK_HDR_ENABLE",
    "WAYLANDDRV_PRIMARY_MONITOR",
    "PROTON_ENABLE_WAYLAND",
    "PROTON_USE_WAYLAND",
    "WINE_GRAPHICS_DRIVER",
    "SDL_VIDEO_WAYLAND_SCALE_TO_DISPLAY",
    "VKD3D_CONFIG",
    "TU_DEBUG",
];

/// Armada Control, LSFG-VK, and Vela frame-generation/plugin variables that
/// performance profile export must never overwrite or conflict with.
pub const PROTECTED_PLUGIN_VARS: &[&str] = &[
    "DISABLE_LSFG_SGSR",
    "DISABLE_LSFG_VK",
    "ENABLE_LSFG_VK",
    "ENABLE_LSFG",
    "LSFG_PROCESS",
    "LSFG_MULTIPLIER",
    "ENABLE_VELA",
    "VELA_ENABLED",
    "VELA_FRAMEGEN",
    "DISABLE_VELA",
    "VELA_MODE",
];

/// Prefixes reserved for plugins and Odin 3 NPU/TDP power control (read-only invariant).
const PROTECTED_KEY_PREFIXES: &[&str] = &["ARMADA_", "LSFG_", "VELA_", "ODIN_NPU_", "NPU_", "TDP_", "POWER_LIMIT"];

const MANGOHUD_DETAILED_TOKENS: &[&str] = &[
    "cpu_stats",
    "gpu_stats",
    "cpu_temp",
    "gpu_temp",
    "ram",
    "vram",
    "frame_timing",
    "battery",
    "battery_watt",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FpsLimit {
    #[default]
    Off,
    #[serde(rename = "30")]
    Fps30,
    #[serde(rename = "40")]
    Fps40,
    #[serde(rename = "45")]
    Fps45,
    #[serde(rename = "60")]
    Fps60,
    #[serde(rename = "90")]
    Fps90,
    #[serde(rename = "120")]
    Fps120,
}

impl FpsLimit {
    pub const ALL: [Self; 7] = [
        Self::Off,
        Self::Fps30,
        Self::Fps40,
        Self::Fps45,
        Self::Fps60,
        Self::Fps90,
        Self::Fps120,
    ];

    pub const fn as_u32(self) -> Option<u32> {
        match self {
            Self::Off => None,
            Self::Fps30 => Some(30),
            Self::Fps40 => Some(40),
            Self::Fps45 => Some(45),
            Self::Fps60 => Some(60),
            Self::Fps90 => Some(90),
            Self::Fps120 => Some(120),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => t!("Off"),
            Self::Fps30 => "30 FPS",
            Self::Fps40 => "40 FPS",
            Self::Fps45 => "45 FPS",
            Self::Fps60 => "60 FPS",
            Self::Fps90 => "90 FPS",
            Self::Fps120 => "120 FPS",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefreshTarget {
    #[default]
    Auto,
    #[serde(rename = "60")]
    Hz60,
    #[serde(rename = "120")]
    Hz120,
}

impl RefreshTarget {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Hz60, Self::Hz120];

    pub const fn as_hz(self) -> Option<u32> {
        match self {
            Self::Auto => None,
            Self::Hz60 => Some(60),
            Self::Hz120 => Some(120),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => t!("Auto"),
            Self::Hz60 => "60 Hz",
            Self::Hz120 => "120 Hz",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayLevel {
    #[default]
    Off,
    Fps,
    Detailed,
}

impl OverlayLevel {
    pub const ALL: [Self; 3] = [Self::Off, Self::Fps, Self::Detailed];

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => t!("Off"),
            Self::Fps => "FPS",
            Self::Detailed => t!("Detailed"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScalingFilter {
    #[default]
    Linear,
    Nearest,
    Fsr,
}

impl ScalingFilter {
    pub const ALL: [Self; 3] = [Self::Linear, Self::Nearest, Self::Fsr];

    pub fn label(self) -> &'static str {
        match self {
            Self::Linear => t!("Linear"),
            Self::Nearest => t!("Nearest"),
            Self::Fsr => "FSR",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PerformanceProfile {
    pub fps_limit: FpsLimit,
    pub refresh_target: RefreshTarget,
    pub allow_tearing: bool,
    pub overlay_level: OverlayLevel,
    pub scaling_filter: ScalingFilter,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameProfileEntry {
    pub enabled: bool,
    pub profile: PerformanceProfile,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileScope {
    Global,
    PerGame(AppId),
}

fn default_version() -> u32 {
    SCHEMA_VERSION
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileStore {
    #[serde(default = "default_version")]
    pub version: u32,
    pub global: PerformanceProfile,
    pub per_game: BTreeMap<AppId, GameProfileEntry>,
}

impl Default for ProfileStore {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            global: PerformanceProfile::default(),
            per_game: BTreeMap::new(),
        }
    }
}

impl ProfileStore {
    /// Normalize invariants after deserialization or before persisting.
    pub fn sanitize(&mut self) {
        if self.version == 0 {
            self.version = SCHEMA_VERSION;
        }
        // AppID 0 is invalid and must never store a per-game override.
        self.per_game.remove(&0);
    }

    pub fn is_per_game_enabled(&self, app_id: Option<AppId>) -> bool {
        app_id
            .filter(|&id| id != 0)
            .is_some_and(|id| self.per_game.get(&id).is_some_and(|entry| entry.enabled))
    }

    pub fn active_scope(&self, app_id: Option<AppId>) -> ProfileScope {
        match app_id.filter(|&id| id != 0) {
            Some(id) if self.per_game.get(&id).is_some_and(|entry| entry.enabled) => ProfileScope::PerGame(id),
            _ => ProfileScope::Global,
        }
    }

    /// Resolve the active profile for `app_id`. Falls back cleanly to `global`
    /// whenever no game is running, `app_id == 0`, or the game's per-game toggle is off.
    pub fn active_profile(&self, app_id: Option<AppId>) -> PerformanceProfile {
        match self.active_scope(app_id) {
            ProfileScope::PerGame(id) => self.per_game.get(&id).map_or(self.global, |entry| entry.profile),
            ProfileScope::Global => self.global,
        }
    }

    /// Enable or disable the per-game profile for `app_id`.
    /// When enabling for the first time, seeds from a copy of the current global
    /// profile so toggling on never causes an unexpected settings jump.
    pub fn set_per_game_enabled(&mut self, app_id: AppId, enabled: bool) -> bool {
        if app_id == 0 {
            return false;
        }
        if enabled {
            if let Some(entry) = self.per_game.get_mut(&app_id) {
                if entry.enabled {
                    return false;
                }
                entry.enabled = true;
                true
            } else {
                self.per_game.insert(
                    app_id,
                    GameProfileEntry {
                        enabled: true,
                        profile: self.global,
                    },
                );
                true
            }
        } else if let Some(entry) = self.per_game.get_mut(&app_id) {
            if !entry.enabled {
                return false;
            }
            entry.enabled = false;
            true
        } else {
            false
        }
    }

    /// Mutate whichever profile is currently active for `app_id` (per-game if enabled,
    /// otherwise global). Never mutates any other game's entry.
    pub fn update_active(&mut self, app_id: Option<AppId>, mutate: impl FnOnce(&mut PerformanceProfile)) -> bool {
        let target = match self.active_scope(app_id) {
            ProfileScope::PerGame(id) => match self.per_game.get_mut(&id) {
                Some(entry) => &mut entry.profile,
                None => &mut self.global,
            },
            ProfileScope::Global => &mut self.global,
        };
        let before = *target;
        mutate(target);
        *target != before
    }

    /// Reset the currently active profile (per-game if enabled, else global) to defaults.
    pub fn reset_active(&mut self, app_id: Option<AppId>) -> bool {
        self.update_active(app_id, |profile| {
            *profile = PerformanceProfile::default();
        })
    }
}

// ---- Atomic JSON persistence ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadStatus {
    Loaded,
    Missing,
    CorruptFallback,
}

pub fn default_profiles_path() -> PathBuf {
    client::store::config_dir().join(PROFILES_FILENAME)
}

pub fn load_from_path(path: &Path) -> (ProfileStore, LoadStatus) {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return (ProfileStore::default(), LoadStatus::Missing);
        }
        Err(err) => {
            tracing::warn!("could not stat performance profiles at {}: {err}", path.display());
            return (ProfileStore::default(), LoadStatus::CorruptFallback);
        }
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_PROFILE_BYTES {
        tracing::warn!(
            "refusing unsafe or oversized performance profile file at {}, restoring defaults",
            path.display()
        );
        return (ProfileStore::default(), LoadStatus::CorruptFallback);
    }
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) => {
            tracing::warn!("could not open performance profiles at {}: {err}", path.display());
            return (ProfileStore::default(), LoadStatus::CorruptFallback);
        }
    };
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(64 * 1024));
    if let Err(err) = file.take(MAX_PROFILE_BYTES + 1).read_to_end(&mut bytes) {
        tracing::warn!("could not read performance profiles at {}: {err}", path.display());
        return (ProfileStore::default(), LoadStatus::CorruptFallback);
    }
    if bytes.len() as u64 > MAX_PROFILE_BYTES {
        tracing::warn!("performance profiles at {} exceeded size limit, restoring defaults", path.display());
        return (ProfileStore::default(), LoadStatus::CorruptFallback);
    }
    match serde_json::from_slice::<ProfileStore>(&bytes) {
        Ok(mut store) => {
            store.sanitize();
            (store, LoadStatus::Loaded)
        }
        Err(err) => {
            tracing::warn!(
                "corrupt performance profiles at {} ({err}), falling back to defaults",
                path.display()
            );
            (ProfileStore::default(), LoadStatus::CorruptFallback)
        }
    }
}

fn open_unique_temp(dir: &Path, base_name: &str) -> std::io::Result<(std::fs::File, PathBuf)> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..32 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".{base_name}.{pid}-{seq}.tmp"));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&candidate) {
            Ok(file) => return Ok((file, candidate)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate unique temporary file for performance profiles",
    ))
}

/// Persist `store` atomically (unique temp file in target dir -> write -> fsync -> rename).
pub fn save_to_path(path: &Path, store: &ProfileStore) -> std::io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing parent directory"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(dir)?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing to overwrite symlink performance profile file",
        ));
    }

    let mut clean = store.clone();
    clean.sanitize();
    let mut payload = serde_json::to_vec_pretty(&clean)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    payload.push(b'\n');

    let base_name = path.file_name().and_then(|n| n.to_str()).unwrap_or(PROFILES_FILENAME);
    let (mut file, tmp) = open_unique_temp(dir, base_name)?;
    let write_res = (|| -> std::io::Result<()> {
        file.write_all(&payload)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

// ---- Pure MangoHud & runtime environment override export ----

fn is_truthy(value: &str) -> bool {
    value == "1"
        || value.eq_ignore_ascii_case("true")
        || value.eq_ignore_ascii_case("on")
        || value.eq_ignore_ascii_case("yes")
}

fn is_falsy(value: &str) -> bool {
    value == "0"
        || value.eq_ignore_ascii_case("false")
        || value.eq_ignore_ascii_case("off")
        || value.eq_ignore_ascii_case("no")
}

/// Returns `true` for any environment key owned by Auto-HDR, Armada Control,
/// LSFG-VK, Vela, or Odin 3 NPU / vela-npu Power controls that must never be mutated.
pub fn is_protected_env_key(key: &str) -> bool {
    if PROTECTED_AUTO_HDR_VARS.contains(&key) || PROTECTED_PLUGIN_VARS.contains(&key) {
        return true;
    }
    let upper = key.to_ascii_uppercase();
    PROTECTED_KEY_PREFIXES.iter().any(|prefix| upper.starts_with(prefix))
        || upper.contains("VELA-NPU")
        || upper.contains("VELA_NPU")
        || upper.contains("_NPU_")
        || upper.ends_with("_NPU")
}

/// Detects whether LSFG-VK/SGSR or Vela frame generation is active in `existing_env`,
/// matching Aurora's Odin wrapper conflict detection rules.
fn has_active_framegen(existing_env: &BTreeMap<String, String>) -> bool {
    for (key, value) in existing_env {
        let value = value.trim();
        match key.as_str() {
            "DISABLE_LSFG_SGSR" | "DISABLE_LSFG_VK" | "DISABLE_VELA" if value == "0" => return true,
            "ENABLE_LSFG_VK" | "ENABLE_LSFG" | "ENABLE_VELA" | "VELA_ENABLED" | "VELA_FRAMEGEN"
                if is_truthy(value) =>
            {
                return true;
            }
            "LSFG_PROCESS" if !value.is_empty() => return true,
            "LSFG_MULTIPLIER" if !value.is_empty() && value != "0" && value != "1" => return true,
            "VELA_MODE"
                if !value.is_empty()
                    && !is_falsy(value)
                    && !value.eq_ignore_ascii_case("none")
                    && !value.eq_ignore_ascii_case("disabled") =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

fn mangohud_explicitly_disabled(existing_env: &BTreeMap<String, String>) -> bool {
    existing_env.get("MANGOHUD").is_some_and(|value| is_falsy(value.trim()))
}

fn merge_mangohud_config(existing: Option<&str>, overlay: OverlayLevel, fps_limit: FpsLimit) -> String {
    let mut tokens: Vec<String> = Vec::new();
    if let Some(raw) = existing {
        for part in raw.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let drop_display = part == "no_display" || part == "fps_only";
            let drop_fps = fps_limit.as_u32().is_some() && part.starts_with("fps_limit=");
            if !drop_display && !drop_fps {
                tokens.push(part.to_owned());
            }
        }
    }
    let push_unique = |list: &mut Vec<String>, token: &str| {
        if !list.iter().any(|existing| existing == token) {
            list.push(token.to_owned());
        }
    };
    match overlay {
        OverlayLevel::Off => push_unique(&mut tokens, "no_display"),
        OverlayLevel::Fps => push_unique(&mut tokens, "fps_only"),
        OverlayLevel::Detailed => {
            for token in MANGOHUD_DETAILED_TOKENS {
                push_unique(&mut tokens, token);
            }
        }
    }
    if let Some(fps) = fps_limit.as_u32() {
        tokens.push(format!("fps_limit={fps}"));
    }
    tokens.join(",")
}

/// Pure translation from an active `PerformanceProfile` to MangoHud / runtime env
/// overrides, respecting `existing_env` so Auto-HDR, Armada Control, LSFG-VK, Vela,
/// and Odin 3 NPU Power settings are never broken or modified.
pub fn build_runtime_env(
    profile: &PerformanceProfile,
    existing_env: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut overrides = BTreeMap::new();
    let framegen_active = has_active_framegen(existing_env);

    // 1. FPS limit + Performance overlay via MangoHud (unless user explicitly forced MANGOHUD=0).
    let needs_mangohud = profile.fps_limit.as_u32().is_some() || profile.overlay_level != OverlayLevel::Off;
    if let Some(fps) = profile.fps_limit.as_u32() {
        overrides.insert("AURORA_PERF_FPS_LIMIT".to_owned(), fps.to_string());
    }
    if needs_mangohud && !mangohud_explicitly_disabled(existing_env) {
        overrides.insert("MANGOHUD".to_owned(), "1".to_owned());
        let config = merge_mangohud_config(
            existing_env.get("MANGOHUD_CONFIG").map(String::as_str),
            profile.overlay_level,
            profile.fps_limit,
        );
        overrides.insert("MANGOHUD_CONFIG".to_owned(), config);
    }

    // 2. Refresh rate target (declarative hint; never writes sysfs or forces docked modes).
    if let Some(hz) = profile.refresh_target.as_hz() {
        overrides.insert("AURORA_PERF_REFRESH_HZ".to_owned(), hz.to_string());
    }

    // 3. Allow tearing (opt-in only; preserves explicit user/HDR present mode and framegen pacing).
    if profile.allow_tearing {
        overrides.insert("AURORA_PERF_ALLOW_TEARING".to_owned(), "1".to_owned());
        if !existing_env.contains_key("MESA_VK_WSI_PRESENT_MODE") && !framegen_active {
            overrides.insert("MESA_VK_WSI_PRESENT_MODE".to_owned(), "immediate".to_owned());
        }
    }

    // 4. Scaling filter (Linear is native default; FSR defers to LSFG-VK/Vela or explicit user vars).
    match profile.scaling_filter {
        ScalingFilter::Linear => {}
        ScalingFilter::Nearest => {
            overrides.insert("AURORA_PERF_SCALING_FILTER".to_owned(), "nearest".to_owned());
            if !existing_env.contains_key("WINE_FULLSCREEN_INTEGER_SCALING")
                && !existing_env.contains_key("WINE_FULLSCREEN_FSR")
                && !framegen_active
            {
                overrides.insert("WINE_FULLSCREEN_INTEGER_SCALING".to_owned(), "1".to_owned());
            }
        }
        ScalingFilter::Fsr => {
            overrides.insert("AURORA_PERF_SCALING_FILTER".to_owned(), "fsr".to_owned());
            if !existing_env.contains_key("WINE_FULLSCREEN_FSR")
                && !existing_env.contains_key("WINE_FULLSCREEN_INTEGER_SCALING")
                && !framegen_active
            {
                overrides.insert("WINE_FULLSCREEN_FSR".to_owned(), "1".to_owned());
            }
        }
    }

    // Defense-in-depth guard: never emit any protected Auto-HDR, plugin, or NPU power key.
    overrides.retain(|key, _| !is_protected_env_key(key));
    overrides
}

/// Produce a clean launch environment by cloning `baseline` and applying only the
/// active profile's safe overrides. Starting from `baseline` guarantees zero leakage
/// across game switches and preserves every Auto-HDR / plugin variable intact.
pub fn merge_runtime_env(
    profile: &PerformanceProfile,
    baseline: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut merged = baseline.clone();
    for (key, value) in build_runtime_env(profile, baseline) {
        merged.insert(key, value);
    }
    merged
}

// ---- QAM Performance tab controller ----

#[derive(Default)]
pub(super) struct Panel {
    loaded: bool,
    store: ProfileStore,
    last_app: Option<AppId>,
    corrupt_fallback: bool,
    save_error: bool,
}

impl Panel {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn invalidate(&mut self) {
        self.loaded = false;
        self.last_app = None;
        self.save_error = false;
    }

    /// Track active game transitions so switching games or exiting to the launcher
    /// immediately resets transient status and rebinds strictly to `active_app`.
    pub(super) fn observe_app(&mut self, active_app: Option<AppId>) -> bool {
        let normalized = active_app.filter(|&id| id != 0);
        if self.last_app != normalized {
            self.last_app = normalized;
            self.save_error = false;
            true
        } else {
            false
        }
    }

    fn ensure_loaded(&mut self, isolated: bool) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        if isolated {
            self.store = ProfileStore::default();
            self.corrupt_fallback = false;
            return;
        }
        let path = default_profiles_path();
        let (store, status) = load_from_path(&path);
        self.store = store;
        self.corrupt_fallback = status == LoadStatus::CorruptFallback;
    }

    fn persist(&mut self, isolated: bool) {
        if isolated {
            self.save_error = false;
            return;
        }
        let path = default_profiles_path();
        match save_to_path(&path, &self.store) {
            Ok(()) => {
                self.save_error = false;
                self.corrupt_fallback = false;
            }
            Err(err) => {
                tracing::warn!("could not save performance profiles to {}: {err}", path.display());
                self.save_error = true;
            }
        }
    }

    pub(super) fn show(
        &mut self,
        rows: &mut DrawerRows<'_>,
        f: &Frame<'_>,
        playing: Option<AppId>,
        step: Step,
    ) {
        let isolated = f.app.demo || std::env::var("AURORA_ISOLATED_PROBE").as_deref() == Ok("1");
        self.ensure_loaded(isolated);

        let active_app = playing.filter(|&id| id != 0);
        self.observe_app(active_app);

        rows.caption(t!("Performance profile"));

        let scope = self.store.active_scope(active_app);
        scope_row(rows, scope, &f.app.state);

        let mut changed = false;

        if let Some(app_id) = active_app {
            let per_game_on = self.store.is_per_game_enabled(Some(app_id));
            if let Some(next) = toggle_row(
                rows,
                step,
                qa_id("perf-profile-per-game"),
                icons::TAG,
                t!("Use per-game profile"),
                per_game_on,
            ) {
                changed |= self.store.set_per_game_enabled(app_id, next);
            }
        } else {
            rows.note(t!("Launch a game to enable a per-game profile. Changes here apply to the global profile."));
        }

        let profile = self.store.active_profile(active_app);

        let fps_delta = choice(
            rows,
            step,
            qa_id("perf-profile-fps-limit"),
            icons::CHART_BAR,
            t!("FPS limit"),
            profile.fps_limit.label(),
        );
        if fps_delta != 0 {
            let next = stepped(&FpsLimit::ALL, profile.fps_limit, fps_delta);
            changed |= self.store.update_active(active_app, |p| p.fps_limit = next);
        }

        let refresh_delta = choice(
            rows,
            step,
            qa_id("perf-profile-refresh"),
            icons::MONITOR,
            t!("Refresh rate"),
            profile.refresh_target.label(),
        );
        if refresh_delta != 0 {
            let next = stepped(&RefreshTarget::ALL, profile.refresh_target, refresh_delta);
            changed |= self.store.update_active(active_app, |p| p.refresh_target = next);
        }

        if let Some(next) = toggle_row(
            rows,
            step,
            qa_id("perf-profile-tearing"),
            icons::LIGHTNING,
            t!("Allow tearing"),
            profile.allow_tearing,
        ) {
            changed |= self.store.update_active(active_app, |p| p.allow_tearing = next);
        }

        let overlay_delta = choice(
            rows,
            step,
            qa_id("perf-profile-overlay"),
            icons::EYE,
            t!("Performance overlay"),
            profile.overlay_level.label(),
        );
        if overlay_delta != 0 {
            let next = stepped(&OverlayLevel::ALL, profile.overlay_level, overlay_delta);
            changed |= self.store.update_active(active_app, |p| p.overlay_level = next);
        }

        let scaling_delta = choice(
            rows,
            step,
            qa_id("perf-profile-scaling"),
            icons::SPARKLE,
            t!("Scaling filter"),
            profile.scaling_filter.label(),
        );
        if scaling_delta != 0 {
            let next = stepped(&ScalingFilter::ALL, profile.scaling_filter, scaling_delta);
            changed |= self.store.update_active(active_app, |p| p.scaling_filter = next);
        }

        let current_profile = self.store.active_profile(active_app);
        if current_profile != PerformanceProfile::default()
            && rows.button(
                qa_id("perf-profile-reset"),
                icons::RESTORE,
                t!("Reset profile"),
                "",
                false,
            )
            && rows.active
        {
            changed |= self.store.reset_active(active_app);
        }

        if changed {
            self.persist(isolated);
            rows.ui.ctx().request_repaint();
        }

        let final_profile = self.store.active_profile(active_app);
        let env_overrides = merge_runtime_env(&final_profile, &BTreeMap::new());
        if self.save_error {
            rows.note(t!("Could not save performance profile. Changes remain active for this session."));
        } else if self.corrupt_fallback {
            rows.note(t!("Saved performance profiles could not be read. Defaults were restored."));
        }
        if !env_overrides.is_empty() {
            rows.note(&t!(
                "Applies on next game launch ({n} runtime overrides). Auto-HDR and NPU power settings stay untouched.",
                n = env_overrides.len()
            ));
        } else {
            rows.note(t!(
                "Default profile active. Auto-HDR, frame generation, and NPU power settings stay untouched."
            ));
        }
        rows.separator();
    }
}

fn scope_row(rows: &mut DrawerRows<'_>, scope: ProfileScope, state: &client::State) {
    let rect = rows.next_rect(64.0);
    let _ = rows.tile(qa_id("perf-profile-scope"), rect);
    if !rect.intersects(rows.clip) {
        return;
    }
    let s = rows.s;
    let p = rows.ui.painter();
    let (icon, icon_color, value) = match scope {
        ProfileScope::PerGame(id) => {
            let name = game_name(state, id);
            let label = if name == id.to_string() {
                t!("Per-game · App {id}", id = id)
            } else {
                t!("Per-game · {name} (#{id})", name = name, id = id)
            };
            (icons::SLIDERS, rows.theme.in_game, label)
        }
        ProfileScope::Global => (icons::GLOBE, rows.theme.accent, t!("Global profile").to_owned()),
    };
    p.text(
        rect.left_center() + vec2(26.0 * s, 0.0),
        Align2::CENTER_CENTER,
        icon,
        w::font(22.0 * s),
        icon_color,
    );
    let x = rect.left() + 54.0 * s;
    let max_w = (rect.right() - x - 16.0 * s).max(40.0);
    paint::line(
        p,
        pos2(x, rect.top() + 11.0 * s),
        Align2::LEFT_TOP,
        t!("Active profile"),
        w::font_semibold(15.5 * s),
        rows.theme.text_dim,
        max_w,
    );
    paint::line(
        p,
        pos2(x, rect.bottom() - 11.0 * s),
        Align2::LEFT_BOTTOM,
        &value,
        w::font_semibold(18.5 * s),
        rows.theme.text,
        max_w,
    );
}

fn toggle_row(
    rows: &mut DrawerRows<'_>,
    step: Step,
    item: Id,
    icon: &str,
    label: &str,
    on: bool,
) -> Option<bool> {
    let rect = rows.next_rect(56.0);
    let hit = rows.tile(item, rect);
    rows.button_text(rect, icon, label, toggle_value(on), rows.theme.text);
    if !(rows.active && rect.intersect(rows.clip).is_positive()) {
        return None;
    }
    let delta = step.for_item(item, hit.activated);
    let next = match delta {
        0 => return None,
        d if d > 1 => !on,
        d if d < 0 => false,
        _ => true,
    };
    (next != on).then_some(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_game_profiles_are_strictly_isolated_by_app_id() {
        let mut store = ProfileStore::default();
        store.update_active(None, |p| {
            p.fps_limit = FpsLimit::Fps60;
            p.refresh_target = RefreshTarget::Hz120;
        });

        // App 100 enables per-game profile (seeded from global) and customizes it.
        assert!(store.set_per_game_enabled(100, true));
        assert_eq!(store.active_scope(Some(100)), ProfileScope::PerGame(100));
        assert_eq!(store.active_profile(Some(100)).fps_limit, FpsLimit::Fps60);

        assert!(store.update_active(Some(100), |p| {
            p.fps_limit = FpsLimit::Fps40;
            p.allow_tearing = true;
            p.overlay_level = OverlayLevel::Detailed;
            p.scaling_filter = ScalingFilter::Fsr;
        }));

        // Global profile remains untouched.
        assert_eq!(store.active_scope(None), ProfileScope::Global);
        assert_eq!(store.active_profile(None).fps_limit, FpsLimit::Fps60);
        assert!(!store.active_profile(None).allow_tearing);
        assert_eq!(store.active_profile(None).overlay_level, OverlayLevel::Off);
        assert_eq!(store.active_profile(None).scaling_filter, ScalingFilter::Linear);

        // App 200 has no per-game profile and sees global, never App 100's overrides.
        assert_eq!(store.active_scope(Some(200)), ProfileScope::Global);
        assert_eq!(store.active_profile(Some(200)), store.global);

        // App 200 enables its own per-game profile independently.
        assert!(store.set_per_game_enabled(200, true));
        assert!(store.update_active(Some(200), |p| {
            p.fps_limit = FpsLimit::Fps90;
            p.scaling_filter = ScalingFilter::Nearest;
        }));
        assert_eq!(store.active_profile(Some(100)).fps_limit, FpsLimit::Fps40);
        assert_eq!(store.active_profile(Some(200)).fps_limit, FpsLimit::Fps90);
        assert_eq!(store.active_profile(Some(100)).scaling_filter, ScalingFilter::Fsr);
        assert_eq!(store.active_profile(Some(200)).scaling_filter, ScalingFilter::Nearest);

        // Invalid AppID 0 is ignored and always resolves to Global.
        assert!(!store.set_per_game_enabled(0, true));
        assert_eq!(store.active_scope(Some(0)), ProfileScope::Global);
    }

    #[test]
    fn disabling_per_game_or_switching_games_resets_to_global_without_leakage() {
        let mut store = ProfileStore::default();
        assert!(store.set_per_game_enabled(420, true));
        assert!(store.update_active(Some(420), |p| {
            p.fps_limit = FpsLimit::Fps45;
            p.refresh_target = RefreshTarget::Hz60;
            p.allow_tearing = true;
            p.overlay_level = OverlayLevel::Fps;
        }));

        // Switching from App 420 to App 730 (no per-game profile) falls back immediately.
        let mut panel = Panel::default();
        panel.loaded = true;
        panel.store = store.clone();
        assert!(panel.observe_app(Some(420)));
        assert_eq!(panel.store.active_scope(Some(420)), ProfileScope::PerGame(420));

        assert!(panel.observe_app(Some(730)));
        assert_eq!(panel.store.active_scope(Some(730)), ProfileScope::Global);
        assert_eq!(panel.store.active_profile(Some(730)), PerformanceProfile::default());

        // Exiting back to launcher (None) also resets cleanly to Global.
        assert!(panel.observe_app(None));
        assert_eq!(panel.store.active_scope(None), ProfileScope::Global);
        assert_eq!(panel.store.active_profile(None), PerformanceProfile::default());

        // Turning off "Use per-game profile" for App 420 falls back to Global.
        assert!(panel.store.set_per_game_enabled(420, false));
        assert_eq!(panel.store.active_scope(Some(420)), ProfileScope::Global);
        assert_eq!(panel.store.active_profile(Some(420)), PerformanceProfile::default());

        // Editing while per-game is off updates Global, not App 420's disabled snapshot.
        assert!(panel.store.update_active(Some(420), |p| p.fps_limit = FpsLimit::Fps30));
        assert_eq!(panel.store.global.fps_limit, FpsLimit::Fps30);
        // Re-enabling App 420 restores its own saved 45 FPS profile.
        assert!(panel.store.set_per_game_enabled(420, true));
        assert_eq!(panel.store.active_profile(Some(420)).fps_limit, FpsLimit::Fps45);

        // Session invalidation clears loaded/active-app state cleanly.
        panel.invalidate();
        assert!(!panel.loaded);
        assert_eq!(panel.last_app, None);
    }

    #[test]
    fn atomic_json_roundtrip_and_corrupt_file_safe_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(PROFILES_FILENAME);

        // Missing file loads defaults cleanly.
        let (store, status) = load_from_path(&path);
        assert_eq!(status, LoadStatus::Missing);
        assert_eq!(store, ProfileStore::default());

        // Save customized global + per-game store atomically and reload.
        let mut saved = ProfileStore::default();
        saved.global.fps_limit = FpsLimit::Fps60;
        saved.global.refresh_target = RefreshTarget::Hz120;
        saved.set_per_game_enabled(1091500, true);
        saved.update_active(Some(1091500), |p| {
            p.fps_limit = FpsLimit::Fps40;
            p.allow_tearing = true;
            p.overlay_level = OverlayLevel::Detailed;
            p.scaling_filter = ScalingFilter::Fsr;
        });
        // Insert invalid app 0 directly to verify sanitize strips it on save.
        saved.per_game.insert(0, GameProfileEntry { enabled: true, profile: PerformanceProfile::default() });
        save_to_path(&path, &saved).unwrap();

        // No leftover temp files in directory.
        let entries: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec![PROFILES_FILENAME.to_owned()]);

        let (loaded, status) = load_from_path(&path);
        assert_eq!(status, LoadStatus::Loaded);
        assert!(!loaded.per_game.contains_key(&0));
        assert_eq!(loaded.global.fps_limit, FpsLimit::Fps60);
        assert_eq!(loaded.active_profile(Some(1091500)).fps_limit, FpsLimit::Fps40);
        assert!(loaded.active_profile(Some(1091500)).allow_tearing);
        assert_eq!(loaded.active_profile(Some(1091500)).overlay_level, OverlayLevel::Detailed);
        assert_eq!(loaded.active_profile(Some(1091500)).scaling_filter, ScalingFilter::Fsr);

        // Corrupt JSON, truncated JSON, invalid types, and binary garbage all fall back safely.
        for bad in [
            b"{not valid json".as_slice(),
            b"{\"version\": 1, \"global\": {\"fps_limit\": \"999\"}}".as_slice(),
            b"".as_slice(),
            [0xFFu8, 0xFE, 0x00, 0x01].as_slice(),
        ] {
            std::fs::write(&path, bad).unwrap();
            let (fallback, status) = load_from_path(&path);
            assert_eq!(status, LoadStatus::CorruptFallback);
            assert_eq!(fallback, ProfileStore::default());
        }
    }

    #[test]
    fn env_export_preserves_auto_hdr_plugins_and_never_touches_npu_power() {
        let mut baseline = BTreeMap::new();
        // Auto-HDR & Wayland display stack.
        baseline.insert("DXVK_HDR".into(), "1".into());
        baseline.insert("PROTON_ENABLE_HDR".into(), "1".into());
        baseline.insert("ENABLE_HDR_WSI".into(), "1".into());
        baseline.insert("WINE_ENABLE_HDR".into(), "1".into());
        baseline.insert("VK_HDR_ENABLE".into(), "1".into());
        baseline.insert("WAYLANDDRV_PRIMARY_MONITOR".into(), "DP-1".into());
        // Armada Control & read-only NPU marker.
        baseline.insert("ARMADA_PROFILE".into(), "balanced".into());
        baseline.insert("ODIN_NPU_POWER_MODE".into(), "readonly-stock".into());

        // Default profile emits zero overrides and preserves baseline bit-for-bit.
        assert!(build_runtime_env(&PerformanceProfile::default(), &baseline).is_empty());
        assert_eq!(merge_runtime_env(&PerformanceProfile::default(), &baseline), baseline);

        // Full profile with FPS limit, refresh target, tearing, detailed overlay, and FSR.
        let full = PerformanceProfile {
            fps_limit: FpsLimit::Fps40,
            refresh_target: RefreshTarget::Hz120,
            allow_tearing: true,
            overlay_level: OverlayLevel::Detailed,
            scaling_filter: ScalingFilter::Fsr,
        };
        let overrides = build_runtime_env(&full, &baseline);
        assert_eq!(overrides.get("MANGOHUD").map(String::as_str), Some("1"));
        assert_eq!(overrides.get("AURORA_PERF_FPS_LIMIT").map(String::as_str), Some("40"));
        assert_eq!(overrides.get("AURORA_PERF_REFRESH_HZ").map(String::as_str), Some("120"));
        assert_eq!(overrides.get("AURORA_PERF_ALLOW_TEARING").map(String::as_str), Some("1"));
        assert_eq!(overrides.get("MESA_VK_WSI_PRESENT_MODE").map(String::as_str), Some("immediate"));
        assert_eq!(overrides.get("AURORA_PERF_SCALING_FILTER").map(String::as_str), Some("fsr"));
        assert_eq!(overrides.get("WINE_FULLSCREEN_FSR").map(String::as_str), Some("1"));
        let mh = overrides.get("MANGOHUD_CONFIG").unwrap();
        assert!(mh.contains("fps_limit=40") && mh.contains("cpu_stats") && mh.contains("battery_watt"), "{mh}");
        assert!(!mh.contains("no_display"), "{mh}");

        // None of the emitted overrides may ever touch Auto-HDR, plugins, or NPU power keys.
        for key in overrides.keys() {
            assert!(!is_protected_env_key(key), "emitted protected key: {key}");
        }

        let merged = merge_runtime_env(&full, &baseline);
        for &hdr_key in &[
            "DXVK_HDR",
            "PROTON_ENABLE_HDR",
            "ENABLE_HDR_WSI",
            "WINE_ENABLE_HDR",
            "VK_HDR_ENABLE",
            "WAYLANDDRV_PRIMARY_MONITOR",
            "ARMADA_PROFILE",
            "ODIN_NPU_POWER_MODE",
        ] {
            assert_eq!(merged.get(hdr_key), baseline.get(hdr_key), "mutated protected key {hdr_key}");
        }
    }

    #[test]
    fn env_export_respects_lsfg_vk_vela_existing_mangohud_and_game_switch_isolation() {
        // LSFG-VK active: must preserve LSFG env and avoid conflicting present mode / Wine FSR.
        let mut lsfg_env = BTreeMap::new();
        lsfg_env.insert("ENABLE_LSFG_VK".into(), "1".into());
        lsfg_env.insert("LSFG_MULTIPLIER".into(), "2".into());
        lsfg_env.insert("MANGOHUD_CONFIG".into(), "position=top-right,fps_limit=30".into());

        let profile = PerformanceProfile {
            fps_limit: FpsLimit::Fps60,
            refresh_target: RefreshTarget::Hz120,
            allow_tearing: true,
            overlay_level: OverlayLevel::Fps,
            scaling_filter: ScalingFilter::Fsr,
        };
        let overrides = build_runtime_env(&profile, &lsfg_env);
        assert_eq!(overrides.get("MANGOHUD").map(String::as_str), Some("1"));
        assert_eq!(
            overrides.get("MANGOHUD_CONFIG").map(String::as_str),
            Some("position=top-right,fps_only,fps_limit=60")
        );
        assert!(!overrides.contains_key("MESA_VK_WSI_PRESENT_MODE"));
        assert!(!overrides.contains_key("WINE_FULLSCREEN_FSR"));

        // Vela active: also preserves Vela env and avoids conflicting scaling/tearing overrides.
        let mut vela_env = BTreeMap::new();
        vela_env.insert("ENABLE_VELA".into(), "1".into());
        vela_env.insert("VELA_MODE".into(), "quality".into());
        let vela_overrides = build_runtime_env(&profile, &vela_env);
        assert!(!vela_overrides.contains_key("MESA_VK_WSI_PRESENT_MODE"));
        assert!(!vela_overrides.contains_key("WINE_FULLSCREEN_FSR"));
        assert!(!vela_overrides.contains_key("ENABLE_VELA"));
        assert!(!vela_overrides.contains_key("VELA_MODE"));

        // Explicit MANGOHUD=0 in user launch options is respected.
        let mut no_mh = BTreeMap::new();
        no_mh.insert("MANGOHUD".into(), "0".into());
        let no_mh_overrides = build_runtime_env(&profile, &no_mh);
        assert!(!no_mh_overrides.contains_key("MANGOHUD"));
        assert!(!no_mh_overrides.contains_key("MANGOHUD_CONFIG"));

        // FPS limit with OverlayLevel::Off sets MangoHud no_display + fps_limit and strips prior fps_only.
        let cap_only = PerformanceProfile {
            fps_limit: FpsLimit::Fps45,
            overlay_level: OverlayLevel::Off,
            ..Default::default()
        };
        let cap_overrides = build_runtime_env(
            &cap_only,
            &BTreeMap::from([("MANGOHUD_CONFIG".to_owned(), "position=top-left,fps_only".to_owned())]),
        );
        assert_eq!(cap_overrides.get("MANGOHUD").map(String::as_str), Some("1"));
        assert_eq!(
            cap_overrides.get("MANGOHUD_CONFIG").map(String::as_str),
            Some("position=top-left,no_display,fps_limit=45")
        );

        // Game switch reset: Game A's overrides never leak into Game B's merged env.
        let mut store = ProfileStore::default();
        store.set_per_game_enabled(101, true);
        store.update_active(Some(101), |p| {
            p.fps_limit = FpsLimit::Fps30;
            p.allow_tearing = true;
            p.scaling_filter = ScalingFilter::Nearest;
        });
        let base = BTreeMap::from([("DXVK_HDR".to_owned(), "1".to_owned())]);
        let env_a = merge_runtime_env(&store.active_profile(Some(101)), &base);
        let env_b = merge_runtime_env(&store.active_profile(Some(202)), &base);
        assert_eq!(env_a.get("AURORA_PERF_FPS_LIMIT").map(String::as_str), Some("30"));
        assert_eq!(env_a.get("WINE_FULLSCREEN_INTEGER_SCALING").map(String::as_str), Some("1"));
        assert_eq!(env_b, base);
    }

    #[test]
    fn reset_active_only_resets_current_scope() {
        let mut store = ProfileStore::default();
        store.global.fps_limit = FpsLimit::Fps90;
        store.set_per_game_enabled(555, true);
        store.update_active(Some(555), |p| {
            p.fps_limit = FpsLimit::Fps40;
            p.allow_tearing = true;
        });

        // Resetting while App 555 is active only resets App 555, leaving Global intact.
        assert!(store.reset_active(Some(555)));
        assert_eq!(store.active_profile(Some(555)), PerformanceProfile::default());
        assert_eq!(store.global.fps_limit, FpsLimit::Fps90);

        // Resetting while Global is active resets Global.
        assert!(store.reset_active(None));
        assert_eq!(store.global, PerformanceProfile::default());
    }

    #[test]
    fn s03_npu_and_vela_npu_env_knobs_are_strictly_excluded_and_preserved() {
        for protected in [
            "VELA_NPU_POWER",
            "vela-npu-mode",
            "VELA_NPU_FREQ",
            "ODIN_NPU_TDP",
            "NPU_POWER_LIMIT",
            "npu_governor",
            "TDP_LIMIT",
            "POWER_LIMIT_W",
            "aurora_npu_override",
            "CUSTOM_NPU",
        ] {
            assert!(is_protected_env_key(protected), "must protect NPU/power key: {protected}");
        }
        assert!(!is_protected_env_key("MANGOHUD"));
        assert!(!is_protected_env_key("AURORA_PERF_FPS_LIMIT"));

        let mut baseline = BTreeMap::new();
        baseline.insert("VELA_NPU_POWER".into(), "stock".into());
        baseline.insert("vela-npu-mode".into(), "readonly".into());
        baseline.insert("ODIN_NPU_POWER_MODE".into(), "auto".into());
        baseline.insert("NPU_POWER_LIMIT".into(), "default".into());
        let profile = PerformanceProfile {
            fps_limit: FpsLimit::Fps60,
            refresh_target: RefreshTarget::Hz120,
            allow_tearing: true,
            overlay_level: OverlayLevel::Detailed,
            scaling_filter: ScalingFilter::Fsr,
        };
        let merged = merge_runtime_env(&profile, &baseline);
        for (k, v) in &baseline {
            assert_eq!(merged.get(k), Some(v), "NPU knob {k} must remain read-only");
        }
    }
}
