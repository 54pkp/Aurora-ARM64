//! Per-game and global Performance & Display profile persistence and runtime
//! environment export (S04).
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

use model::AppId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

pub const SCHEMA_VERSION: u32 = 1;
pub const PROFILES_FILENAME: &str = "perf_profiles.json";
pub const MIN_SHARPNESS: u8 = 0;
pub const MAX_SHARPNESS: u8 = 5;
const MAX_PROFILE_BYTES: u64 = 1024 * 1024;

pub const fn clamp_sharpness(value: u8) -> u8 {
    if value > MAX_SHARPNESS { MAX_SHARPNESS } else { value }
}

pub const SCALING_MODE_HINT: &str = "AURORA_PERF_SCALING_MODE";
pub const HALF_RATE_HINT: &str = "AURORA_PERF_HALF_RATE_SHADING";

/// `AURORA_PERF_*` keys owned by performance profile injection. Unset owned
/// hints are removed; explicit user preferences are never treated as owned.
pub const MANAGED_AURORA_PERF_KEYS: &[&str] = &[
    "AURORA_PERF_FPS_LIMIT",
    "AURORA_PERF_REFRESH_HZ",
    "AURORA_PERF_ALLOW_TEARING",
    "AURORA_PERF_OVERLAY",
    "AURORA_PERF_SCALING",
    "AURORA_PERF_SCALING_FILTER",
    SCALING_MODE_HINT,
    HALF_RATE_HINT,
    "AURORA_PERF_SHARPNESS",
];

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

const MANGOHUD_HORIZONTAL_TOKENS: &[&str] = &[
    "horizontal",
    "frame_timing",
    "cpu_stats",
    "gpu_stats",
    "battery",
    "battery_watt",
];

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

const MANGOHUD_FULL_EXTRA_TOKENS: &[&str] = &[
    "cpu_mhz",
    "gpu_core_clock",
    "swap",
    "vulkan_driver",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FpsLimit {
    #[default]
    Off,
    #[serde(rename = "24")]
    Fps24,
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
    pub const ALL: [Self; 8] = [
        Self::Off,
        Self::Fps24,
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
            Self::Fps24 => Some(24),
            Self::Fps30 => Some(30),
            Self::Fps40 => Some(40),
            Self::Fps45 => Some(45),
            Self::Fps60 => Some(60),
            Self::Fps90 => Some(90),
            Self::Fps120 => Some(120),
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
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayLevel {
    #[default]
    #[serde(alias = "0")]
    Off,
    #[serde(alias = "1", alias = "fps_only")]
    Fps,
    #[serde(alias = "2", alias = "bar")]
    HorizontalBar,
    #[serde(alias = "3", alias = "detail_vertical")]
    Detailed,
    #[serde(alias = "4", alias = "full_vertical")]
    Full,
}

impl OverlayLevel {
    pub const ALL: [Self; 5] = [
        Self::Off,
        Self::Fps,
        Self::HorizontalBar,
        Self::Detailed,
        Self::Full,
    ];

    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::Fps => 1,
            Self::HorizontalBar => 2,
            Self::Detailed => 3,
            Self::Full => 4,
        }
    }

    pub const fn from_u8(level: u8) -> Self {
        match level {
            0 => Self::Off,
            1 => Self::Fps,
            2 => Self::HorizontalBar,
            3 => Self::Detailed,
            _ => Self::Full,
        }
    }

    pub const fn as_env_value(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::Fps => Some("fps"),
            Self::HorizontalBar => Some("horizontal_bar"),
            Self::Detailed => Some("detailed"),
            Self::Full => Some("full"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScalingFilter {
    #[default]
    Linear,
    Nearest,
    Integer,
    Fsr,
}

impl ScalingFilter {
    pub const ALL: [Self; 4] = [Self::Linear, Self::Nearest, Self::Integer, Self::Fsr];

    /// Main filter choices have distinct launch contracts. Integer scaling is
    /// retained as an explicit extension rather than renamed "sharpen".
    /// FSR is not evidence of a native Sway sharpening pass.
    pub const PRIMARY_FILTERS: [Self; 3] = [Self::Linear, Self::Nearest, Self::Fsr];
}

/// Sway v3 per-root texture choices. Zero restores/follows the native
/// scene choice; it is never proof of a particular sampler.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum NativeTextureFilter { Native = 0, Linear = 1, Nearest = 2 }

impl NativeTextureFilter {
    pub fn from_wire(value: u32) -> Option<Self> {
        match value { 0 => Some(Self::Native), 1 => Some(Self::Linear), 2 => Some(Self::Nearest), _ => None }
    }
    pub fn for_selection(choice: ScalingFilter) -> Option<Self> {
        match choice {
            ScalingFilter::Linear => Some(Self::Linear),
            ScalingFilter::Nearest => Some(Self::Nearest),
            ScalingFilter::Integer | ScalingFilter::Fsr => None,
        }
    }
}

/// Only an immutable, classified final launch and its current real process
/// can clear independent scaler / frame-generation ownership. None is unknown.
pub fn managed_texture_permission(owner:u64, login:u64, app:AppId, revision:u64, pid:u32, birth:u64) -> Option<bool> {
    crate::launch::managed_texture_permission(owner, login, app, revision, pid, birth)
}

/// Portable power profile preset mapped 1:1 with `armada_power::ArmadaPowerProfile`
/// (`org.armada.Power1.Profile`) in `apps/desktop`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerProfilePreset {
    Eco,
    Balanced,
    Performance,
}

impl PowerProfilePreset {
    pub const ALL: [Self; 3] = [Self::Eco, Self::Balanced, Self::Performance];

    pub const fn as_dbus_str(self) -> &'static str {
        match self {
            Self::Eco => "Eco",
            Self::Balanced => "Balanced",
            Self::Performance => "Performance",
        }
    }
}

/// Scaling intent persisted in `perf_profiles.json`; only a managed renderer can confirm it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScalingMode {
    #[default]
    Auto,
    Integer,
    Fit,
    Fill,
    Stretch,
}

impl ScalingMode {
    pub const ALL: [Self; 5] = [
        Self::Auto,
        Self::Integer,
        Self::Fit,
        Self::Fill,
        Self::Stretch,
    ];

    pub const fn as_env_value(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Integer => Some("integer"),
            Self::Fit => Some("fit"),
            Self::Fill => Some("fill"),
            Self::Stretch => Some("stretch"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PerformanceProfile {
    /// Per-launch cap preference. Off removes owned cap hints, not an
    /// explicit user/renderer limit; no mutable live compositor contract.
    pub fps_limit: FpsLimit,
    pub refresh_target: RefreshTarget,
    pub allow_tearing: bool,
    pub overlay_level: OverlayLevel,
    pub scaling_filter: ScalingFilter,
    pub sharpness: u8,
    #[serde(default)]
    pub armada_power_profile: Option<PowerProfilePreset>,
    /// Opt in only: None releases this game's managed lease to its observed
    /// original GPU mode/target, not necessarily Auto.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_gpu_clock_mhz: Option<u16>,
    /// None releases this game's CPU scheduler lease; Some(false) is an
    /// explicit scheduler policy rather than a request to restore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_lavd: Option<bool>,
    #[serde(default)]
    pub scaling_mode: ScalingMode,
    #[serde(default)]
    pub half_rate_shading: bool,
}

impl PerformanceProfile {
    pub fn sanitize(&mut self) {
        self.sharpness = clamp_sharpness(self.sharpness);
        // Stored values are intent, not evidence of a current GPU OPP or
        // authorization. Preserve nonzero legacy choices verbatim until the
        // current managed device confirms an exact legal step.
        self.manual_gpu_clock_mhz = self.manual_gpu_clock_mhz.filter(|mhz| *mhz != 0);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameProfileEntry {
    #[serde(alias = "use_per_game_profile")]
    pub enabled: bool,
    pub profile: PerformanceProfile,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProfileScope {
    Global,
    PerGame(AppId),
}

/// Identity of the running game owning a native performance operation. The
/// producer must validate its transport-specific surface/chain authorization.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NativePerfContext {
    pub owner: u64,
    pub app: AppId,
    pub playing_revision: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NativePerfTicket {
    pub context: NativePerfContext,
    pub connection_generation: u64,
    pub output_generation: u64,
    pub resource_generation: u64,
    pub request_id: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NativePerfPhase {
    /// UI preference changed; its own provider has not accepted a request.
    Selected,
    Ready,
    NextLaunch,
    Pending,
    Applied { sequence: u64 },
    Partial { sequence: u64 },
    Rejected,
    TimedOut,
    Unavailable,
    Delegated,
    Restored,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NativePerfFeedback<T> {
    pub ticket: NativePerfTicket,
    pub desired: T,
    pub phase: NativePerfPhase,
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
    /// Remember the last finite cap independently of Off, including reloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_global_fps: Option<FpsLimit>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub last_game_fps: BTreeMap<AppId, FpsLimit>,
}

impl Default for ProfileStore {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            global: PerformanceProfile::default(),
            per_game: BTreeMap::new(),
            last_global_fps: None,
            last_game_fps: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileScopeSnapshot {
    schema_version: u32,
    entry: Option<GameProfileEntry>,
    remembered_fps: Option<FpsLimit>,
}

impl ProfileStore {
    /// Exact persisted scope, not just the active profile. A disabled game entry
    /// and its remembered cap are distinct from a missing entry.
    pub fn scope_snapshot(&self, scope: ProfileScope) -> ProfileScopeSnapshot {
        let (entry, remembered_fps) = match scope {
            ProfileScope::Global => (Some(GameProfileEntry { enabled: true, profile: self.global }), self.last_global_fps),
            ProfileScope::PerGame(id) => (self.per_game.get(&id).copied(), self.last_game_fps.get(&id).copied()),
        };
        ProfileScopeSnapshot { schema_version: self.version, entry, remembered_fps }
    }

    fn install_scope(&mut self, scope: ProfileScope, snapshot: ProfileScopeSnapshot) {
        match scope {
            ProfileScope::Global => {
                self.global = snapshot.entry.expect("global scope always has an entry").profile;
                self.last_global_fps = snapshot.remembered_fps;
            }
            ProfileScope::PerGame(id) => {
                match snapshot.entry {
                    Some(entry) => { self.per_game.insert(id, entry); }
                    None => { self.per_game.remove(&id); }
                }
                match snapshot.remembered_fps {
                    Some(fps) => { self.last_game_fps.insert(id, fps); }
                    None => { self.last_game_fps.remove(&id); }
                }
            }
        }
    }

    pub fn changed_scopes(&self, next: &Self) -> Vec<ProfileScope> {
        let mut scopes = vec![ProfileScope::Global];
        scopes.extend(self.per_game.keys().chain(next.per_game.keys())
            .chain(self.last_game_fps.keys()).chain(next.last_game_fps.keys())
            .filter(|&&id| id != 0).map(|&id| ProfileScope::PerGame(id)));
        scopes.sort_unstable();
        scopes.dedup();
        scopes.retain(|scope| self.scope_snapshot(*scope) != next.scope_snapshot(*scope));
        scopes
    }

    /// Normalize invariants after deserialization or before persisting.
    pub fn sanitize(&mut self) {
        if self.version == 0 {
            self.version = SCHEMA_VERSION;
        }
        // AppID 0 is invalid and must never store a per-game override.
        self.per_game.remove(&0);
        self.last_global_fps = self.last_global_fps.filter(|fps| fps.as_u32().is_some());
        self.last_game_fps.retain(|id, fps| *id != 0 && self.per_game.contains_key(id) && fps.as_u32().is_some());
        self.global.sanitize();
        for entry in self.per_game.values_mut() {
            entry.profile.sanitize();
        }
    }

    pub fn is_per_game_enabled(&self, app_id: Option<AppId>) -> bool {
        app_id
            .filter(|&id| id != 0)
            .is_some_and(|id| self.per_game.get(&id).is_some_and(|entry| entry.enabled))
    }

    pub fn use_per_game_profile(&self, app_id: Option<AppId>) -> bool {
        self.is_per_game_enabled(app_id)
    }

    pub fn set_use_per_game_profile(&mut self, app_id: AppId, enabled: bool) -> bool {
        self.set_per_game_enabled(app_id, enabled)
    }

    pub fn active_scope(&self, app_id: Option<AppId>) -> ProfileScope {
        match app_id.filter(|&id| id != 0) {
            Some(id) if self.per_game.get(&id).is_some_and(|entry| entry.enabled) => ProfileScope::PerGame(id),
            _ => ProfileScope::Global,
        }
    }

    /// Whether the edited scope is the one the current running game actually
    /// inherits. A global setting must not borrow the live readback of another
    /// game's enabled override.
    pub fn scope_applies_live(&self, scope: ProfileScope, running: Option<AppId>) -> bool {
        self.active_scope(running) == scope
    }

    /// Resolve the active profile for `app_id`. Falls back cleanly to `global`
    /// whenever no game is running, `app_id == 0`, or the game's per-game toggle is off.
    pub fn active_profile(&self, app_id: Option<AppId>) -> PerformanceProfile {
        match self.active_scope(app_id) {
            ProfileScope::PerGame(id) => self.per_game.get(&id).map_or(self.global, |entry| entry.profile),
            ProfileScope::Global => self.global,
        }
    }

    /// Launches inherit the same QAM scope. An explicit per-game QAM choice
    /// (including Auto) supersedes older per-game display settings. Otherwise a
    /// saved per-game display setting overrides the global scaling default.
    /// Filter, sharpness and all other settings retain their prescribed scope.
    pub fn launch_profile(
        &self,
        app_id: Option<AppId>,
        per_game_display_scaling: Option<ScalingMode>,
    ) -> PerformanceProfile {
        let mut profile = self.active_profile(app_id);
        if let Some(mode) = per_game_display_scaling
            && app_id.is_some_and(|id| id != 0)
            && self.active_scope(app_id) == ProfileScope::Global
        {
            profile.scaling_mode = mode;
        }
        profile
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
                // Off is a separate switch. Copy its resume setting once, when
                // this scope forks; later global edits must not follow the game.
                if self.global.fps_limit == FpsLimit::Off
                    && let Some(fps) = self.remembered_fps(None)
                {
                    self.last_game_fps.insert(app_id, fps);
                }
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

    /// The last finite cap is part of the active scope, even when its current cap is Off.
    pub fn remembered_fps(&self, app_id: Option<AppId>) -> Option<FpsLimit> {
        match self.active_scope(app_id) {
            ProfileScope::Global => self.last_global_fps,
            ProfileScope::PerGame(id) => self.last_game_fps.get(&id).copied(),
        }.filter(|fps| fps.as_u32().is_some())
    }

    /// The reset action is meaningful even when only a remembered FPS cap remains.
    pub fn active_can_reset(&self, app_id: Option<AppId>) -> bool {
        self.active_profile(app_id) != PerformanceProfile::default()
            || self.remembered_fps(app_id).is_some()
    }

    /// Mutate only the active scope. Reports an in-memory edit; an explicit
    /// write/readback is required for a persistence receipt.
    pub fn update_active(&mut self, app_id: Option<AppId>, mutate: impl FnOnce(&mut PerformanceProfile)) -> bool {
        let scope = self.active_scope(app_id);
        let target = match scope {
            ProfileScope::PerGame(id) => match self.per_game.get_mut(&id) {
                Some(entry) => &mut entry.profile,
                None => &mut self.global,
            },
            ProfileScope::Global => &mut self.global,
        };
        let before = *target;
        mutate(target);
        target.sanitize();
        let after = *target;
        if before.fps_limit != after.fps_limit {
            if let Some(fps) = [after.fps_limit, before.fps_limit].into_iter().find(|fps| fps.as_u32().is_some()) {
                match scope {
                    ProfileScope::Global => self.last_global_fps = Some(fps),
                    ProfileScope::PerGame(id) => { self.last_game_fps.insert(id, fps); }
                }
            }
        }
        after != before
    }

    /// Reset clears the remembered cap of this precise scope as well.
    pub fn reset_active(&mut self, app_id: Option<AppId>) -> bool {
        let scope = self.active_scope(app_id);
        let changed = self.update_active(app_id, |profile| *profile = PerformanceProfile::default());
        let forgotten = match scope {
            ProfileScope::Global => self.last_global_fps.take().is_some(),
            ProfileScope::PerGame(id) => self.last_game_fps.remove(&id).is_some(),
        };
        changed || forgotten
    }

}

// ---- Atomic JSON persistence ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadStatus {
    Loaded,
    Missing,
    CorruptFallback,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfilePersistenceStatus { Selected, Pending, Verified, Failed }

/// A QAM edit carries the changed scopes and what the editor saw there.
/// A game entry, its enabled flag and its remembered cap form one unit.
#[derive(Clone)]
pub struct ProfileSaveIntent {
    observed_revision: u64,
    loaded: Option<LoadStatus>,
    version: u32,
    edits: BTreeMap<ProfileScope, (ProfileScopeSnapshot, ProfileScopeSnapshot)>,
    forks: BTreeMap<AppId, ProfileScopeSnapshot>,
    global_views: BTreeMap<AppId, bool>,
}

impl ProfileSaveIntent {
    pub fn scopes(&self) -> Vec<ProfileScope> { self.edits.keys().copied().collect() }

    /// Only the same editor/path's own writes can advance its CAS expectations.
    pub fn follow_write(&mut self, revision: u64, disk: &ProfileStore, owned: &[ProfileScope]) {
        if revision <= self.observed_revision || !matches!(self.loaded, Some(LoadStatus::Loaded | LoadStatus::Missing)) { return; }
        self.loaded = Some(LoadStatus::Loaded);
        for scope in owned {
            if *scope == ProfileScope::Global {
                for fork in self.forks.values_mut() { *fork = disk.scope_snapshot(*scope); }
            }
            if let ProfileScope::PerGame(app) = *scope && disk.per_game.contains_key(&app) {
                self.forks.remove(&app); // This editor already completed the fork.
            }
            if let ProfileScope::PerGame(app) = *scope
                && let Some(enabled) = self.global_views.get_mut(&app) {
                *enabled = disk.is_per_game_enabled(Some(app));
            }
            if let Some((expected, _)) = self.edits.get_mut(scope) {
                *expected = disk.scope_snapshot(*scope);
            }
        }
    }
}

/// The editor owns a monotonic write generation. Each full-store readback may
/// cover coalesced earlier edits, but only if the current scope and its
/// required generation agree. No persisted generation is inferred from values.
#[derive(Default)]
pub struct ProfilePersistenceTracker {
    floor: u64,
    newest: u64,
    selected: Option<ProfileStore>,
    edit_base: Option<(ProfileStore, LoadStatus)>,
    // An edit to Global made through a game that inherited it must not be
    // silently promoted to a different effective scope before publication.
    global_views: BTreeMap<AppId, u64>,
    required: BTreeMap<ProfileScope, u64>,
    verified: Option<(u64, ProfileStore)>,
    failed: Option<(u64, std::io::ErrorKind)>,
}

impl ProfilePersistenceTracker {
    /// Reopening cannot accept in-flight receipts belonging to the older editor.
    pub fn load(&mut self, store: &ProfileStore, status: LoadStatus, floor: u64) {
        *self = Self {
            floor, newest: floor, selected: Some(store.clone()),
            edit_base: Some((store.clone(), status)),
            verified: (status == LoadStatus::Loaded).then(|| (floor, store.clone())),
            ..Self::default()
        };
    }

    pub fn save_intent(&self, current: &ProfileStore) -> ProfileSaveIntent {
        let mut intent = ProfileSaveIntent { observed_revision: self.verified_revision(),
            loaded: self.edit_base.as_ref().map(|(_, status)| *status),
            version: current.version, edits: BTreeMap::new(), forks: BTreeMap::new(), global_views: BTreeMap::new() };
        if let Some((base, _)) = &self.edit_base {
            for scope in base.changed_scopes(current).into_iter().chain(
                self.required.keys().copied().filter(|scope|
                    self.scope_status(current, *scope) != ProfilePersistenceStatus::Verified))
            {
                let before = base.scope_snapshot(scope);
                let after = current.scope_snapshot(scope);
                if let ProfileScope::PerGame(app) = scope && before.entry.is_none() && after.entry.is_some() {
                    // First enable forks the global values displayed to this user.
                    intent.forks.insert(app, base.scope_snapshot(ProfileScope::Global));
                }
                if scope == ProfileScope::Global {
                    intent.global_views.extend(self.global_views.keys().map(|app|
                        (*app, base.is_per_game_enabled(Some(*app)))));
                }
                intent.edits.insert(scope, (before, after));
            }
        }
        intent
    }

    pub fn capture_save(&mut self, current: &ProfileStore, app: Option<AppId>, next: u64) -> ProfileSaveIntent {
        if let Some(app) = app.filter(|id| *id != 0)
            && current.active_scope(Some(app)) == ProfileScope::Global
            && self.selected.as_ref().is_some_and(|before|
                before.scope_snapshot(ProfileScope::Global) != current.scope_snapshot(ProfileScope::Global)) {
            self.global_views.insert(app, next);
        }
        self.save_intent(current)
    }

    /// Install genuine merged values in the visible editor and its baseline,
    /// without erasing a newer selection made while the worker was saving.
    pub fn reconcile_verified(&mut self, revision: u64, disk: ProfileStore,
        owned: &[ProfileScope], current: &mut ProfileStore) -> bool {
        if !self.accept_verified(revision, disk.clone()) { return false; }
        let (Some((base, status)), Some(selected)) = (&mut self.edit_base, &mut self.selected) else {
            return false;
        };
        *status = LoadStatus::Loaded;
        if owned.contains(&ProfileScope::Global) { self.global_views.retain(|_, seq| *seq > revision); }
        let mut scopes = base.changed_scopes(&disk);
        scopes.extend(current.changed_scopes(&disk));
        scopes.sort_unstable();
        scopes.dedup();
        for scope in scopes {
            let incoming = disk.scope_snapshot(scope);
            let newer = self.required.get(&scope).is_some_and(|seq| *seq > revision)
                || selected.scope_snapshot(scope) != current.scope_snapshot(scope);
            if !newer || owned.contains(&scope) {
                base.install_scope(scope, incoming);
            }
            if !newer {
                selected.install_scope(scope, incoming);
                current.install_scope(scope, incoming);
            }
        }
        true
    }

    pub fn verified_revision(&self) -> u64 { self.verified.as_ref().map_or(self.floor, |(rev, _)| *rev) }
    pub fn failed_revision(&self) -> u64 { self.failed.map_or(self.floor, |(rev, _)| rev) }

    pub fn record_selection(&mut self, revision: u64, store: &ProfileStore, retry: bool) {
        if revision <= self.newest { return; }
        let mut scopes = self.selected.as_ref().map_or_else(
            || ProfileStore::default().changed_scopes(store), |old| old.changed_scopes(store));
        if retry {
            // Retag only unsettled earlier edits, including edits of another game.
            scopes.extend(self.required.keys().copied().filter(|scope|
                self.scope_status(store, *scope) != ProfilePersistenceStatus::Verified));
        }
        for scope in scopes { self.required.insert(scope, revision); }
        self.selected = Some(store.clone());
        self.newest = revision;
    }

    /// Only a verified full-store worker readback is accepted here. An older
    /// write never clears a newer edit even if that edit restored an old value.
    pub fn accept_verified(&mut self, revision: u64, store: ProfileStore) -> bool {
        if revision <= self.floor || revision > self.newest || revision <= self.verified_revision()
            || revision <= self.failed_revision() { return false; }
        self.verified = Some((revision, store));
        true
    }

    pub fn accept_failure(&mut self, revision: u64, kind: std::io::ErrorKind) -> bool {
        if revision <= self.floor || revision > self.newest || revision <= self.failed_revision()
            || revision <= self.verified_revision() { return false; }
        self.failed = Some((revision, kind));
        true
    }

    fn scope_status(&self, current: &ProfileStore, scope: ProfileScope) -> ProfilePersistenceStatus {
        let wanted = self.required.get(&scope).copied().unwrap_or(self.floor);
        if self.verified.as_ref().is_some_and(|(revision, readback)|
            *revision >= wanted && readback.scope_snapshot(scope) == current.scope_snapshot(scope)) {
            return ProfilePersistenceStatus::Verified;
        }
        if wanted == self.floor { return ProfilePersistenceStatus::Selected; }
        if self.failed.is_some_and(|(revision, _)| revision >= wanted) {
            ProfilePersistenceStatus::Failed
        } else { ProfilePersistenceStatus::Pending }
    }

    /// Unsettled edits from the current editor, independent of the viewed
    /// profile. In particular, Home can have a verified global preference and
    /// still owe a save for a per-game override no longer on screen.
    pub fn session_status(&self, current: &ProfileStore) -> Option<ProfilePersistenceStatus> {
        use ProfilePersistenceStatus::*;
        let mut pending = false;
        for &scope in self.required.keys() {
            match self.scope_status(current, scope) {
                Failed => return Some(Failed),
                Pending => pending = true,
                _ => {}
            }
        }
        pending.then_some(Pending)
    }

    /// A retry is an explicit new full-store save, not a replay of the failed
    /// payload. No retry while a newer full-store write could settle the edit.
    pub fn retry_revision(&self, current: &ProfileStore) -> Option<u64> {
        let settled = self.verified_revision().max(self.failed_revision());
        (self.newest == settled && self.selected.as_ref() == Some(current)
            && self.session_status(current) == Some(ProfilePersistenceStatus::Failed))
            .then_some(settled)
    }

    pub fn status(&self, current: &ProfileStore, app_id: Option<AppId>) -> ProfilePersistenceStatus {
        use ProfilePersistenceStatus::*;
        let scope = current.active_scope(app_id);
        let primary = self.scope_status(current, scope);
        // Turning an override off changes the game entry while the selected
        // profile falls back to Global. Both facts must agree with disk.
        let secondary = app_id.filter(|&id| id != 0)
            .filter(|_| scope == ProfileScope::Global)
            .map_or(Verified, |id| self.scope_status(current, ProfileScope::PerGame(id)));
        let rank = |s| match s { Verified => 0, Selected => 1, Pending => 2, Failed => 3 };
        if rank(primary) >= rank(secondary) { primary } else { secondary }
    }
}

pub fn default_profiles_path() -> PathBuf {
    crate::store::config_dir().join(PROFILES_FILENAME)
}

/// Read the very same persisted profiles as QAM, with no editor, mkdir or save.
pub fn read_local_profiles() -> (ProfileStore, LoadStatus) {
    read_profiles_in_dir(&crate::store::config_dir_for_read())
}

fn read_profiles_in_dir(dir: &Path) -> (ProfileStore, LoadStatus) {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {
            load_from_path(&dir.join(PROFILES_FILENAME))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            (ProfileStore::default(), LoadStatus::Missing)
        }
        _ => (ProfileStore::default(), LoadStatus::CorruptFallback),
    }
}

/// Passive readers never create a user's configuration directory.
pub fn load_from_path(path: &Path) -> (ProfileStore, LoadStatus) {
    read_profiles(path, false).unwrap_or_else(|err| {
        tracing::warn!(kind = ?err.kind(), "performance profile store unavailable");
        (ProfileStore::default(), LoadStatus::CorruptFallback)
    })
}

/// The editor is ready after this completes, not merely after it starts loading.
/// An absent or zero-byte first store is valid; the first changed profile is the
/// first JSON we publish. Merely opening the UI never overwrites another writer.
pub fn open_for_edit(path: &Path) -> std::io::Result<(ProfileStore, LoadStatus)> {
    ensure_profiles_parent(path)?;
    read_profiles(path, true)
}

fn read_profiles(path: &Path, editing: bool) -> std::io::Result<(ProfileStore, LoadStatus)> {
    use std::io::{Error, ErrorKind};
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok((ProfileStore::default(), LoadStatus::Missing));
        }
        Err(err) => return Err(err),
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_PROFILE_BYTES {
        return Err(Error::new(ErrorKind::InvalidData, "unsafe or oversized performance profile file"));
    }
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(64 * 1024));
    std::fs::File::open(path)?.take(MAX_PROFILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PROFILE_BYTES {
        return Err(Error::new(ErrorKind::InvalidData, "oversized performance profile file"));
    }
    if bytes.is_empty() {
        // Preserve the passive reader's legacy diagnostic; first-use editing
        // treats an existing empty file exactly like a missing store.
        let status = if editing { LoadStatus::Missing } else { LoadStatus::CorruptFallback };
        return Ok((ProfileStore::default(), status));
    }
    match serde_json::from_slice::<ProfileStore>(&bytes) {
        Ok(mut store) => { store.sanitize(); Ok((store, LoadStatus::Loaded)) }
        Err(err) => {
            tracing::warn!(line = err.line(), column = err.column(), "malformed performance profile; using defaults");
            Ok((ProfileStore::default(), LoadStatus::CorruptFallback))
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

/// Prepare the configuration directory without publishing a default store.
fn ensure_profiles_parent(path: &Path) -> std::io::Result<&Path> {
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing parent directory"))?;
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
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
    Ok(dir)
}

/// Publish only a complete, synchronized JSON file in the target directory.
pub fn save_to_path(path: &Path, store: &ProfileStore) -> std::io::Result<()> {
    save_to_path_verified(path, store).map(|_| ())
}

// Never lock the JSON inode that publication replaces. The lock covers every
// Aurora writer from disk inspection through verified readback, and leaves no
// permanent lock file or stale lock on process exit.
fn profiles_write_lock(path: &Path) -> std::io::Result<std::fs::File> {
    use std::io::{Error, ErrorKind};
    let dir = ensure_profiles_parent(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new().read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(dir)?;
        fs4::FileExt::try_lock(&file).map_err(|err| match err {
            fs4::TryLockError::WouldBlock => Error::new(ErrorKind::WouldBlock, "performance profile store busy"),
            fs4::TryLockError::Error(err) => err,
        })?;
        Ok(file)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        let parent = std::fs::symlink_metadata(dir)?;
        if !parent.is_dir() || parent.file_attributes() & 0x400 != 0 {
            return Err(Error::new(ErrorKind::InvalidInput, "unsafe performance profile directory"));
        }
        let mut sibling = path.as_os_str().to_owned();
        sibling.push(".lock");
        // CREATE_NEW never adopts/deletes an existing file or reparse point;
        // share_mode(0) + DELETE_ON_CLOSE gives the OS ownership of cleanup.
        std::fs::OpenOptions::new().read(true).write(true).create_new(true).share_mode(0)
            .custom_flags(0x0400_0000).open(Path::new(&sibling)).map_err(|err| {
                if err.kind() == ErrorKind::AlreadyExists || matches!(err.raw_os_error(), Some(32 | 33 | 303)) {
                    Error::new(ErrorKind::WouldBlock, "performance profile store busy")
                } else { err }
            })
    }
    #[cfg(not(any(unix, windows)))]
    { Err(Error::new(ErrorKind::Unsupported, "no performance profile lock available")) }
}

#[derive(Debug)]
struct ProfileEditConflict;

impl std::fmt::Display for ProfileEditConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("performance profile changed; reload to review")
    }
}
impl std::error::Error for ProfileEditConflict {}

/// File systems can also return AlreadyExists for ordinary transient failures.
/// Only our typed compare failure requires review instead of a write retry.
pub fn is_profile_edit_conflict(err: &std::io::Error) -> bool {
    err.get_ref().is_some_and(|source| source.is::<ProfileEditConflict>())
}

/// Re-read the disk under the same lock as publication. A changed edited scope
/// is a conflict, never a receipt or implicit permission to overwrite the file.
pub fn save_scoped_verified(path: &Path, intent: &ProfileSaveIntent) -> std::io::Result<ProfileStore> {
    use std::io::{Error, ErrorKind};
    let stale = || Error::new(ErrorKind::AlreadyExists, ProfileEditConflict);
    let _guard = profiles_write_lock(path)?;
    let (mut disk, status) = read_profiles(path, true)?;
    if !matches!(intent.loaded, Some(LoadStatus::Loaded | LoadStatus::Missing))
        || status == LoadStatus::CorruptFallback
        || (intent.loaded == Some(LoadStatus::Loaded) && status != LoadStatus::Loaded)
        || intent.version != SCHEMA_VERSION || disk.version != intent.version
    { return Err(stale()); }
    if intent.forks.values().any(|expected| disk.scope_snapshot(ProfileScope::Global) != *expected)
        || intent.global_views.iter().any(|(app, enabled)| disk.is_per_game_enabled(Some(*app)) != *enabled) {
        return Err(stale());
    }
    for (scope, (expected, _)) in &intent.edits {
        if disk.scope_snapshot(*scope) != *expected { return Err(stale()); }
    }
    if intent.edits.is_empty() {
        return if status == LoadStatus::Loaded { Ok(disk) } else { Err(stale()) };
    }
    for (scope, (_, choice)) in &intent.edits { disk.install_scope(*scope, *choice); }
    publish_profiles_verified(path, &disk)
}

/// The exact canonical store read back from the destination after publication.
/// Success is a local file receipt, not any hardware acknowledgement.
pub fn save_to_path_verified(path: &Path, store: &ProfileStore) -> std::io::Result<ProfileStore> {
    let _guard = profiles_write_lock(path)?;
    publish_profiles_verified(path, store)
}

fn publish_profiles_verified(path: &Path, store: &ProfileStore) -> std::io::Result<ProfileStore> {
    let dir = ensure_profiles_parent(path)?;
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
    if payload.len() as u64 > MAX_PROFILE_BYTES {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "oversized performance profile file"));
    }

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
    // On Unix persist the containing directory entry as well as file data.
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    let (observed, status) = read_profiles(path, false)?;
    if status != LoadStatus::Loaded || observed != clean {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData,
            "performance profile readback differs from requested configuration"));
    }
    Ok(observed)
}

#[cfg(test)]
#[test]
fn w53_m47k_all_profile_writers_share_lock_without_first_use_residue() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("perf_profiles.json");
    let mut current = ProfileStore::default();
    let (base, status) = open_for_edit(&path).unwrap();
    assert_eq!(status, LoadStatus::Missing);
    let mut tracker = ProfilePersistenceTracker::default();
    tracker.load(&base, status, 0);
    assert!(current.update_active(None, |p| p.fps_limit = FpsLimit::Fps60));
    let intent = tracker.capture_save(&current, None, 1);
    let guard = profiles_write_lock(&path).unwrap();
    for err in [save_scoped_verified(&path, &intent).unwrap_err(),
                save_to_path_verified(&path, &current).unwrap_err()] {
        assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
        assert!(!is_profile_edit_conflict(&err));
    }
    assert!(!path.exists());
    drop(guard);
    assert_eq!(save_scoped_verified(&path, &intent).unwrap(), current);
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
}

#[cfg(test)]
#[test]
fn w53_m47k_stale_load_does_not_recreate_or_replace_an_unreviewed_store() {
    for damage in ["missing", "empty", "malformed", "new-version"] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("perf_profiles.json");
        let base = save_to_path_verified(&path, &ProfileStore::default()).unwrap();
        let mut selected = base.clone();
        let mut tracker = ProfilePersistenceTracker::default();
        tracker.load(&base, LoadStatus::Loaded, 0);
        assert!(selected.update_active(None, |p| p.fps_limit = FpsLimit::Fps60));
        match damage {
            "missing" => std::fs::remove_file(&path).unwrap(),
            "empty" => std::fs::write(&path, []).unwrap(),
            "malformed" => std::fs::write(&path, b"broken").unwrap(),
            _ => std::fs::write(&path, br#"{"version":4294967295}"#).unwrap(),
        }
        let before = std::fs::read(&path).ok();
        let err = save_scoped_verified(&path, &tracker.capture_save(&selected, None, 1)).unwrap_err();
        assert!(is_profile_edit_conflict(&err), "{damage}");
        assert_eq!(std::fs::read(&path).ok(), before, "{damage}");
    }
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

/// Keep positive and negative evidence until the final decision: a wrapper,
/// template or inherited enable must not outrank an explicit disable.
#[derive(Default)]
struct FramegenRequest {
    lsfg: bool,
    sgsr: bool,
    vela: bool,
    lsfg_disabled: bool,
    sgsr_disabled: bool,
    vela_disabled: bool,
}

impl FramegenRequest {
    fn observe_env(&mut self, key: &str, value: &str) {
        let value = value.trim();
        match key {
            "DISABLE_LSFG_VK" => {
                self.lsfg |= is_falsy(value);
                self.lsfg_disabled |= is_truthy(value);
            }
            "DISABLE_LSFG_SGSR" => {
                self.sgsr |= is_falsy(value);
                self.sgsr_disabled |= is_truthy(value);
            }
            "ENABLE_LSFG_VK" | "ENABLE_LSFG" => {
                self.lsfg |= is_truthy(value);
                self.lsfg_disabled |= is_falsy(value);
            }
            "ENABLE_VELA" | "VELA_ENABLED" | "VELA_FRAMEGEN" => {
                self.vela |= is_truthy(value);
                self.vela_disabled |= is_falsy(value);
            }
            "DISABLE_VELA" => {
                self.vela |= is_falsy(value);
                self.vela_disabled |= is_truthy(value);
            }
            "LSFG_PROCESS" => self.lsfg |= !value.is_empty(),
            "LSFG_MULTIPLIER" => {
                if let Ok(multiplier) = value.parse::<u16>() {
                    self.lsfg |= multiplier >= 2;
                    self.lsfg_disabled |= multiplier < 2;
                }
            }
            // NPU SR alone is not frame generation. NPUFG=0 does not disable
            // a separate Vela frame-generation opt-in.
            "VELA_NPUFG" => self.vela |= is_truthy(value),
            "VELA_MODE" if !value.is_empty() && !is_falsy(value)
                && !value.eq_ignore_ascii_case("none")
                && !value.eq_ignore_ascii_case("disabled") => self.vela = true,
            _ => {}
        }
    }

    fn observe_token(&mut self, token: &str) {
        let trimmed = token.trim().trim_matches(|c| c == '"' || c == '\'');
        if let Some((key, val)) = trimmed.split_once('=') {
            self.observe_env(key.trim(), val.trim().trim_matches(|c| c == '"' || c == '\''));
            return;
        }
        match token_basename(trimmed).to_ascii_lowercase().as_str() {
            "lsfg-vk" | "lsfg" => self.lsfg = true,
            "vela" | "vela-run" | "vela-launch" => self.vela = true,
            _ => {}
        }
    }

    fn observe_map(&mut self, existing_env: &BTreeMap<String, String>) {
        for (key, value) in existing_env {
            self.observe_env(key, value);
        }
    }

    fn observe_command(&mut self, cmd: &Command) {
        self.observe_token(&cmd.get_program().to_string_lossy());
        for arg in cmd.get_args() {
            let token = arg.to_string_lossy();
            if token.trim_matches(['\'', '"']) == "%command%" { break; }
            self.observe_token(&token);
        }
    }

    fn active(&self) -> (bool, bool) {
        // Preserve the prior conservative LSFG+SGSR route reservation while
        // keeping SGSR and LSFG disables independent.
        ((self.lsfg && !self.lsfg_disabled) || (self.sgsr && !self.sgsr_disabled),
            self.vela && !self.vela_disabled)
    }
}

fn token_basename(raw: &str) -> &str {
    let trimmed = raw.trim().trim_matches(|c| c == '"' || c == '\'');
    trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed)
}

fn detect_framegen_env(existing_env: &BTreeMap<String, String>) -> (bool, bool) {
    let mut request = FramegenRequest::default();
    request.observe_map(existing_env);
    request.active()
}

/// Detects whether LSFG-VK/SGSR or Vela frame generation is active in `existing_env`.
fn has_active_framegen(existing_env: &BTreeMap<String, String>) -> bool {
    let (lsfg, vela) = detect_framegen_env(existing_env);
    lsfg || vela
}

/// Detects frame-generation wrappers and inline flags; explicit disables win.
pub fn command_has_framegen_wrapper(cmd: &Command) -> bool {
    let mut request = FramegenRequest::default();
    request.observe_command(cmd);
    for (key, value) in cmd.get_envs() {
        if let Some(value) = value {
            request.observe_env(&key.to_string_lossy(), &value.to_string_lossy());
        }
    }
    let (lsfg, vela) = request.active();
    lsfg || vela
}

/// Inspect launcher tokens only, preserving unclassified enable/disable evidence
/// for callers combining a launch option with an inherited environment.
fn observe_launch_options(raw: &str, request: &mut FramegenRequest) -> bool {
    let mut mangohud_disabled = false;
    for token in raw.split_whitespace() {
        if token.trim_matches(['\'', '"']) == "%command%" { break; }
        request.observe_token(token);
        let trimmed = token.trim_matches(|c| c == '"' || c == '\'');
        if let Some((key, val)) = trimmed.split_once('=')
            && key.trim() == "MANGOHUD"
        {
            let val = val.trim().trim_matches(|c| c == '"' || c == '\'');
            if is_falsy(val) { mangohud_disabled = true; }
        }
    }
    mangohud_disabled
}

fn inspect_launch_options(raw: &str) -> (bool, bool, bool) {
    let mut request = FramegenRequest::default();
    let mangohud_disabled = observe_launch_options(raw, &mut request);
    let (lsfg, vela) = request.active();
    (lsfg, vela, mangohud_disabled)
}

// ---- Cross-platform strictly read-only plugin overlap & coexistence detector (P10.08 / A5) ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PluginConflictSeverity {
    Info,
    Warning,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PluginConflictKind {
    DualFrameGen,
    FrameGenVsAuroraPerf,
    PowerProfileOverlap,
    MangoHudContradiction,
    NpuReadOnlyInvariant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginConflictNotice {
    pub kind: PluginConflictKind,
    pub severity: PluginConflictSeverity,
    pub plugins: Vec<String>,
    pub armada_tweaks_active: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginOverlapInput<'a> {
    /// Names offered by callers as possible overlap candidates. The legacy
    /// name covers both loader entries and directory inventory, neither of
    /// which proves that the current game produced frames.
    pub active_plugins: &'a [String],
    pub launch_options: Option<&'a str>,
    pub env: Option<&'a BTreeMap<String, String>>,
    pub profile: PerformanceProfile,
    pub armada_tweaks_active: bool,
}

fn match_lsfg_plugin_name(name: &str) -> bool {
    name.to_ascii_lowercase().contains("lsfg")
}

fn match_vela_plugin_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.contains("npu") {
        return false;
    }
    lower == "vela"
        || lower.starts_with("vela ")
        || lower.starts_with("vela-")
        || lower.starts_with("vela_")
}

fn match_armada_control_plugin_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower == "armada control" || (lower.contains("armada") && lower.contains("control"))
}

fn match_npu_power_plugin_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.contains("odin3 npu power")
        || lower.contains("odin3-npu-power")
        || (lower.contains("npu") && lower.contains("power"))
}

/// Strictly read-only probe of `/etc/armada/game-tweaks.json` via
/// `armada_session::read_default_game_tweaks`. Never writes to disk or sysfs.
pub fn read_armada_tweaks_active(app_id: Option<AppId>) -> bool {
    let Ok(Some(tweaks)) = crate::launch::armada_session::read_default_game_tweaks() else {
        return false;
    };
    match app_id.filter(|&id| id != 0) {
        Some(id) => tweaks.effective_for_app(id).is_some_and(|t| t.has_any_tweak()),
        None => {
            tweaks.global.as_ref().is_some_and(|g| g.has_any_tweak())
                || tweaks.games.values().any(|g| g.is_enabled() && g.has_any_tweak())
        }
    }
}

/// Scope receipts describe Armada's file only, not unobserved hardware or DBus
/// settings. In particular, no file / no reader is never reported as restored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmadaScopeReceipt {
    OverrideFor(AppId),
    GlobalObserved,
    GlobalRestored,
    BaselineChanged,
    OtherOverride(AppId),
    AwaitingOverride,
    NoStateFile,
    Unconfirmed,
}

#[derive(Default)]
pub struct ArmadaScopeReadback {
    baseline: Option<crate::launch::armada_session::ArmadaPerfState>,
    saw_override: bool,
}

impl ArmadaScopeReadback {
    /// Inspect only a completed sample for the current process generation. The
    /// daemon owns the file, its game PID, and its eventual removal on exit.
    pub fn observe(&mut self, expected: ProfileScope,
        sample: Option<&crate::launch::armada_session::ArmadaPerfState>) -> ArmadaScopeReceipt {
        use ArmadaScopeReceipt as R;
        let Some(state) = sample else { return R::NoStateFile; };
        let global = state.global.as_deref().filter(|g| {
            **g != crate::launch::armada_session::ArmadaPerfState::default()
                && g.appid.is_none() && g.pid.is_none() && g.override_state.is_none() && g.global.is_none()
        });
        if let Some(active) = state.effective_override() {
            // Do not fall back to a top-level app ID for an unidentified nested override.
            let id = active.appid.as_deref().and_then(|s| s.parse::<AppId>().ok()).filter(|id| *id != 0);
            let Some(id) = id else { return R::Unconfirmed; };
            if state.active == Some(false) || active.active == Some(false)
                || state.appid.as_deref().is_some_and(|top| top.parse::<AppId>().ok() != Some(id)) {
                return R::Unconfirmed;
            }
            // Learn the global anchor only from a matching live game (or a
            // genuinely global record below), never from a delayed A sample in B.
            if expected == ProfileScope::PerGame(id) {
                if active.pid == Some(0) || (active.pid.is_none() && active.active != Some(true)) {
                    return R::Unconfirmed;
                }
                if self.baseline.is_none() { self.baseline = global.cloned(); }
                self.saw_override = true;
                return R::OverrideFor(id);
            }
            return R::OtherOverride(id);
        }
        if state.active == Some(true) { return R::Unconfirmed; }
        if matches!(expected, ProfileScope::PerGame(_)) { return R::AwaitingOverride; }
        let Some(global) = global else { return R::Unconfirmed; };
        let receipt = if self.saw_override {
            match self.baseline.as_ref() {
                Some(before) if before == global => R::GlobalRestored,
                Some(_) => return R::BaselineChanged,
                None => R::GlobalObserved,
            }
        } else { R::GlobalObserved };
        self.baseline = Some(global.clone());
        self.saw_override = false;
        receipt
    }
}

/// Pure, strictly read-only cross-platform evaluator for Decky plugin & Aurora
/// performance profile overlaps (`P10.08` / `A5`). Performs zero disk, sysfs,
/// or `/run/vela-npu/power/` I/O.
pub fn evaluate_plugin_overlaps(input: &PluginOverlapInput<'_>) -> Vec<PluginConflictNotice> {
    let mut lsfg_plugin: Option<String> = None;
    let mut vela_plugin: Option<String> = None;
    let mut armada_plugin: Option<String> = None;
    let mut npu_plugin: Option<String> = None;

    for name in input.active_plugins {
        if lsfg_plugin.is_none() && match_lsfg_plugin_name(name) {
            lsfg_plugin = Some(name.clone());
        }
        if vela_plugin.is_none() && match_vela_plugin_name(name) {
            vela_plugin = Some(name.clone());
        }
        if armada_plugin.is_none() && match_armada_control_plugin_name(name) {
            armada_plugin = Some(name.clone());
        }
        if npu_plugin.is_none() && match_npu_power_plugin_name(name) {
            npu_plugin = Some(name.clone());
        }
    }

    let mut request = FramegenRequest::default();
    if let Some(env) = input.env { request.observe_map(env); }
    let opt_no_mh = input.launch_options.is_some_and(|raw| observe_launch_options(raw, &mut request));
    let env_no_mh = input.env.is_some_and(mangohud_explicitly_disabled);

    let (lsfg_requested, vela_requested) = request.active();
    let lsfg_candidate = lsfg_plugin.is_some() || lsfg_requested;
    let vela_candidate = vela_plugin.is_some() || vela_requested;
    let mangohud_disabled = opt_no_mh || env_no_mh;

    let lsfg_label = lsfg_plugin.unwrap_or_else(|| "LSFG-VK + SGSR".to_owned());
    let vela_label = vela_plugin.unwrap_or_else(|| "Vela".to_owned());

    let mut notices = Vec::new();

    // A loader entry or installed directory only warrants a possible overlap.
    // Explicit requests warrant review, but are still not measurements.
    if lsfg_candidate && vela_candidate {
        notices.push(PluginConflictNotice {
            kind: PluginConflictKind::DualFrameGen,
            severity: if lsfg_requested && vela_requested {
                PluginConflictSeverity::Warning
            } else {
                PluginConflictSeverity::Info
            },
            plugins: vec![lsfg_label.clone(), vela_label.clone()],
            armada_tweaks_active: false,
        });
    }

    // 2. A candidate or request may overlap with Aurora profile settings.
    let framegen_perf_overlap = input.profile.scaling_filter != ScalingFilter::Linear
        || input.profile.allow_tearing
        || input.profile.fps_limit != FpsLimit::Off;
    if (lsfg_candidate || vela_candidate) && framegen_perf_overlap {
        let mut plugins = Vec::new();
        if lsfg_candidate {
            plugins.push(lsfg_label);
        }
        if vela_candidate {
            plugins.push(vela_label);
        }
        notices.push(PluginConflictNotice {
            kind: PluginConflictKind::FrameGenVsAuroraPerf,
            severity: if lsfg_requested || vela_requested {
                PluginConflictSeverity::Warning
            } else {
                PluginConflictSeverity::Info
            },
            plugins,
            armada_tweaks_active: false,
        });
    }

    // 3. PowerProfileOverlap: Armada Control / game-tweaks.json + Aurora perf overrides.
    let aurora_perf_override = input.profile.fps_limit != FpsLimit::Off
        || input.profile.refresh_target != RefreshTarget::Auto
        || input.profile.allow_tearing
        || input.profile.scaling_filter != ScalingFilter::Linear
        || clamp_sharpness(input.profile.sharpness) > 0;
    if (armada_plugin.is_some() || input.armada_tweaks_active) && aurora_perf_override {
        let armada_label = armada_plugin.unwrap_or_else(|| "Armada Control".to_owned());
        notices.push(PluginConflictNotice {
            kind: PluginConflictKind::PowerProfileOverlap,
            severity: PluginConflictSeverity::Warning,
            plugins: vec![armada_label],
            armada_tweaks_active: input.armada_tweaks_active,
        });
    }

    // 4. MangoHudContradiction: MANGOHUD=0 in launch options/env while Aurora requests FPS cap or HUD.
    if mangohud_disabled
        && (input.profile.fps_limit != FpsLimit::Off || input.profile.overlay_level != OverlayLevel::Off)
    {
        notices.push(PluginConflictNotice {
            kind: PluginConflictKind::MangoHudContradiction,
            severity: PluginConflictSeverity::Warning,
            plugins: Vec::new(),
            armada_tweaks_active: false,
        });
    }

    // 5. NpuReadOnlyInvariant: Odin3 NPU Power present -> explicit read-only coexistence badge.
    if let Some(npu) = npu_plugin {
        notices.push(PluginConflictNotice {
            kind: PluginConflictKind::NpuReadOnlyInvariant,
            severity: PluginConflictSeverity::Info,
            plugins: vec![npu],
            armada_tweaks_active: false,
        });
    }

    notices
}

fn mangohud_explicitly_disabled(existing_env: &BTreeMap<String, String>) -> bool {
    existing_env.get("MANGOHUD").is_some_and(|value| is_falsy(value.trim()))
}

fn mangohud_has_external_cap(config: &str) -> bool {
    config.split(',').any(|token| token.split_once('=')
        .is_some_and(|(key, _)| key.trim() == "fps_limit"))
}

fn merge_mangohud_config(existing: Option<&str>, overlay: OverlayLevel, fps_limit: FpsLimit) -> String {
    let mut tokens: Vec<String> = Vec::new();
    if let Some(raw) = existing {
        for part in raw.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            // Keep the selected marker in its original position. Removing
            // and appending "horizontal" on every pass used to reorder its
            // companion fields when two launch wrappers applied the profile.
            let display = matches!(part, "no_display" | "fps_only" | "horizontal");
            let selected = match overlay {
                OverlayLevel::Off => part == "no_display",
                OverlayLevel::Fps => part == "fps_only",
                OverlayLevel::HorizontalBar => part == "horizontal",
                _ => false,
            };
            let drop_display = display && (!selected || tokens.iter().any(|t| t == part));
            if !drop_display {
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
        OverlayLevel::HorizontalBar => {
            for token in MANGOHUD_HORIZONTAL_TOKENS {
                push_unique(&mut tokens, token);
            }
        }
        OverlayLevel::Detailed => {
            for token in MANGOHUD_DETAILED_TOKENS {
                push_unique(&mut tokens, token);
            }
        }
        OverlayLevel::Full => {
            for token in MANGOHUD_DETAILED_TOKENS {
                push_unique(&mut tokens, token);
            }
            for token in MANGOHUD_FULL_EXTRA_TOKENS {
                push_unique(&mut tokens, token);
            }
        }
    }
    if let Some(fps) = fps_limit.as_u32()
        && !existing.is_some_and(mangohud_has_external_cap)
    {
        tokens.push(format!("fps_limit={fps}"));
    }
    tokens.join(",")
}

/// Actual Wine scaling family. Any explicit assignment/removal owns this
/// whole route: a profile must not silently complete or replace it.
pub(crate) const WINE_SCALING_KEYS: [&str; 3] = [
    "WINE_FULLSCREEN_INTEGER_SCALING", "WINE_FULLSCREEN_FSR", "WINE_FULLSCREEN_FSR_STRENGTH",
];

/// A launch request is not a verified compositor or output receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScalingLaunchRoute { Default, NearestUnavailable, IntegerRequest, FsrRequest, ExternalScaler, FrameGeneration }

fn scaling_launch_route(filter: ScalingFilter, framegen: bool, reserved: bool) -> ScalingLaunchRoute {
    use ScalingLaunchRoute as Route;
    match filter {
        ScalingFilter::Linear => Route::Default,
        // No child-environment nearest consumer. The live Sway v3 request
        // uses its separate authenticated per-root channel. Integer changes
        // geometry and must never be a silent substitute for Pixel.
        ScalingFilter::Nearest => Route::NearestUnavailable,
        _ if framegen => Route::FrameGeneration,
        _ if reserved => Route::ExternalScaler,
        ScalingFilter::Integer => Route::IntegerRequest,
        ScalingFilter::Fsr => Route::FsrRequest,
    }
}

fn launch_options_reserve_scaler(raw: &str) -> bool {
    let mut tokens = raw.split_whitespace().map(|s| s.trim_matches(['\'', '"']))
        .take_while(|s| *s != "%command%");
    while let Some(token) = tokens.next() {
        if matches!(token, "-u" | "--unset") {
            if tokens.next().is_some_and(|key| WINE_SCALING_KEYS.contains(&key)) { return true; }
        } else if let Some(key) = token.strip_prefix("--unset=") {
            if WINE_SCALING_KEYS.contains(&key) { return true; }
        } else if let Some((key, _)) = token.split_once('=') {
            if WINE_SCALING_KEYS.contains(&key) { return true; }
        }
    }
    false
}

/// Advisory readout of known same-game launch options, not real apply proof.
pub fn scaling_launch_route_for_options(filter: ScalingFilter, raw: Option<&str>) -> ScalingLaunchRoute {
    let raw = raw.unwrap_or("");
    let (lsfg, framegen, _) = inspect_launch_options(raw);
    scaling_launch_route(filter, lsfg || framegen, launch_options_reserve_scaler(raw))
}

/// Pure translation from an active `PerformanceProfile` to MangoHud / runtime env
/// overrides, respecting `existing_env` so Auto-HDR, Armada Control, LSFG-VK, Vela,
/// and Odin 3 NPU Power settings are never broken or modified.
pub fn build_runtime_env(
    profile: &PerformanceProfile,
    existing_env: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    build_runtime_env_with_framegen(profile, existing_env, has_active_framegen(existing_env),
        WINE_SCALING_KEYS.iter().any(|key| existing_env.contains_key(*key)),
        existing_env.contains_key("DXVK_FRAME_RATE"))
}

fn build_runtime_env_with_framegen(
    profile: &PerformanceProfile,
    existing_env: &BTreeMap<String, String>,
    framegen_active: bool,
    explicit_scaler: bool,
    explicit_dxvk_cap: bool,
) -> BTreeMap<String, String> {
    let mut overrides = BTreeMap::new();

    // 1. FPS limit + Performance overlay via MangoHud (unless user explicitly forced MANGOHUD=0)
    //    and DXVK_FRAME_RATE for Proton/DXVK launches (unless user already set DXVK_FRAME_RATE).
    let needs_mangohud = profile.fps_limit.as_u32().is_some() || profile.overlay_level != OverlayLevel::Off;
    let mangohud_disabled = mangohud_explicitly_disabled(existing_env);
    let mangohud_config = existing_env.get("MANGOHUD_CONFIG").map(String::as_str);
    // A recorded removal or known wrapper operand owns this route even
    // when the effective environment map has no resulting value. Do not
    // silently replace that choice with a second MangoHud cap either.
    let dxvk_reserved = explicit_dxvk_cap || existing_env.contains_key("DXVK_FRAME_RATE");
    let mangohud_cap_reserved = !mangohud_disabled && mangohud_config.is_some_and(mangohud_has_external_cap);
    if let Some(fps) = profile.fps_limit.as_u32() {
        let fps_str = fps.to_string();
        overrides.insert("AURORA_PERF_FPS_LIMIT".to_owned(), fps_str.clone());
        if !dxvk_reserved && !mangohud_cap_reserved {
            overrides.insert("DXVK_FRAME_RATE".to_owned(), fps_str);
        }
    }
    if let Some(overlay) = profile.overlay_level.as_env_value() {
        overrides.insert("AURORA_PERF_OVERLAY".to_owned(), overlay.to_owned());
    }
    if needs_mangohud && !mangohud_disabled {
        overrides.insert("MANGOHUD".to_owned(), "1".to_owned());
        let config = merge_mangohud_config(
            mangohud_config,
            profile.overlay_level,
            if dxvk_reserved { FpsLimit::Off } else { profile.fps_limit },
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

    // 4. Preference markers are intent only. Pixel must not select Integer
    // geometry. Existing explicit scaler/strength and framegen own their path.
    let filter_intent = match profile.scaling_filter {
        ScalingFilter::Linear => None,
        ScalingFilter::Nearest => Some("nearest"),
        ScalingFilter::Integer => Some("integer"),
        ScalingFilter::Fsr => Some("fsr"),
    };
    if let Some(intent) = filter_intent {
        overrides.insert("AURORA_PERF_SCALING".to_owned(), intent.to_owned());
        overrides.insert("AURORA_PERF_SCALING_FILTER".to_owned(), intent.to_owned());
    }
    let route = scaling_launch_route(profile.scaling_filter, framegen_active, explicit_scaler);
    match route {
        ScalingLaunchRoute::IntegerRequest => {
            overrides.insert("WINE_FULLSCREEN_INTEGER_SCALING".to_owned(), "1".to_owned());
        }
        ScalingLaunchRoute::FsrRequest => {
            overrides.insert("WINE_FULLSCREEN_FSR".to_owned(), "1".to_owned());
        }
        _ => {}
    }

    // 5. 0 keeps backend default. 1..=5 maps to 4..=0 only with the actual
    // eligible FSR launch request above. The own marker remains intent.
    let sharpness = clamp_sharpness(profile.sharpness);
    if sharpness > 0 {
        overrides.insert("AURORA_PERF_SHARPNESS".to_owned(), sharpness.to_string());
        if route == ScalingLaunchRoute::FsrRequest {
            overrides.insert(
                "WINE_FULLSCREEN_FSR_STRENGTH".to_owned(),
                (MAX_SHARPNESS - sharpness).to_string(),
            );
        }
    }

    // Child-only intentions, deliberately not capabilities or application
    // receipts. Existing frame generation keeps its own pacing/render path.
    if !framegen_active {
        if let Some(mode) = profile.scaling_mode.as_env_value()
            && !existing_env.contains_key(SCALING_MODE_HINT)
        {
            overrides.insert(SCALING_MODE_HINT.to_owned(), mode.to_owned());
        }
        if profile.half_rate_shading && !existing_env.contains_key(HALF_RATE_HINT) {
            overrides.insert(HALF_RATE_HINT.to_owned(), "1".to_owned());
        }
    }

    // Defense-in-depth guard: never emit any protected Auto-HDR, plugin, or NPU power key.
    overrides.retain(|key, _| !is_protected_env_key(key));
    overrides
}

/// Convenience alias for [`build_runtime_env`] returning the safe environment
/// overrides for a native Linux or Proton game launch.
pub fn export_env(
    profile: &PerformanceProfile,
    existing_env: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    build_runtime_env(profile, existing_env)
}

/// Only Aurora's own markers can be identified by name. DXVK, Wine and
/// MangoHud keys may be set by the launcher/user and must not be guessed at.
pub fn clear_runtime_overrides(env: &mut BTreeMap<String, String>) {
    env.retain(|key, _| !MANAGED_AURORA_PERF_KEYS.contains(&key.as_str()));
}

/// Immutable pre-launch environment. A merged child environment is never
/// the starting point for the next game; no undo-by-key heuristic is needed.
#[derive(Clone, Debug, Default)]
pub struct RuntimeEnvBaseline(BTreeMap<String, String>);

impl From<BTreeMap<String, String>> for RuntimeEnvBaseline {
    fn from(mut inherited: BTreeMap<String, String>) -> Self {
        clear_runtime_overrides(&mut inherited);
        Self(inherited)
    }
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

/// Rebuild the next game (or Home) from the original launcher environment.
/// A previous game's generated MangoHud configuration, Wine scaling and frame
/// cap cannot leak; explicit values in the inherited environment survive.
pub fn transition_runtime_env(
    store: &ProfileStore,
    next_app: Option<AppId>,
    baseline: &RuntimeEnvBaseline,
) -> BTreeMap<String, String> {
    match next_app.filter(|&id| id != 0) {
        Some(id) => merge_runtime_env(&store.active_profile(Some(id)), &baseline.0),
        // The global game profile is a default for the *next child*, not an
        // environment for the launcher itself after that child exits.
        None => baseline.0.clone(),
    }
}

// ---- Launch Command application & Linux MangoHud discovery ----

fn append_colon_entries(existing: Option<&str>, add: &[PathBuf]) -> String {
    let mut entries: Vec<String> = Vec::new();
    let mut push_unique = |s: &str| {
        if !s.is_empty() && !entries.iter().any(|e| e == s) {
            entries.push(s.to_owned());
        }
    };
    if let Some(ex) = existing {
        for part in ex.split(':') {
            push_unique(part);
        }
    }
    for path in add {
        push_unique(&path.to_string_lossy());
    }
    entries.join(":")
}

#[cfg(any(test, target_os = "linux"))]
fn mangohud_preload_libs_in(dirs: &[PathBuf]) -> Vec<PathBuf> {
    for dir in dirs {
        if !dir.is_dir() {
            continue;
        }
        let shim = dir.join("libMangoHud_shim.so");
        let opengl = dir.join("libMangoHud_opengl.so");
        let mut found = Vec::new();
        if shim.is_file() {
            found.push(std::fs::canonicalize(&shim).unwrap_or(shim));
        }
        if opengl.is_file() {
            found.push(std::fs::canonicalize(&opengl).unwrap_or(opengl));
        }
        if !found.is_empty() {
            return found;
        }
        let legacy = dir.join("libMangoHud.so");
        if legacy.is_file() {
            return vec![std::fs::canonicalize(&legacy).unwrap_or(legacy)];
        }
    }
    Vec::new()
}

#[cfg(any(test, target_os = "linux"))]
fn mangohud_layer_dir_in(dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(dir) else { continue };
        let has_manifest = rd.flatten().any(|entry| {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            name.contains("mangohud") && name.ends_with(".json") && entry.path().is_file()
        });
        if has_manifest {
            return Some(std::fs::canonicalize(dir).unwrap_or_else(|_| dir.clone()));
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn system_mangohud_preload_libs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(custom) = std::env::var_os("AURORA_MANGOHUD_LIB_DIR").filter(|s| !s.is_empty()) {
        dirs.push(PathBuf::from(custom));
    }
    #[cfg(target_arch = "aarch64")]
    dirs.extend([
        PathBuf::from("/usr/lib/mangohud"),
        PathBuf::from("/usr/lib/aarch64-linux-gnu/mangohud"),
        PathBuf::from("/usr/lib64/mangohud"),
        PathBuf::from("/usr/local/lib/mangohud"),
    ]);
    #[cfg(not(target_arch = "aarch64"))]
    dirs.extend([
        PathBuf::from("/usr/lib/mangohud"),
        PathBuf::from("/usr/lib64/mangohud"),
        PathBuf::from("/usr/lib/x86_64-linux-gnu/mangohud"),
        PathBuf::from("/usr/local/lib/mangohud"),
    ]);
    mangohud_preload_libs_in(&dirs)
}

#[cfg(not(target_os = "linux"))]
fn system_mangohud_preload_libs() -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(target_os = "linux")]
fn system_mangohud_layer_dir() -> Option<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(custom) = std::env::var_os("AURORA_MANGOHUD_LAYER_DIR").filter(|s| !s.is_empty()) {
        dirs.push(PathBuf::from(custom));
    }
    dirs.push(PathBuf::from("/usr/local/share/vulkan/implicit_layer.d"));
    // `/usr/share/vulkan/implicit_layer.d` is already searched by the Vulkan loader;
    // only add non-standard / custom layer directories via VK_ADD_IMPLICIT_LAYER_PATH.
    mangohud_layer_dir_in(&dirs)
}

#[cfg(not(target_os = "linux"))]
fn system_mangohud_layer_dir() -> Option<PathBuf> {
    None
}

/// Snapshot the effective environment `cmd` will inherit (`base_env` overlaid
/// with `cmd.get_envs()`), respecting explicit removals.
fn effective_command_env(cmd: &Command, base_env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut env = base_env.clone();
    for (k, v) in cmd.get_envs() {
        let key = k.to_string_lossy().into_owned();
        match v {
            Some(val) => {
                env.insert(key, val.to_string_lossy().into_owned());
            }
            None => {
                env.remove(&key);
            }
        }
    }
    env
}

fn user_reserves_display_hint(
    cmd: &Command,
    inherited: &BTreeMap<String, String>,
    key: &str,
) -> bool {
    if inherited.contains_key(key) || cmd.get_envs().any(|(name, _)| name == key) {
        return true;
    }
    // Check actual env wrapper operands only (possibly inside the Odin scope).
    // Game arguments after its executable are not environment assignments.
    let mut args = cmd.get_args();
    let mut program = cmd.get_program().to_string_lossy();
    if token_basename(&program) == "systemd-run" {
        if args.find(|a| *a == "--").is_none() { return false; }
        let Some(child) = args.next() else { return false };
        program = child.to_string_lossy();
    }
    if token_basename(&program) != "env" { return false; }
    while let Some(arg) = args.next().and_then(OsStr::to_str) {
        if matches!(arg, "-u" | "--unset") {
            if args.next().and_then(OsStr::to_str) == Some(key) { return true; }
        } else if let Some(name) = arg.strip_prefix("--unset=").or_else(|| arg.strip_prefix("-u")) {
            if name == key { return true; }
        } else if matches!(arg, "-" | "-i" | "--ignore-environment") {
            // An explicit clean environment also reserves a missing key.
            return true;
        } else if arg == "--" {
            // Remaining assignments may still precede the executable, but
            // options after -- are not env operations.
            for assignment in args.by_ref().map_while(OsStr::to_str) {
                let Some((name, _)) = assignment.split_once('=') else { break };
                if name == key { return true; }
            }
            return false;
        } else if let Some((name, _)) = arg.split_once('=') {
            if name == key { return true; }
        } else {
            break;
        }
    }
    false
}

/// What the authenticated launch command actually requested, not the game's
/// observed FPS, its output refresh, or an in-game pacing admission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaunchFrameLimitSource {
    NoKnownProcessRequest,
    AuroraStaticRequest { fps: u32 },
    ExternalRequest,
}

/// Advisory source for the exact active launch and verified native peer.
/// None means unknown. A static request is frozen at spawn, so editing or
/// clearing the saved profile doesn't change this running process.
pub fn managed_launch_frame_limit_source(
    owner: u64, login: u64, app_id: AppId, revision: u64, peer_pid: u32, peer_start_ticks: u64,
) -> Option<LaunchFrameLimitSource> {
    crate::launch::managed_launch_frame_limit_source(
        owner, login, app_id, revision, peer_pid, peer_start_ticks,
    )
}

/// The frozen tearing opt-in of the exact confirmed managed launch, not a
/// capability, Wayland hint receipt, physical scanout result or runtime grant.
pub fn managed_launch_tearing_preference(context: NativePerfContext, login: u64) -> Option<bool> {
    crate::launch::managed_launch_tearing_preference(
        context.owner, login, context.app, context.playing_revision,
    )
}

// A private record of what the exporter itself inserted, not a child marker
// or evidence that DXVK, MangoHud, or the native layer acted on it.
#[derive(Clone, Copy, Default)]
pub(crate) struct InjectedFrameLimit {
    // Independent of FPS limiting. Frozen from this launch's resolved profile, not the environment.
    pub(crate) allow_tearing: bool,
    pub(crate) dxvk: Option<u32>,
    pub(crate) mangohud: Option<u32>,
}

/// Pure/testable application of `profile` onto a game `Command`, clearing stale
/// `AURORA_PERF_*` markers when unset and wiring MangoHud preload/layer env
/// when MangoHud is active and present on the system.
pub fn apply_profile_to_command_with(
    cmd: &mut Command,
    profile: &PerformanceProfile,
    base_env: &BTreeMap<String, String>,
    mangohud_libs: &[PathBuf],
    mangohud_layer_dir: Option<&Path>,
) {
    apply_profile_to_command_recording_limit(
        cmd, profile, base_env, mangohud_libs, mangohud_layer_dir, |_| false,
    );
}

pub(crate) fn apply_profile_to_command_recording_limit(
    cmd: &mut Command,
    profile: &PerformanceProfile,
    base_env: &BTreeMap<String, String>,
    mangohud_libs: &[PathBuf],
    mangohud_layer_dir: Option<&Path>,
    wrapper_reserves: impl Fn(&str) -> bool,
) -> InjectedFrameLimit {
    // Each launcher path builds a new Command. Capture its original, user-owned
    // environment before overlaying this game's preferences; never modify the
    // parent process or reuse an environment derived for a previous launch.
    let baseline = RuntimeEnvBaseline::from(effective_command_env(cmd, base_env));
    let existing = &baseline.0;
    let mut framegen_request = FramegenRequest::default();
    framegen_request.observe_map(existing);
    framegen_request.observe_command(cmd);
    let (lsfg, vela) = framegen_request.active();
    let framegen_active = lsfg || vela;
    // Explicit removals, inherited/command values and real env-wrapper
    // operands reserve the family. An unset is not permission to reinsert.
    let reserves = |key| wrapper_reserves(key) || user_reserves_display_hint(cmd, base_env, key);
    let explicit_scaler = WINE_SCALING_KEYS.iter().any(|key| reserves(key));
    let explicit_dxvk_cap = reserves("DXVK_FRAME_RATE");
    let owner_scaling_mode = reserves(SCALING_MODE_HINT);
    let owner_half_rate = reserves(HALF_RATE_HINT);
    let mut overrides = build_runtime_env_with_framegen(profile, existing, framegen_active,
        explicit_scaler, explicit_dxvk_cap);
    let fps = profile.fps_limit.as_u32();
    let mut wire_mangohud = overrides.get("MANGOHUD").map(String::as_str) == Some("1");
    if fps.is_none() && profile.overlay_level != OverlayLevel::Off {
        let explicit_hud_layer = ["LD_PRELOAD", "VK_INSTANCE_LAYERS", "VK_LOADER_LAYERS_ENABLE"]
            .iter()
            .filter_map(|key| existing.get(*key))
            .any(|value| value.to_ascii_lowercase().contains("mangohud"));
        let external_activation = reserves("MANGOHUD") || explicit_hud_layer;
        if external_activation
            || ["MANGOHUD_CONFIG", "MANGOHUD_CONFIGFILE", "MANGOHUD_PRESETSFILE"]
                .iter()
                .any(|key| reserves(key))
        {
            // An empty or removed selection is still user-owned. Even a
            // HUD-only inline config can shadow the selected external file.
            overrides.remove("MANGOHUD_CONFIG");
        }
        if external_activation {
            overrides.remove("MANGOHUD");
            wire_mangohud &= !explicit_hud_layer && !wrapper_reserves("MANGOHUD")
                && existing.get("MANGOHUD").is_some_and(|value| is_truthy(value.trim()));
        }
    }
    let injected = InjectedFrameLimit {
        allow_tearing: profile.allow_tearing,
        dxvk: fps.filter(|_| overrides.contains_key("DXVK_FRAME_RATE")),
        mangohud: fps.filter(|fps| {
            !existing.get("MANGOHUD_CONFIG").is_some_and(|config| mangohud_has_external_cap(config))
                && overrides.get("MANGOHUD_CONFIG").is_some_and(|config| {
                    config.split(',').filter_map(|token| token.split_once('='))
                        .any(|(key, value)| key.trim() == "fps_limit" && value.trim().parse::<u32>().ok() == Some(*fps))
                })
        }),
    };

    // Always clear any managed AURORA_PERF_* marker that is not active for this
    // launch so resetting/disabling a setting never leaves stale vars behind.
    for &key in MANAGED_AURORA_PERF_KEYS {
        // Explicit launch assignments/removals (including an env wrapper) and
        // user-inherited values win for these two advisory display settings.
        // Inspect before injecting; the generic baseline scrubs stale Aurora
        // markers, and the command is fresh for each launch.
        if (key == SCALING_MODE_HINT && owner_scaling_mode)
            || (key == HALF_RATE_HINT && owner_half_rate)
        {
            continue;
        }
        if let Some(val) = overrides.get(key) {
            cmd.env(key, val);
        } else {
            cmd.env_remove(key);
        }
    }
    for (key, val) in &overrides {
        if !MANAGED_AURORA_PERF_KEYS.contains(&key.as_str()) {
            cmd.env(key, val);
        }
    }

    if wire_mangohud {
        let existing_preload = existing.get("LD_PRELOAD").map(String::as_str);
        let already_preloaded = existing_preload.is_some_and(|p| p.contains("libMangoHud"));
        if !already_preloaded && !mangohud_libs.is_empty() {
            let preload = append_colon_entries(existing_preload, mangohud_libs);
            if !preload.is_empty() {
                cmd.env("LD_PRELOAD", preload);
            }
            let pv_dirs: Vec<PathBuf> = mangohud_libs
                .iter()
                .filter_map(|p| p.parent())
                .filter(|d| !d.as_os_str().is_empty() && *d != Path::new("/") && *d != Path::new("/usr"))
                .map(Path::to_path_buf)
                .collect();
            if !pv_dirs.is_empty() {
                let pv_ro = append_colon_entries(
                    existing.get("PRESSURE_VESSEL_FILESYSTEMS_RO").map(String::as_str),
                    &pv_dirs,
                );
                if !pv_ro.is_empty() {
                    cmd.env("PRESSURE_VESSEL_FILESYSTEMS_RO", pv_ro);
                }
            }
        }
        if let Some(layer_dir) = mangohud_layer_dir {
            let layers = append_colon_entries(
                existing.get("VK_ADD_IMPLICIT_LAYER_PATH").map(String::as_str),
                &[layer_dir.to_path_buf()],
            );
            if !layers.is_empty() {
                cmd.env("VK_ADD_IMPLICIT_LAYER_PATH", layers);
            }
        }
    }
    injected
}

/// Load the saved performance profile store (respecting `AURORA_ISOLATED_PROBE=1`)
/// and apply the resolved profile for `app_id` onto `cmd`.
pub fn apply_to_command(cmd: &mut Command, app_id: Option<AppId>) {
    apply_to_command_recording_limit(cmd, app_id, |_| false);
}

pub(crate) fn apply_to_command_recording_limit(
    cmd: &mut Command,
    app_id: Option<AppId>,
    wrapper_reserves: impl Fn(&str) -> bool,
) -> InjectedFrameLimit {
    let isolated = std::env::var_os("AURORA_ISOLATED_PROBE").as_deref() == Some(OsStr::new("1"));
    let profile = if isolated {
        PerformanceProfile::default()
    } else {
        let (store, _) = load_from_path(&default_profiles_path());
        // The Odin display producer used to write a competing scaling marker
        // that was then removed or overwritten by this final launch step.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let display_scaling = app_id.filter(|&id| id != 0)
            .and_then(crate::launch::odin_display::saved_scaling_for_managed_launch);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let display_scaling = None;
        store.launch_profile(app_id, display_scaling)
    };
    let base_env: BTreeMap<String, String> = std::env::vars().collect();
    let mh_libs = system_mangohud_preload_libs();
    let mh_layer = system_mangohud_layer_dir();
    apply_profile_to_command_recording_limit(
        cmd, &profile, &base_env, &mh_libs, mh_layer.as_deref(), wrapper_reserves,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w37_tearing_snapshot_is_independent_of_an_absent_frame_limit() {
        for allow_tearing in [false, true] {
            let profile = PerformanceProfile { allow_tearing, ..Default::default() };
            assert!(profile.fps_limit.as_u32().is_none());
            let mut cmd = Command::new("synthetic-never-spawned");
            let frozen = apply_profile_to_command_recording_limit(
                &mut cmd, &profile, &Default::default(), &[], None, |_| false,
            );
            assert_eq!(frozen.allow_tearing, allow_tearing);
            assert_eq!((frozen.dxvk, frozen.mangohud), (None, None));
        }
    }

    #[test]
    fn w52_hud_off_preserves_explicit_configuration_sources_and_unsets() {
        let profile = PerformanceProfile { overlay_level: OverlayLevel::Fps, ..Default::default() };
        assert_eq!(profile.fps_limit, FpsLimit::Off);
        for key in ["MANGOHUD_CONFIG", "MANGOHUD_CONFIGFILE", "MANGOHUD_PRESETSFILE"] {
            for value in ["", "fixture-value"] {
                let inherited = BTreeMap::from([(key.to_owned(), value.to_owned())]);
                let mut cmd = Command::new("synthetic-never-spawned");
                apply_profile_to_command_recording_limit(
                    &mut cmd, &profile, &inherited, &[], None, |_| false,
                );
                assert!(!cmd.get_envs().any(|(name, _)| name == key));
                assert!(!cmd.get_envs().any(|(name, _)| name == "MANGOHUD_CONFIG"));
                assert!(!cmd.get_envs().any(|(name, _)| name == "DXVK_FRAME_RATE"));
            }
            let mut cmd = Command::new("synthetic-never-spawned");
            cmd.env_remove(key);
            apply_profile_to_command_recording_limit(
                &mut cmd, &profile, &BTreeMap::new(), &[], None, |_| false,
            );
            assert!(cmd.get_envs().any(|(name, value)| name == key && value.is_none()));
            assert!(!cmd.get_envs().any(|(name, value)| name == "MANGOHUD_CONFIG" && value.is_some()));

            let mut nested = Command::new("synthetic-outer-wrapper");
            nested.args(["synthetic-inner-wrapper", "synthetic-never-spawned"]);
            apply_profile_to_command_recording_limit(
                &mut nested, &profile, &BTreeMap::new(), &[], None, |name| name == key,
            );
            assert!(!nested.get_envs().any(|(name, _)| name == "MANGOHUD_CONFIG"));
            assert_eq!(nested.get_args().count(), 2);
        }

        let mut cmd = Command::new("synthetic-never-spawned");
        cmd.env_remove("MANGOHUD");
        apply_profile_to_command_recording_limit(
            &mut cmd, &profile, &BTreeMap::new(), &[], None, |_| false,
        );
        assert!(cmd.get_envs().any(|(name, value)| name == "MANGOHUD" && value.is_none()));
        assert!(!cmd.get_envs().any(|(name, _)| name == "MANGOHUD_CONFIG"));

        let mut layer = Command::new("synthetic-never-spawned");
        layer.env("VK_INSTANCE_LAYERS", "VK_LAYER_MANGOHUD_overlay");
        apply_profile_to_command_recording_limit(
            &mut layer, &profile, &BTreeMap::new(), &[], None, |_| false,
        );
        assert!(!layer.get_envs().any(|(name, _)| name == "MANGOHUD_CONFIG" || name == "MANGOHUD"));
    }

    #[test]
    fn w16_persistence_coalesces_revisions_without_cross_game_receipts() {
        use ProfilePersistenceStatus::*;
        let mut tracker = ProfilePersistenceTracker::default();
        let mut store = ProfileStore::default();
        let (a, b) = (42, 43);
        store.set_per_game_enabled(a, true);
        store.set_per_game_enabled(b, true);
        tracker.load(&store, LoadStatus::Loaded, 10);
        assert_eq!(tracker.status(&store, Some(a)), Verified);
        store.update_active(Some(a), |p| p.fps_limit = FpsLimit::Fps30);
        tracker.record_selection(11, &store, false);
        let first = store.clone();
        store.update_active(Some(a), |p| p.fps_limit = FpsLimit::Fps60);
        tracker.record_selection(12, &store, false);
        assert_eq!(tracker.status(&store, Some(b)), Verified);
        store.update_active(Some(b), |p| p.fps_limit = FpsLimit::Fps90);
        tracker.record_selection(13, &store, false);
        assert!(tracker.accept_verified(11, first));
        assert_eq!(tracker.status(&store, Some(a)), Pending);
        assert_eq!(tracker.status(&store, Some(b)), Pending);
        assert!(tracker.accept_verified(13, store.clone()));
        assert_eq!(tracker.status(&store, Some(a)), Verified);
        assert_eq!(tracker.status(&store, Some(b)), Verified);
        assert!(!tracker.accept_failure(12, std::io::ErrorKind::StorageFull));
    }

    #[test]
    fn w16_persistence_failure_restore_and_retry_require_new_readback() {
        use ProfilePersistenceStatus::*;
        let mut tracker = ProfilePersistenceTracker::default();
        let mut store = ProfileStore::default();
        store.set_per_game_enabled(42, true);
        store.set_per_game_enabled(43, true);
        tracker.load(&store, LoadStatus::Loaded, 1);
        let original = store.active_profile(Some(42)).fps_limit;
        store.update_active(Some(42), |p| p.fps_limit = FpsLimit::Fps90);
        tracker.record_selection(2, &store, false);
        let failed_store = store.clone();
        assert!(tracker.accept_failure(2, std::io::ErrorKind::StorageFull));
        assert_eq!(tracker.status(&store, Some(42)), Failed);
        assert_eq!(tracker.status(&store, Some(43)), Verified);
        assert_eq!(tracker.status(&store, None), Verified);
        assert_eq!(tracker.session_status(&store), Some(Failed));
        assert_eq!(tracker.retry_revision(&store), Some(2));
        store.update_active(Some(42), |p| p.fps_limit = original);
        assert_eq!(tracker.retry_revision(&store), None, "not the tracked selection");
        tracker.record_selection(3, &store, false);
        assert_eq!(tracker.status(&store, Some(42)), Pending);
        assert_eq!(tracker.session_status(&store), Some(Pending));
        assert_eq!(tracker.retry_revision(&store), None);
        assert!(!tracker.accept_verified(2, failed_store));
        assert!(tracker.accept_failure(3, std::io::ErrorKind::PermissionDenied));
        assert_eq!(tracker.status(&store, Some(42)), Failed);
        assert_eq!(tracker.retry_revision(&store), Some(3));
        tracker.record_selection(4, &store, true);
        assert_eq!(tracker.status(&store, Some(42)), Pending);
        assert_eq!(tracker.retry_revision(&store), None);
        assert!(tracker.accept_verified(4, store.clone()));
        assert_eq!(tracker.status(&store, Some(42)), Verified);
        assert_eq!(tracker.session_status(&store), None);
    }

    #[test]
    fn w16_persistence_switching_to_global_does_not_hide_unsaved_override() {
        use ProfilePersistenceStatus::*;
        let mut tracker = ProfilePersistenceTracker::default();
        let mut store = ProfileStore::default();
        store.set_per_game_enabled(42, true);
        tracker.load(&store, LoadStatus::Loaded, 7);
        store.set_per_game_enabled(42, false);
        tracker.record_selection(8, &store, false);
        assert_eq!(tracker.status(&store, None), Verified);
        assert_eq!(tracker.status(&store, Some(42)), Pending);
        assert_eq!(tracker.session_status(&store), Some(Pending));
        assert!(tracker.accept_failure(8, std::io::ErrorKind::StorageFull));
        assert_eq!(tracker.status(&store, None), Verified);
        assert_eq!(tracker.session_status(&store), Some(Failed));
        assert_eq!(tracker.retry_revision(&store), Some(8));
        assert!(!tracker.accept_verified(8, store.clone()));
        // A later ordinary complete-store edit can settle both scopes. Do
        // not publish a second Retry while that write is still outstanding.
        store.global.fps_limit = FpsLimit::Fps90;
        tracker.record_selection(9, &store, false);
        assert_eq!(tracker.session_status(&store), Some(Failed));
        assert_eq!(tracker.retry_revision(&store), None);
        assert!(tracker.accept_verified(9, store.clone()));
        assert_eq!(tracker.status(&store, Some(42)), Verified);
        assert_eq!(tracker.session_status(&store), None);
        tracker.load(&store, LoadStatus::Missing, 9);
        assert!(!tracker.accept_verified(8, store.clone()));
        assert_eq!(tracker.status(&store, Some(42)), Selected);
    }

    #[test]
    fn w16_atomic_save_receipt_is_the_actual_canonical_destination() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(PROFILES_FILENAME);
        let mut selected = ProfileStore::default();
        selected.global.fps_limit = FpsLimit::Fps90;
        let observed = save_to_path_verified(&path, &selected).unwrap();
        assert_eq!(observed, selected);
        assert_eq!(read_profiles(&path, false).unwrap(), (observed, LoadStatus::Loaded));
        assert!(save_to_path_verified(&path.join("unwritable-child"), &selected).is_err());
    }

    fn cmd_env_map(cmd: &Command) -> BTreeMap<String, Option<String>> {
        cmd.get_envs()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|s| s.to_string_lossy().into_owned())))
            .collect()
    }

    #[test]
    fn ui_w06_fps_limit_preserves_v1_json_and_120_hz_divisors() {
        let expected = [
            ("off", None),
            ("24", Some(24)),
            ("30", Some(30)),
            ("40", Some(40)),
            ("45", Some(45)), // Legacy cap, not a 120 Hz divisor.
            ("60", Some(60)),
            ("90", Some(90)), // Legacy cap, not a 120 Hz divisor.
            ("120", Some(120)),
        ];
        assert_eq!(FpsLimit::ALL.len(), expected.len());
        for (limit, (json, fps)) in FpsLimit::ALL.into_iter().zip(expected) {
            let encoded = format!(r#""{json}""#);
            assert_eq!(serde_json::to_string(&limit).unwrap(), encoded);
            assert_eq!(serde_json::from_str::<FpsLimit>(&encoded).unwrap(), limit);
            assert_eq!(limit.as_u32(), fps);
        }
        let divisors: Vec<_> = FpsLimit::ALL
            .into_iter()
            .filter_map(FpsLimit::as_u32)
            .filter(|&fps| 120 % fps == 0)
            .collect();
        assert_eq!(divisors, vec![24, 30, 40, 60, 120]);
        let mut store = ProfileStore::default();
        store.global.fps_limit = FpsLimit::Fps24;
        let json = serde_json::to_value(&store).unwrap();
        assert_eq!(json["version"], serde_json::json!(1));
        assert_eq!(json["global"]["fps_limit"], serde_json::json!("24"));
        assert_eq!(
            serde_json::from_value::<ProfileStore>(json).unwrap().global.fps_limit,
            FpsLimit::Fps24,
        );
        assert!(serde_json::from_str::<FpsLimit>(r#""25""#).is_err());
    }

    #[test]
    fn ui_w06_fps_limit_24_routes_through_existing_launch_limiters() {
        let profile = PerformanceProfile {
            fps_limit: FpsLimit::Fps24,
            refresh_target: RefreshTarget::Hz120,
            ..Default::default()
        };
        let base = BTreeMap::from([("MANGOHUD_CONFIG".into(), "position=top-right".into())]);
        let mut cmd = Command::new("game");
        apply_profile_to_command_with(&mut cmd, &profile, &base, &[], None);
        let env = cmd_env_map(&cmd);
        let value = |key| env[key].as_deref();
        assert_eq!(value("AURORA_PERF_FPS_LIMIT"), Some("24"));
        assert_eq!(value("AURORA_PERF_REFRESH_HZ"), Some("120"));
        assert_eq!(value("DXVK_FRAME_RATE"), Some("24"));
        assert_eq!(value("MANGOHUD"), Some("1"));
        assert_eq!(value("MANGOHUD_CONFIG"), Some("position=top-right,no_display,fps_limit=24"));

        // Explicit user choices still take precedence over the corresponding
        // backend. An Aurora marker describes the selection, not proof of an
        // effective runtime limit.
        let mut custom = Command::new("game");
        custom.env("DXVK_FRAME_RATE", "57").env("MANGOHUD", "0");
        apply_profile_to_command_with(&mut custom, &profile, &base, &[], None);
        let env = cmd_env_map(&custom);
        assert_eq!(env["AURORA_PERF_FPS_LIMIT"].as_deref(), Some("24"));
        assert_eq!(env["DXVK_FRAME_RATE"].as_deref(), Some("57"));
        assert_eq!(env["MANGOHUD"].as_deref(), Some("0"));
        assert!(!env.contains_key("MANGOHUD_CONFIG"));

        let mut uncapped = Command::new("game");
        uncapped.env("AURORA_PERF_FPS_LIMIT", "24");
        apply_profile_to_command_with(&mut uncapped, &PerformanceProfile::default(), &BTreeMap::new(), &[], None);
        let env = cmd_env_map(&uncapped);
        assert_eq!(env.get("AURORA_PERF_FPS_LIMIT"), Some(&None));
        assert!(!env.contains_key("DXVK_FRAME_RATE"));
        assert!(!env.contains_key("MANGOHUD_CONFIG"));
    }

    #[test]
    fn w52_m27a_dormant_profile_save_restore_reprojects_each_fresh_launch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROFILES_FILENAME);
        let app = 71;
        let mut store = ProfileStore::default();
        store.global.fps_limit = FpsLimit::Fps60;
        store.global.refresh_target = RefreshTarget::Auto; // no known output rate
        store.global.scaling_filter = ScalingFilter::Linear;
        store.global.scaling_mode = ScalingMode::Fit;
        assert!(store.set_per_game_enabled(app, true));
        assert!(store.update_active(Some(app), |p| {
            p.fps_limit = FpsLimit::Fps40;
            p.refresh_target = RefreshTarget::Hz120;
            p.scaling_filter = ScalingFilter::Fsr;
            p.scaling_mode = ScalingMode::Auto;
            p.sharpness = 3;
        }));
        let base = BTreeMap::from([("DXVK_HDR".to_owned(), "1".to_owned()),
            ("ODIN_NPU_POWER_MODE".to_owned(), "original".to_owned()),
            // A stale launcher hint cannot supply the unknown current rate.
            ("AURORA_PERF_REFRESH_HZ".to_owned(), "120".to_owned())]);
        let launch = |store: &ProfileStore, app, legacy| {
            let profile = store.launch_profile(Some(app), legacy);
            let mut cmd = Command::new("synthetic-never-spawned");
            let injected = apply_profile_to_command_recording_limit(&mut cmd, &profile,
                &base, &[], None, |_| false);
            (profile, cmd_env_map(&cmd), injected)
        };
        save_to_path_verified(&path, &store).unwrap();
        let (loaded, status) = load_from_path(&path);
        assert_eq!(status, LoadStatus::Loaded);
        let (per_game, child, request) = launch(&loaded, app, Some(ScalingMode::Stretch));
        assert_eq!(per_game.scaling_mode, ScalingMode::Auto);
        assert_eq!(child[SCALING_MODE_HINT], None);
        assert_eq!(child["DXVK_FRAME_RATE"].as_deref(), Some("40"));
        assert_eq!(child["AURORA_PERF_REFRESH_HZ"].as_deref(), Some("120"));
        assert_eq!(child["WINE_FULLSCREEN_FSR"].as_deref(), Some("1"));
        assert_eq!(request.dxvk, Some(40));
        assert!(!child.contains_key("DXVK_HDR") && !child.contains_key("ODIN_NPU_POWER_MODE"));

        store = loaded;
        assert!(store.set_per_game_enabled(app, false));
        save_to_path_verified(&path, &store).unwrap();
        let (mut loaded, status) = load_from_path(&path);
        assert_eq!(status, LoadStatus::Loaded);
        let (global, child, request) = launch(&loaded, app, Some(ScalingMode::Stretch));
        assert_eq!(global.scaling_mode, ScalingMode::Stretch);
        assert_eq!(child[SCALING_MODE_HINT].as_deref(), Some("stretch"));
        assert_eq!(child["DXVK_FRAME_RATE"].as_deref(), Some("60"));
        assert_eq!(request.dxvk, Some(60));
        assert_eq!(child["AURORA_PERF_REFRESH_HZ"], None);
        assert_eq!(child["AURORA_PERF_SCALING_FILTER"], None);
        assert!(!child.contains_key("WINE_FULLSCREEN_FSR"));
        let (unrelated, _, _) = launch(&loaded, 72, None);
        assert_eq!(unrelated, loaded.global);
        assert!(loaded.set_per_game_enabled(app, true));
        save_to_path_verified(&path, &loaded).unwrap();
        let (reopened, status) = load_from_path(&path);
        assert_eq!(status, LoadStatus::Loaded);
        let (again, child, request) = launch(&reopened, app, Some(ScalingMode::Stretch));
        assert_eq!(again, per_game);
        assert_eq!(child["DXVK_FRAME_RATE"].as_deref(), Some("40"));
        assert_eq!(request.dxvk, Some(40));
        assert_eq!(child["AURORA_PERF_REFRESH_HZ"].as_deref(), Some("120"));
    }

    #[test]
    fn m46r_reopened_explicit_off_and_missing_override_launch_distinct_hud_and_caps() {
        use FpsLimit::{Fps24, Fps40, Fps60, Fps90, Off};
        use ProfilePersistenceStatus::{Pending, Verified};

        let sandbox = tempfile::tempdir().unwrap();
        let path = sandbox.path().join(PROFILES_FILENAME);
        let (a, b, absent) = (41, 42, 43);
        let mut store = ProfileStore::default();
        store.update_active(None, |p| {
            p.fps_limit = Fps60;
            p.overlay_level = OverlayLevel::HorizontalBar;
        });
        assert!(store.set_per_game_enabled(a, true));
        assert!(store.update_active(Some(a), |p| {
            p.fps_limit = Fps24;
            p.overlay_level = OverlayLevel::Off;
        }));
        assert!(store.update_active(Some(a), |p| p.fps_limit = Off));
        assert!(store.set_per_game_enabled(b, true));
        assert!(store.update_active(Some(b), |p| {
            p.fps_limit = Fps40;
            p.overlay_level = OverlayLevel::Detailed;
        }));

        let baseline_env = BTreeMap::from([
            ("DXVK_HDR".to_owned(), "1".to_owned()),
            ("ODIN_NPU_POWER_MODE".to_owned(), "original".to_owned()),
            ("MANGOHUD_CONFIG".to_owned(), "position=top-left".to_owned()),
        ]);
        let baseline = RuntimeEnvBaseline::from(baseline_env.clone());
        let assert_launch = |saved: &ProfileStore, app, cap: FpsLimit, hud: OverlayLevel| {
            let profile = saved.launch_profile(Some(app), None);
            assert_eq!((profile.fps_limit, profile.overlay_level), (cap, hud));
            let cap_text = cap.as_u32().map(|fps| fps.to_string());
            let projected = transition_runtime_env(saved, Some(app), &baseline);
            assert_eq!(projected.get("AURORA_PERF_FPS_LIMIT"), cap_text.as_ref());
            assert_eq!(projected.get("DXVK_FRAME_RATE"), cap_text.as_ref());
            assert_eq!(projected.get("AURORA_PERF_OVERLAY").map(String::as_str), hud.as_env_value());
            assert_eq!(projected.get("DXVK_HDR"), baseline_env.get("DXVK_HDR"));
            assert_eq!(projected.get("ODIN_NPU_POWER_MODE"), baseline_env.get("ODIN_NPU_POWER_MODE"));
            if cap == Off && hud == OverlayLevel::Off {
                assert_eq!(projected, baseline_env);
            }

            let mut cmd = Command::new("synthetic-never-spawned");
            let record = apply_profile_to_command_recording_limit(
                &mut cmd, &profile, &baseline_env, &[], None, |_| false,
            );
            let child = cmd_env_map(&cmd);
            assert_eq!(child["AURORA_PERF_FPS_LIMIT"], cap_text);
            assert_eq!(child.get("DXVK_FRAME_RATE"), cap_text.as_ref().map(|_| &child["AURORA_PERF_FPS_LIMIT"]));
            assert_eq!(child["AURORA_PERF_OVERLAY"].as_deref(), hud.as_env_value());
            assert_eq!((record.dxvk, record.mangohud), (cap.as_u32(), cap.as_u32()));
            assert!(!child.contains_key("DXVK_HDR") && !child.contains_key("ODIN_NPU_POWER_MODE"));

            // An explicit user limit is never replaced by either scope. The
            // selected value and the caps actually injected are different facts.
            let mut reserved = Command::new("synthetic-never-spawned");
            reserved.env("DXVK_FRAME_RATE", "57");
            let record = apply_profile_to_command_recording_limit(
                &mut reserved, &profile, &baseline_env, &[], None, |_| false,
            );
            let child = cmd_env_map(&reserved);
            assert_eq!(child["DXVK_FRAME_RATE"].as_deref(), Some("57"));
            assert_eq!(child["AURORA_PERF_FPS_LIMIT"].as_deref(), cap_text.as_deref());
            assert_eq!((record.dxvk, record.mangohud), (None, None));
        };

        save_to_path_verified(&path, &store).unwrap();
        let (mut store, status) = load_from_path(&path);
        assert_eq!(status, LoadStatus::Loaded);
        let mut tracker = ProfilePersistenceTracker::default();
        tracker.load(&store, status, 20);
        assert_launch(&store, a, Off, OverlayLevel::Off);
        assert_launch(&store, absent, Fps60, OverlayLevel::HorizontalBar);
        assert_eq!(store.remembered_fps(Some(a)), Some(Fps24));

        assert!(store.set_per_game_enabled(a, false));
        tracker.record_selection(21, &store, false);
        let disabled = store.clone();
        assert_eq!(tracker.status(&store, None), Verified);
        assert_eq!(tracker.status(&store, Some(a)), Pending);
        assert!(store.update_active(Some(a), |p| p.fps_limit = Fps90));
        assert_eq!(disabled.changed_scopes(&store), vec![ProfileScope::Global]);
        tracker.record_selection(22, &store, false);
        let global_readback = save_to_path_verified(&path, &store).unwrap();
        let (mut reopened, status) = load_from_path(&path);
        assert_eq!(status, LoadStatus::Loaded);
        assert_eq!(reopened.active_scope(Some(a)), ProfileScope::Global);
        assert_ne!(reopened.scope_snapshot(ProfileScope::PerGame(a)), reopened.scope_snapshot(ProfileScope::PerGame(absent)));
        for app in [a, absent] {
            assert_launch(&reopened, app, Fps90, OverlayLevel::HorizontalBar);
        }
        assert_launch(&reopened, b, Fps40, OverlayLevel::Detailed);
        assert_eq!(transition_runtime_env(&reopened, None, &baseline), baseline_env);

        assert!(reopened.set_per_game_enabled(a, true));
        tracker.record_selection(23, &reopened, false);
        assert!(tracker.accept_verified(22, global_readback));
        assert_eq!(tracker.status(&reopened, None), Verified);
        assert_eq!(tracker.status(&reopened, Some(a)), Pending);
        assert!(!tracker.accept_verified(21, disabled));
        assert_launch(&reopened, a, Off, OverlayLevel::Off);
        assert_eq!(reopened.remembered_fps(Some(a)), Some(Fps24));
        assert!(tracker.accept_verified(23, save_to_path_verified(&path, &reopened).unwrap()));
        let (again, status) = load_from_path(&path);
        assert_eq!(status, LoadStatus::Loaded);
        assert_eq!(tracker.status(&again, Some(a)), Verified);
        assert_launch(&again, a, Off, OverlayLevel::Off);
        assert_launch(&again, absent, Fps90, OverlayLevel::HorizontalBar);
        assert_launch(&again, b, Fps40, OverlayLevel::Detailed);
    }


    #[test]
    fn w52_m27a_explicit_cap_removal_and_known_wrapper_scaler_are_not_reinjected() {
        let profile = PerformanceProfile { fps_limit: FpsLimit::Fps40,
            scaling_filter: ScalingFilter::Fsr, sharpness: 3,
            scaling_mode: ScalingMode::Fill, half_rate_shading: true,
            ..Default::default() };
        let base = BTreeMap::new();
        for inherited in [BTreeMap::new(), BTreeMap::from([("DXVK_FRAME_RATE".into(), "57".into())])] {
            let mut cmd = Command::new("synthetic-never-spawned");
            cmd.env_remove("DXVK_FRAME_RATE");
            let receipt = apply_profile_to_command_recording_limit(&mut cmd, &profile,
                &inherited, &[], None, |_| false);
            let child = cmd_env_map(&cmd);
            assert_eq!(child["DXVK_FRAME_RATE"], None);
            assert_eq!((receipt.dxvk, receipt.mangohud), (None, None));
            assert!(!child["MANGOHUD_CONFIG"].as_deref().unwrap().contains("fps_limit="));
            assert_eq!(child["AURORA_PERF_FPS_LIMIT"].as_deref(), Some("40"));
        }
        for operands in [
            vec!["-u", "DXVK_FRAME_RATE", "synthetic-never-spawned"],
            vec!["--unset=DXVK_FRAME_RATE", "synthetic-never-spawned"],
            vec!["-uDXVK_FRAME_RATE", "synthetic-never-spawned"],
            vec!["DXVK_FRAME_RATE=57", "synthetic-never-spawned"],
            vec!["-i", "synthetic-never-spawned"],
        ] {
            let mut cmd = Command::new("env");
            cmd.args(operands);
            let receipt = apply_profile_to_command_recording_limit(&mut cmd, &profile,
                &base, &[], None, |_| false);
            assert!(!cmd_env_map(&cmd).contains_key("DXVK_FRAME_RATE"));
            assert_eq!((receipt.dxvk, receipt.mangohud), (None, None));
        }
        for filter in [ScalingFilter::Integer, ScalingFilter::Fsr] {
            for key in WINE_SCALING_KEYS {
                let profile = PerformanceProfile { scaling_filter: filter, ..profile };
                let mut cmd = Command::new("fixture-known-outer");
                cmd.args(["fixture-inner", "synthetic-never-spawned"]);
                let receipt = apply_profile_to_command_recording_limit(&mut cmd, &profile,
                    &base, &[], None, |k| k == key || k == "DXVK_FRAME_RATE"
                        || k == SCALING_MODE_HINT || k == HALF_RATE_HINT);
                let child = cmd_env_map(&cmd);
                assert!(WINE_SCALING_KEYS.iter().all(|k| !child.contains_key(*k)));
                assert!(!child.contains_key(SCALING_MODE_HINT) && !child.contains_key(HALF_RATE_HINT));
                assert!(!child.contains_key("DXVK_FRAME_RATE"));
                assert_eq!((receipt.dxvk, receipt.mangohud), (None, None));
                assert_eq!(cmd.get_args().count(), 2);
            }
        }
        let mut plain = Command::new("synthetic-never-spawned");
        // Game arguments with assignment-like spelling are not wrappers.
        plain.arg("DXVK_FRAME_RATE=57");
        let receipt = apply_profile_to_command_recording_limit(&mut plain, &profile,
            &base, &[], None, |_| false);
        let child = cmd_env_map(&plain);
        assert_eq!(receipt.dxvk, Some(40));
        assert_eq!(child["DXVK_FRAME_RATE"].as_deref(), Some("40"));
        assert_eq!(child["WINE_FULLSCREEN_FSR"].as_deref(), Some("1"));
        assert_eq!(child[SCALING_MODE_HINT].as_deref(), Some("fill"));
    }

    #[test]
    fn w18_native_preferences_round_trip_five_modes_and_keep_filter_and_sharpness() {
        let mut store = ProfileStore::default();
        store.global.scaling_mode = ScalingMode::Fill;
        store.global.scaling_filter = ScalingFilter::Fsr;
        store.global.sharpness = 3;
        assert!(store.set_per_game_enabled(71, true));
        for mode in ScalingMode::ALL.into_iter().chain(ScalingMode::ALL.into_iter().rev()) {
            store.update_active(Some(71), |p| p.scaling_mode = mode);
            let decoded: ProfileStore = serde_json::from_slice(&serde_json::to_vec(&store).unwrap()).unwrap();
            let profile = decoded.launch_profile(Some(71), Some(ScalingMode::Stretch));
            assert_eq!(profile.scaling_mode, mode);
            assert_eq!(profile.scaling_filter, ScalingFilter::Fsr);
            assert_eq!(profile.sharpness, 3);
            let mut cmd = Command::new("not-run");
            apply_profile_to_command_with(&mut cmd, &profile, &BTreeMap::new(), &[], None);
            let child = cmd_env_map(&cmd);
            assert_eq!(child[SCALING_MODE_HINT].as_deref(), mode.as_env_value());
            assert_eq!(child["AURORA_PERF_SCALING_FILTER"].as_deref(), Some("fsr"));
            assert_eq!(child["AURORA_PERF_SHARPNESS"].as_deref(), Some("3"));
        }
        assert!(store.set_per_game_enabled(71, false));
        assert_eq!(store.launch_profile(Some(71), Some(ScalingMode::Stretch)).scaling_mode, ScalingMode::Stretch);
        assert_eq!(store.launch_profile(Some(72), None).scaling_mode, ScalingMode::Fill);
        assert_eq!(store.launch_profile(None, Some(ScalingMode::Fit)).scaling_mode, ScalingMode::Fill);
        let baseline = RuntimeEnvBaseline::default();
        for app in [None, Some(0)] {
            assert!(transition_runtime_env(&store, app, &baseline).is_empty());
        }
    }

    #[test]
    fn w18_user_display_choices_and_external_frame_limiters_win_over_advisories() {
        let profile = PerformanceProfile {
            scaling_mode: ScalingMode::Fill,
            half_rate_shading: true,
            fps_limit: FpsLimit::Fps40,
            ..Default::default()
        };
        let inherited = BTreeMap::from([
            (SCALING_MODE_HINT.to_owned(), "fit".to_owned()),
            ("MANGOHUD_CONFIG".to_owned(), "position=top-left,fps_limit=90".to_owned()),
        ]);
        let mut user = Command::new("not-run");
        user.env_remove(HALF_RATE_HINT);
        apply_profile_to_command_with(&mut user, &profile, &inherited, &[], None);
        let env = cmd_env_map(&user);
        assert!(!env.contains_key(SCALING_MODE_HINT));
        assert_eq!(env[HALF_RATE_HINT], None);
        assert_eq!(env["AURORA_PERF_FPS_LIMIT"].as_deref(), Some("40"));
        assert!(!env.contains_key("DXVK_FRAME_RATE"));
        assert_eq!(env["MANGOHUD_CONFIG"].as_deref(), Some("position=top-left,fps_limit=90,no_display"));

        let mut wrapped = Command::new("systemd-run");
        wrapped.args(["--scope", "--", "env", "-u", HALF_RATE_HINT, "not-run"]);
        apply_profile_to_command_with(&mut wrapped, &profile, &BTreeMap::new(), &[], None);
        assert!(!cmd_env_map(&wrapped).contains_key(HALF_RATE_HINT));
        let mut game_arg = Command::new("not-run");
        game_arg.arg("AURORA_PERF_SCALING_MODE=ordinary-game-argument");
        apply_profile_to_command_with(&mut game_arg, &profile, &BTreeMap::new(), &[], None);
        assert_eq!(cmd_env_map(&game_arg)[SCALING_MODE_HINT].as_deref(), Some("fill"));

        let mut framegen = Command::new("lsfg-vk");
        framegen.env("MANGOHUD", "0").env("DXVK_FRAME_RATE", "57");
        apply_profile_to_command_with(&mut framegen, &profile, &BTreeMap::new(), &[], None);
        let env = cmd_env_map(&framegen);
        assert_eq!(env[SCALING_MODE_HINT], None);
        assert_eq!(env[HALF_RATE_HINT], None);
        assert_eq!(env["DXVK_FRAME_RATE"].as_deref(), Some("57"));
        assert_eq!(env["MANGOHUD"].as_deref(), Some("0"));
    }

    #[test]
    fn w52aa_passive_profile_read_neither_creates_nor_rewrites_storage() {
        let sandbox = tempfile::tempdir().unwrap();
        let dir = sandbox.path().join("profiles");
        assert_eq!(read_profiles_in_dir(&dir), (ProfileStore::default(), LoadStatus::Missing));
        assert!(!dir.exists());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join(PROFILES_FILENAME);
        let mut store = ProfileStore::default();
        store.global.fps_limit = FpsLimit::Fps40;
        let bytes = serde_json::to_vec(&store).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(read_profiles_in_dir(&dir), (store, LoadStatus::Loaded));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let malformed = b"not a profiles document";
        std::fs::write(&path, malformed).unwrap();
        assert_eq!(read_profiles_in_dir(&dir), (ProfileStore::default(), LoadStatus::CorruptFallback));
        assert_eq!(std::fs::read(&path).unwrap(), malformed);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }

    #[test]
    fn w9a_scope_change_restores_user_environment_and_discards_game_only_overrides() {
        let original = BTreeMap::from([
            ("DXVK_FRAME_RATE".to_owned(), "57".to_owned()),
            ("MANGOHUD_CONFIG".to_owned(), "position=top-left".to_owned()),
            ("MESA_VK_WSI_PRESENT_MODE".to_owned(), "fifo".to_owned()),
            ("ENABLE_LSFG_VK".to_owned(), "0".to_owned()),
            ("DXVK_HDR".to_owned(), "1".to_owned()),
        ]);
        let baseline = RuntimeEnvBaseline::from(original.clone());
        let mut store = ProfileStore::default();
        store.set_use_per_game_profile(77, true);
        store.update_active(Some(77), |profile| {
            profile.fps_limit = FpsLimit::Fps40;
            profile.allow_tearing = true;
            profile.scaling_filter = ScalingFilter::Fsr;
            profile.sharpness = 5;
        });
        let game = transition_runtime_env(&store, Some(77), &baseline);
        assert_eq!(game["DXVK_FRAME_RATE"], "57");
        assert!(game.contains_key("MANGOHUD") && game.contains_key("WINE_FULLSCREEN_FSR"));
        assert_ne!(game["MANGOHUD_CONFIG"], original["MANGOHUD_CONFIG"]);
        for next in [Some(88), None] {
            assert_eq!(transition_runtime_env(&store, next, &baseline), original);
        }
    }

    #[test]
    fn a_override_to_b_global_or_override_to_home_keeps_the_original_environment_and_daemon_scope() {
        use crate::launch::armada_session::parse_perf_state_str as parse;
        use ArmadaScopeReceipt as R;
        let inherited = BTreeMap::from([
            ("DXVK_HDR".to_owned(), "1".to_owned()), ("TU_DEBUG".to_owned(), "noubwc,global".to_owned()),
            ("USER_PATH".to_owned(), "/home/player/My Games".to_owned()),
        ]);
        let baseline = RuntimeEnvBaseline::from(inherited.clone());
        let mut store = ProfileStore::default();
        store.global.fps_limit = FpsLimit::Fps60;
        assert!(store.set_per_game_enabled(11, true));
        store.update_active(Some(11), |p| p.fps_limit = FpsLimit::Fps30);
        let da = parse(r#"{"override":{"appid":"11","pid":101,"active":true},"global":{"nice":0}}"#).unwrap();
        let db = parse(r#"{"override":{"appid":"22","pid":202,"active":true},"global":{"nice":0}}"#).unwrap();
        let home = parse(r#"{"override":null,"global":{"nice":0}}"#).unwrap();
        let mut observed = ArmadaScopeReadback::default();
        let env = |store: &ProfileStore, app| transition_runtime_env(store, app, &baseline);
        assert_eq!(env(&store, Some(11))["AURORA_PERF_FPS_LIMIT"], "30");
        assert_eq!(observed.observe(store.active_scope(Some(11)), Some(&da)), R::OverrideFor(11));
        assert_eq!(env(&store, Some(22))["AURORA_PERF_FPS_LIMIT"], "60");
        assert_eq!(observed.observe(store.active_scope(Some(22)), Some(&da)), R::OtherOverride(11));
        assert_eq!(observed.observe(store.active_scope(Some(22)), Some(&home)), R::GlobalRestored);
        assert!(store.set_per_game_enabled(22, true));
        store.update_active(Some(22), |p| p.fps_limit = FpsLimit::Fps45);
        let b = env(&store, Some(22));
        assert_eq!(b["AURORA_PERF_FPS_LIMIT"], "45");
        assert_eq!(b["DXVK_HDR"], "1");
        assert_eq!(b["TU_DEBUG"], "noubwc,global");
        assert_eq!(observed.observe(store.active_scope(Some(22)), Some(&db)), R::OverrideFor(22));
        assert_eq!(env(&store, None), inherited);
        assert_eq!(env(&store, Some(0)), inherited);
        for (sample, receipt) in [
            (Some(db), R::OtherOverride(22)), (None, R::NoStateFile),
            (Some(parse(r#"{"global":{"nice":5}}"#).unwrap()), R::BaselineChanged),
            (Some(parse(r#"{}"#).unwrap()), R::Unconfirmed),
            (Some(parse(r#"{"override":{"pid":303},"appid":"22"}"#).unwrap()), R::Unconfirmed),
            (Some(home), R::GlobalRestored),
        ] {
            assert_eq!(observed.observe(ProfileScope::Global, sample.as_ref()), receipt);
        }
    }

    #[test]
    fn high_bit_shortcut_uses_its_own_profile_and_wrapper_is_idempotent() {
        let steam = 99;
        let shortcut = 0x8000_0063;
        let original = BTreeMap::from([("TU_DEBUG".into(), "gmem".into()),
            ("MANGOHUD_CONFIG".into(), "position=top-left".into())]);
        let baseline = RuntimeEnvBaseline::from(original.clone());
        let mut store = ProfileStore::default();
        assert!(store.set_per_game_enabled(shortcut, true));
        store.update_active(Some(shortcut), |p| {
            p.overlay_level = OverlayLevel::HorizontalBar;
            p.fps_limit = FpsLimit::Fps40;
        });
        let env = transition_runtime_env(&store, Some(shortcut), &baseline);
        assert_eq!(env["AURORA_PERF_FPS_LIMIT"], "40");
        for next in [Some(steam), None, Some(0)] {
            assert_eq!(transition_runtime_env(&store, next, &baseline), original);
        }
        let mut cmd = Command::new("game");
        let profile = store.active_profile(Some(shortcut));
        let libs = vec![PathBuf::from("/test/overlay/libMangoHud.so")];
        apply_profile_to_command_with(&mut cmd, &profile, &original, &libs, None);
        let first = cmd_env_map(&cmd);
        apply_profile_to_command_with(&mut cmd, &profile, &original, &libs, None);
        assert_eq!(cmd_env_map(&cmd), first);
        assert_eq!(inspect_launch_options("vela-run %command% lsfg-vk MANGOHUD=0"), (false, true, false));
    }

    #[test]
    fn all_five_settings_and_mangohud_preload_wire_into_command() {
        let tmp = tempfile::tempdir().unwrap();
        let mh_dir = tmp.path().join("mangohud");
        let layer_dir = tmp.path().join("implicit_layer.d");
        std::fs::create_dir_all(&mh_dir).unwrap();
        std::fs::create_dir_all(&layer_dir).unwrap();
        let shim = mh_dir.join("libMangoHud_shim.so");
        let opengl = mh_dir.join("libMangoHud_opengl.so");
        std::fs::write(&shim, b"").unwrap();
        std::fs::write(&opengl, b"").unwrap();
        std::fs::write(layer_dir.join("MangoHud.aarch64.json"), b"{}").unwrap();

        let libs = mangohud_preload_libs_in(&[mh_dir.clone()]);
        assert_eq!(libs.len(), 2);
        let found_layer = mangohud_layer_dir_in(&[layer_dir.clone()]).unwrap();

        // Matches Round 9 S04.03/S04.04 test configuration:
        // 30 FPS limit, 60 Hz refresh hint, allow tearing, FPS overlay, Nearest scaling.
        let profile = PerformanceProfile {
            fps_limit: FpsLimit::Fps30,
            refresh_target: RefreshTarget::Hz60,
            allow_tearing: true,
            overlay_level: OverlayLevel::Fps,
            scaling_filter: ScalingFilter::Nearest,
            sharpness: 0,
            ..Default::default()
        };
        let mut cmd = Command::new("VVVVVV");
        let mut base = BTreeMap::new();
        base.insert("DXVK_HDR".into(), "1".into());
        base.insert("ODIN_NPU_POWER_MODE".into(), "readonly".into());
        base.insert("LD_PRELOAD".into(), "/existing/preload.so".into());

        apply_profile_to_command_with(&mut cmd, &profile, &base, &libs, Some(&found_layer));
        let envs = cmd_env_map(&cmd);

        assert_eq!(envs.get("AURORA_PERF_FPS_LIMIT").and_then(|v| v.as_deref()), Some("30"));
        assert_eq!(envs.get("AURORA_PERF_REFRESH_HZ").and_then(|v| v.as_deref()), Some("60"));
        assert_eq!(envs.get("AURORA_PERF_ALLOW_TEARING").and_then(|v| v.as_deref()), Some("1"));
        assert_eq!(envs.get("AURORA_PERF_OVERLAY").and_then(|v| v.as_deref()), Some("fps"));
        assert_eq!(envs.get("AURORA_PERF_SCALING").and_then(|v| v.as_deref()), Some("nearest"));
        assert_eq!(envs.get("AURORA_PERF_SCALING_FILTER").and_then(|v| v.as_deref()), Some("nearest"));
        assert_eq!(envs.get("MANGOHUD").and_then(|v| v.as_deref()), Some("1"));
        assert_eq!(envs.get("MANGOHUD_CONFIG").and_then(|v| v.as_deref()), Some("fps_only,fps_limit=30"));
        assert_eq!(envs.get("MESA_VK_WSI_PRESENT_MODE").and_then(|v| v.as_deref()), Some("immediate"));
        // Pixel selection is not Integer geometry or an FSR receipt.
        assert!(!envs.contains_key("WINE_FULLSCREEN_INTEGER_SCALING"));
        assert!(!envs.contains_key("WINE_FULLSCREEN_FSR"));
        assert!(!envs.contains_key("WINE_FULLSCREEN_FSR_STRENGTH"));

        let preload = envs.get("LD_PRELOAD").and_then(|v| v.as_deref()).unwrap();
        assert!(preload.starts_with("/existing/preload.so:"), "{preload}");
        assert!(preload.contains("libMangoHud_shim.so"), "{preload}");
        assert!(preload.contains("libMangoHud_opengl.so"), "{preload}");

        let vk_layers = envs.get("VK_ADD_IMPLICIT_LAYER_PATH").and_then(|v| v.as_deref()).unwrap();
        assert!(vk_layers.contains(&found_layer.to_string_lossy().into_owned()), "{vk_layers}");

        // Protected Auto-HDR and NPU keys are never mutated.
        assert!(!envs.contains_key("DXVK_HDR"));
        assert!(!envs.contains_key("ODIN_NPU_POWER_MODE"));
    }

    #[test]
    fn per_game_override_and_reset_cleanup_leave_no_stale_vars() {
        let mut store = ProfileStore::default();
        store.global = PerformanceProfile {
            fps_limit: FpsLimit::Fps60,
            refresh_target: RefreshTarget::Hz120,
            allow_tearing: false,
            overlay_level: OverlayLevel::Off,
            scaling_filter: ScalingFilter::Linear,
            sharpness: 0,
            ..Default::default()
        };
        store.set_per_game_enabled(70300, true);
        store.update_active(Some(70300), |p| {
            p.fps_limit = FpsLimit::Fps30;
            p.refresh_target = RefreshTarget::Hz60;
            p.allow_tearing = true;
            p.overlay_level = OverlayLevel::Detailed;
            p.scaling_filter = ScalingFilter::Fsr;
        });

        let fake_lib = vec![PathBuf::from("/usr/lib/mangohud/libMangoHud_opengl.so")];
        let base = BTreeMap::new();

        // Game 70300 gets its per-game overrides.
        let mut cmd_game = Command::new("VVVVVV");
        apply_profile_to_command_with(&mut cmd_game, &store.active_profile(Some(70300)), &base, &fake_lib, None);
        let env_game = cmd_env_map(&cmd_game);
        assert_eq!(env_game.get("AURORA_PERF_FPS_LIMIT").and_then(|v| v.as_deref()), Some("30"));
        assert_eq!(env_game.get("AURORA_PERF_OVERLAY").and_then(|v| v.as_deref()), Some("detailed"));
        assert_eq!(env_game.get("AURORA_PERF_SCALING").and_then(|v| v.as_deref()), Some("fsr"));
        assert_eq!(env_game.get("WINE_FULLSCREEN_FSR").and_then(|v| v.as_deref()), Some("1"));
        assert_eq!(env_game.get("MANGOHUD").and_then(|v| v.as_deref()), Some("1"));

        // Another game (440) without per-game profile gets only global (60 FPS, 120 Hz), no tearing/scaling/overlay.
        let mut cmd_other = Command::new("tf2");
        apply_profile_to_command_with(&mut cmd_other, &store.active_profile(Some(440)), &base, &fake_lib, None);
        let env_other = cmd_env_map(&cmd_other);
        assert_eq!(env_other.get("AURORA_PERF_FPS_LIMIT").and_then(|v| v.as_deref()), Some("60"));
        assert_eq!(env_other.get("AURORA_PERF_REFRESH_HZ").and_then(|v| v.as_deref()), Some("120"));
        assert_eq!(env_other.get("AURORA_PERF_ALLOW_TEARING"), Some(&None));
        assert_eq!(env_other.get("AURORA_PERF_OVERLAY"), Some(&None));
        assert_eq!(env_other.get("AURORA_PERF_SCALING"), Some(&None));
        assert!(!env_other.contains_key("MESA_VK_WSI_PRESENT_MODE"));
        assert!(!env_other.contains_key("WINE_FULLSCREEN_FSR"));
        assert!(!env_other.contains_key("WINE_FULLSCREEN_INTEGER_SCALING"));

        // Resetting active profile clears ALL managed AURORA_PERF_* vars and injects no MangoHud/tearing/scaling.
        store.reset_active(Some(70300));
        let mut cmd_reset = Command::new("VVVVVV");
        apply_profile_to_command_with(&mut cmd_reset, &store.active_profile(Some(70300)), &base, &fake_lib, None);
        let env_reset = cmd_env_map(&cmd_reset);
        for &key in MANAGED_AURORA_PERF_KEYS {
            assert_eq!(env_reset.get(key), Some(&None), "expected {key} to be removed on reset");
        }
        assert!(!env_reset.contains_key("MANGOHUD"));
        assert!(!env_reset.contains_key("MANGOHUD_CONFIG"));
        assert!(!env_reset.contains_key("LD_PRELOAD"));
        assert!(!env_reset.contains_key("MESA_VK_WSI_PRESENT_MODE"));
        assert!(!env_reset.contains_key("WINE_FULLSCREEN_INTEGER_SCALING"));
        assert!(!env_reset.contains_key("WINE_FULLSCREEN_FSR"));
    }

    #[test]
    fn user_mangohud_zero_suppresses_mangohud_and_preload() {
        let profile = PerformanceProfile {
            fps_limit: FpsLimit::Fps30,
            overlay_level: OverlayLevel::Fps,
            ..Default::default()
        };
        let mut cmd = Command::new("game");
        cmd.env("MANGOHUD", "0");
        let fake_lib = vec![PathBuf::from("/usr/lib/mangohud/libMangoHud_opengl.so")];
        apply_profile_to_command_with(&mut cmd, &profile, &BTreeMap::new(), &fake_lib, None);
        let envs = cmd_env_map(&cmd);
        assert_eq!(envs.get("MANGOHUD").and_then(|v| v.as_deref()), Some("0"));
        assert!(!envs.contains_key("MANGOHUD_CONFIG"));
        assert!(!envs.contains_key("LD_PRELOAD"));
        assert_eq!(envs.get("AURORA_PERF_FPS_LIMIT").and_then(|v| v.as_deref()), Some("30"));
        assert_eq!(envs.get("DXVK_FRAME_RATE").and_then(|v| v.as_deref()), Some("30"));
        assert_eq!(envs.get("AURORA_PERF_OVERLAY").and_then(|v| v.as_deref()), Some("fps"));
    }

    #[test]
    fn s04_03_native_and_proton_export_env_all_five_overlay_levels_and_dxvk_fps() {
        // Pin the five display configurations independently of the production token tables.
        let levels = [
            (OverlayLevel::Off, None, "no_display"),
            (OverlayLevel::Fps, Some("fps"), "fps_only"),
            (
                OverlayLevel::HorizontalBar,
                Some("horizontal_bar"),
                "horizontal,frame_timing,cpu_stats,gpu_stats,battery,battery_watt",
            ),
            (
                OverlayLevel::Detailed,
                Some("detailed"),
                "cpu_stats,gpu_stats,cpu_temp,gpu_temp,ram,vram,frame_timing,battery,battery_watt",
            ),
            (
                OverlayLevel::Full,
                Some("full"),
                concat!(
                    "cpu_stats,gpu_stats,cpu_temp,gpu_temp,ram,vram,frame_timing,battery,battery_watt,",
                    "cpu_mhz,gpu_core_clock,swap,vulkan_driver",
                ),
            ),
        ];
        assert_eq!(OverlayLevel::ALL.len(), levels.len());
        for (idx, (level, marker, display_config)) in levels.into_iter().enumerate() {
            assert_eq!(OverlayLevel::ALL[idx], level);
            assert_eq!(level.as_u8(), idx as u8);
            assert_eq!(OverlayLevel::from_u8(idx as u8), level);

            for (program, user_dxvk) in [("native-game", None), ("proton", None), ("proton", Some("45"))] {
                let context = format!("{program}, level {idx}, user DXVK cap {user_dxvk:?}");
                let profile = PerformanceProfile {
                    fps_limit: FpsLimit::Fps60,
                    overlay_level: level,
                    ..Default::default()
                };
                let inherited = user_dxvk.map_or_else(BTreeMap::new, |cap| {
                    BTreeMap::from([("DXVK_FRAME_RATE".to_owned(), cap.to_owned())])
                });
                let mut cmd = Command::new(program);
                cmd.env("AURORA_PERF_OVERLAY", "stale");
                let injected = apply_profile_to_command_recording_limit(
                    &mut cmd, &profile, &inherited, &[], None, |_| false,
                );
                let child = effective_command_env(&cmd, &inherited);
                let value = |key: &str| child.get(key).map(String::as_str);
                let expected_config = if user_dxvk.is_some() {
                    display_config.to_owned()
                } else {
                    format!("{display_config},fps_limit=60")
                };
                assert_eq!(value("AURORA_PERF_OVERLAY"), marker, "{context}");
                assert_eq!(value("AURORA_PERF_FPS_LIMIT"), Some("60"), "{context}");
                assert_eq!(value("DXVK_FRAME_RATE"), user_dxvk.or(Some("60")), "{context}");
                assert_eq!(value("MANGOHUD"), Some("1"), "{context}");
                assert_eq!(value("MANGOHUD_CONFIG"), Some(expected_config.as_str()), "{context}");
                let expected_injection = user_dxvk.is_none().then_some(60);
                assert_eq!((injected.dxvk, injected.mangohud), (expected_injection, expected_injection), "{context}");
            }
        }
        assert_eq!(OverlayLevel::from_u8(99), OverlayLevel::Full);

        // Native Linux launch: FPS cap + Level 2 HorizontalBar merges user MangoHud tokens cleanly.
        let native_profile = PerformanceProfile {
            fps_limit: FpsLimit::Fps60,
            overlay_level: OverlayLevel::HorizontalBar,
            ..Default::default()
        };
        let mut native_base = BTreeMap::new();
        native_base.insert("MANGOHUD_CONFIG".into(), "position=top-left,fps_only,font_size=22".into());
        let native_overrides = export_env(&native_profile, &native_base);
        assert_eq!(native_overrides.get("AURORA_PERF_FPS_LIMIT").map(String::as_str), Some("60"));
        assert_eq!(native_overrides.get("AURORA_PERF_OVERLAY").map(String::as_str), Some("horizontal_bar"));
        assert_eq!(native_overrides.get("DXVK_FRAME_RATE").map(String::as_str), Some("60"));
        assert_eq!(native_overrides.get("MANGOHUD").map(String::as_str), Some("1"));
        let mh_cfg = native_overrides.get("MANGOHUD_CONFIG").unwrap();
        assert!(mh_cfg.contains("position=top-left"), "{mh_cfg}");
        assert!(mh_cfg.contains("font_size=22"), "{mh_cfg}");
        assert!(mh_cfg.contains("horizontal"), "{mh_cfg}");
        assert!(mh_cfg.contains("fps_limit=60"), "{mh_cfg}");
        assert!(!mh_cfg.contains("fps_only"), "{mh_cfg}");
        assert!(!mh_cfg.contains("no_display"), "{mh_cfg}");

        // Proton launch: explicit user DXVK_FRAME_RATE is preserved, Level 4 Full exports full tokens,
        // and Auto-HDR / LSFG-VK / Vela / NPU keys stay strictly untouched.
        let proton_profile = PerformanceProfile {
            fps_limit: FpsLimit::Fps40,
            refresh_target: RefreshTarget::Hz120,
            allow_tearing: true,
            overlay_level: OverlayLevel::Full,
            scaling_filter: ScalingFilter::Fsr,
            sharpness: 3,
            ..PerformanceProfile::default()
        };
        let mut proton_base = BTreeMap::new();
        proton_base.insert("DXVK_FRAME_RATE".into(), "45".into());
        proton_base.insert("DXVK_HDR".into(), "1".into());
        proton_base.insert("PROTON_ENABLE_HDR".into(), "1".into());
        proton_base.insert("ENABLE_LSFG_VK".into(), "1".into());
        proton_base.insert("VELA_MODE".into(), "balanced".into());
        proton_base.insert("ARMADA_PROFILE".into(), "performance".into());
        proton_base.insert("VELA_NPU_POWER".into(), "readonly".into());

        let mut proton_cmd = Command::new("proton");
        apply_profile_to_command_with(&mut proton_cmd, &proton_profile, &proton_base, &[], None);
        let proton_envs = cmd_env_map(&proton_cmd);
        assert_eq!(proton_envs.get("AURORA_PERF_FPS_LIMIT").and_then(|v| v.as_deref()), Some("40"));
        assert_eq!(proton_envs.get("AURORA_PERF_OVERLAY").and_then(|v| v.as_deref()), Some("full"));
        // Keep the user's cap in the effective child env; Aurora's marker is only intent.
        assert!(!proton_envs.contains_key("DXVK_FRAME_RATE"));
        let proton_child = effective_command_env(&proton_cmd, &proton_base);
        assert_eq!(proton_child.get("DXVK_FRAME_RATE").map(String::as_str), Some("45"));
        // Framegen active suppresses conflicting tearing/FSR env keys.
        assert!(!proton_envs.contains_key("MESA_VK_WSI_PRESENT_MODE"));
        assert!(!proton_envs.contains_key("WINE_FULLSCREEN_FSR"));
        assert!(!proton_envs.contains_key("WINE_FULLSCREEN_FSR_STRENGTH"));
        // Protected keys never mutated.
        for key in ["DXVK_HDR", "PROTON_ENABLE_HDR", "ENABLE_LSFG_VK", "VELA_MODE", "ARMADA_PROFILE", "VELA_NPU_POWER"] {
            assert!(!proton_envs.contains_key(key), "must not mutate protected key {key}");
        }
        let full_mh = proton_envs.get("MANGOHUD_CONFIG").and_then(|v| v.as_deref()).unwrap();
        let fields: Vec<_> = full_mh.split(',').collect();
        assert!(fields.contains(&"cpu_stats") && fields.contains(&"vulkan_driver"), "{full_mh}");
        assert!(
            !fields.iter().any(|field| field.starts_with("fps_limit=")),
            "an explicit DXVK cap must not be stacked with a MangoHud cap: {full_mh}",
        );
    }

    #[test]
    fn overlay_level_serde_backward_compat_and_all_five_levels() {
        for (json, expected) in [
            ("\"off\"", OverlayLevel::Off),
            ("\"0\"", OverlayLevel::Off),
            ("\"fps\"", OverlayLevel::Fps),
            ("\"1\"", OverlayLevel::Fps),
            ("\"fps_only\"", OverlayLevel::Fps),
            ("\"horizontal_bar\"", OverlayLevel::HorizontalBar),
            ("\"2\"", OverlayLevel::HorizontalBar),
            ("\"detailed\"", OverlayLevel::Detailed),
            ("\"3\"", OverlayLevel::Detailed),
            ("\"full\"", OverlayLevel::Full),
            ("\"4\"", OverlayLevel::Full),
        ] {
            let parsed: OverlayLevel = serde_json::from_str(json).expect(json);
            assert_eq!(parsed, expected, "json={json}");
        }
    }

    #[test]
    fn m29yz_framegen_disable_flags_and_invalid_multiplier_restore_profile_export_and_clear_conflicts() {
        let profile = PerformanceProfile {
            fps_limit: FpsLimit::Fps60, allow_tearing: true,
            scaling_filter: ScalingFilter::Fsr, sharpness: 3,
            scaling_mode: ScalingMode::Integer, half_rate_shading: true,
            ..Default::default()
        };
        let assert_restored = |env: &BTreeMap<String, String>| {
            for (key, value) in [("MESA_VK_WSI_PRESENT_MODE", "immediate"),
                ("WINE_FULLSCREEN_FSR", "1"), ("WINE_FULLSCREEN_FSR_STRENGTH", "2"),
                (SCALING_MODE_HINT, "integer"), (HALF_RATE_HINT, "1")] {
                assert_eq!(env.get(key).map(String::as_str), Some(value), "{key}");
            }
        };
        for pairs in [
            vec![("ENABLE_LSFG_VK", "1"), ("DISABLE_LSFG_VK", "TrUe")],
            vec![("ENABLE_LSFG_VK", "1"), ("LSFG_MULTIPLIER", "1")],
            vec![("ENABLE_LSFG", "1"), ("ENABLE_LSFG_VK", "OFF")],
            vec![("ENABLE_VELA", "1"), ("DISABLE_VELA", "YES")],
            vec![("ENABLE_VELA", "1"), ("VELA_ENABLED", "false")],
            vec![("LSFG_MULTIPLIER", "abc")], vec![("LSFG_MULTIPLIER", "-2")],
            vec![("LSFG_MULTIPLIER", "0")],
            vec![("DISABLE_LSFG_SGSR", "TRUE")],
            vec![("VELA_NPUSR", "1"), ("VELA_NPUFG", "0")],
        ] {
            let base: BTreeMap<String, String> = pairs.iter()
                .map(|(k,v)| (k.to_string(), v.to_string())).collect();
            let raw = format!("{} %command%", pairs.iter().map(|(k,v)| format!("{k}={v}"))
                .collect::<Vec<_>>().join(" "));
            assert_restored(&export_env(&profile, &base));
            assert_eq!(scaling_launch_route_for_options(ScalingFilter::Fsr, Some(&raw)),
                ScalingLaunchRoute::FsrRequest, "{raw}");
            assert!(evaluate_plugin_overlaps(&PluginOverlapInput {
                launch_options: Some(&raw), env: Some(&base), profile, ..Default::default()
            }).is_empty(), "{raw}");
        }
        // Inherited positive plus per-game wrapper disable must be decided jointly.
        let inherited = BTreeMap::from([("ENABLE_LSFG_VK".to_owned(), "1".to_owned())]);
        for deny in ["DISABLE_LSFG_VK=1", "DISABLE_LSFG_VK=true", "LSFG_MULTIPLIER=1",
            "ENABLE_LSFG_VK=NO"] {
            let raw = format!("{deny} %command%");
            assert!(evaluate_plugin_overlaps(&PluginOverlapInput {
                launch_options: Some(&raw), env: Some(&inherited), profile, ..Default::default()
            }).is_empty());
            let mut cmd = Command::new("env");
            cmd.args([deny, "lsfg-vk", "/path/to/game"]);
            assert!(!command_has_framegen_wrapper(&cmd));
            apply_profile_to_command_with(&mut cmd, &profile, &inherited, &[], None);
            let assigned = cmd_env_map(&cmd).into_iter().filter_map(|(key, value)| value.map(|v| (key, v))).collect();
            assert_restored(&assigned);
        }
        let mut disabled = Command::new("lsfg-vk");
        disabled.env("DISABLE_LSFG_VK", "On");
        assert!(!command_has_framegen_wrapper(&disabled));
        apply_profile_to_command_with(&mut disabled, &profile, &inherited, &[], None);
        let assigned = cmd_env_map(&disabled).into_iter().filter_map(|(key, value)| value.map(|v| (key, v))).collect();
        assert_restored(&assigned);

        for raw in ["6", "8", "300"] {
            let env = BTreeMap::from([("LSFG_MULTIPLIER".to_owned(), raw.to_owned()),
                ("VELA_NPUSR".to_owned(), "1".to_owned())]);
            assert_eq!(detect_framegen_env(&env), (true, false));
            let exported = export_env(&profile, &env);
            assert!(!exported.contains_key("WINE_FULLSCREEN_FSR"));
            assert!(!exported.contains_key("MESA_VK_WSI_PRESENT_MODE"));
            assert!(!exported.contains_key("VELA_NPUSR"));
            assert_eq!(scaling_launch_route_for_options(ScalingFilter::Fsr,
                Some(&format!("LSFG_MULTIPLIER={raw} VELA_NPUSR=1 %command%"))),
                ScalingLaunchRoute::FrameGeneration);
        }
        for value in ["0", "FALSE", "no", "Off"] {
            for (key, expected) in [("DISABLE_LSFG_VK", (true, false)),
                ("DISABLE_LSFG_SGSR", (true, false)), ("DISABLE_VELA", (false, true))] {
                let env = BTreeMap::from([(key.to_owned(), value.to_owned())]);
                assert_eq!(detect_framegen_env(&env), expected);
            }
        }
        assert_eq!(detect_framegen_env(&BTreeMap::from([
            ("ENABLE_LSFG_VK".into(), "1".into()),
            ("DISABLE_LSFG_SGSR".into(), "true".into()),
        ])), (true, false));
        // A true second provider still warrants a warning, while its explicit
        // disable must prevent a false DualFrameGen warning.
        let notices = evaluate_plugin_overlaps(&PluginOverlapInput {
            env: Some(&inherited), launch_options: Some("ENABLE_VELA=1 %command%"),
            profile, ..Default::default()
        });
        assert!(notices.iter().any(|n| n.kind == PluginConflictKind::DualFrameGen
            && n.severity == PluginConflictSeverity::Warning));
        let notices = evaluate_plugin_overlaps(&PluginOverlapInput {
            env: Some(&inherited), launch_options: Some("ENABLE_VELA=1 DISABLE_VELA=TRUE %command%"),
            profile, ..Default::default()
        });
        assert!(notices.iter().all(|n| n.kind != PluginConflictKind::DualFrameGen));
        let integer = PerformanceProfile { scaling_filter: ScalingFilter::Integer, ..profile };
        let env = BTreeMap::from([("LSFG_MULTIPLIER".to_owned(), "0".to_owned())]);
        assert_eq!(export_env(&integer, &env).get("WINE_FULLSCREEN_INTEGER_SCALING").map(String::as_str), Some("1"));
    }

    #[test]
    fn a5_wrapper_binaries_and_inline_env_defer_tearing_and_wine_scaling() {
        let profile = PerformanceProfile {
            fps_limit: FpsLimit::Fps60,
            refresh_target: RefreshTarget::Hz120,
            allow_tearing: true,
            overlay_level: OverlayLevel::Fps,
            scaling_filter: ScalingFilter::Fsr,
            sharpness: 3,
            ..Default::default()
        };
        let mut base = BTreeMap::new();
        base.insert("DXVK_HDR".into(), "1".into());
        base.insert("ODIN_NPU_POWER_MODE".into(), "readonly".into());

        // 1. Direct wrapper binary as program (`vela-launch`, `/usr/bin/lsfg-vk`, `vela-run`, `vela`).
        for prog in ["vela-launch", "/usr/bin/vela-launch", "vela-run", "vela", "lsfg-vk", "/usr/local/bin/lsfg-vk"] {
            let mut cmd = Command::new(prog);
            cmd.arg("/path/to/game");
            assert!(command_has_framegen_wrapper(&cmd), "expected wrapper detection for {prog}");
            apply_profile_to_command_with(&mut cmd, &profile, &base, &[], None);
            let envs = cmd_env_map(&cmd);
            assert!(!envs.contains_key("MESA_VK_WSI_PRESENT_MODE"), "{prog} must defer tearing");
            assert!(!envs.contains_key("WINE_FULLSCREEN_FSR"), "{prog} must defer WINE_FULLSCREEN_FSR");
            assert!(
                !envs.contains_key("WINE_FULLSCREEN_FSR_STRENGTH"),
                "{prog} must defer WINE_FULLSCREEN_FSR_STRENGTH"
            );
            assert!(
                !envs.contains_key("WINE_FULLSCREEN_INTEGER_SCALING"),
                "{prog} must defer WINE_FULLSCREEN_INTEGER_SCALING"
            );
            assert!(!envs.contains_key("DXVK_HDR"));
            assert!(!envs.contains_key("ODIN_NPU_POWER_MODE"));
        }

        // 2. Inline `env ENABLE_LSFG_VK=1` / `env ENABLE_VELA=1` in Command args.
        for assign in ["ENABLE_LSFG_VK=1", "ENABLE_VELA=1"] {
            let mut cmd = Command::new("env");
            cmd.args([assign, "/path/to/game"]);
            assert!(command_has_framegen_wrapper(&cmd), "expected inline env detection for {assign}");
            apply_profile_to_command_with(&mut cmd, &profile, &base, &[], None);
            let envs = cmd_env_map(&cmd);
            assert!(!envs.contains_key("MESA_VK_WSI_PRESENT_MODE"), "{assign} must defer tearing");
            assert!(!envs.contains_key("WINE_FULLSCREEN_FSR"), "{assign} must defer FSR");
        }

        // 3. Ordinary game command without framegen wrapper still emits tearing + FSR.
        let mut plain = Command::new("/usr/bin/game");
        plain.arg("--fullscreen");
        assert!(!command_has_framegen_wrapper(&plain));
        apply_profile_to_command_with(&mut plain, &profile, &base, &[], None);
        let plain_envs = cmd_env_map(&plain);
        assert_eq!(plain_envs.get("MESA_VK_WSI_PRESENT_MODE").and_then(|v| v.as_deref()), Some("immediate"));
        assert_eq!(plain_envs.get("WINE_FULLSCREEN_FSR").and_then(|v| v.as_deref()), Some("1"));
        assert_eq!(plain_envs.get("WINE_FULLSCREEN_FSR_STRENGTH").and_then(|v| v.as_deref()), Some("2"));
    }

    #[test]
    fn w24_scaling_launch_matrix_uses_only_distinct_supported_requests() {
        for filter in ScalingFilter::ALL {
            for sharpness in 0..=MAX_SHARPNESS {
                let profile = PerformanceProfile { scaling_filter: filter, sharpness, ..Default::default() };
                let plain = build_runtime_env(&profile, &BTreeMap::new());
                assert_eq!(plain.get("WINE_FULLSCREEN_INTEGER_SCALING").map(String::as_str),
                    (filter == ScalingFilter::Integer).then_some("1"));
                assert_eq!(plain.get("WINE_FULLSCREEN_FSR").map(String::as_str),
                    (filter == ScalingFilter::Fsr).then_some("1"));
                let expected = (filter == ScalingFilter::Fsr && sharpness > 0)
                    .then(|| (MAX_SHARPNESS - sharpness).to_string());
                assert_eq!(plain.get("WINE_FULLSCREEN_FSR_STRENGTH"), expected.as_ref());
                if filter == ScalingFilter::Nearest {
                    assert_eq!(plain.get("AURORA_PERF_SCALING_FILTER").map(String::as_str), Some("nearest"));
                }
                for key in WINE_SCALING_KEYS {
                    for value in ["0", "1", "5", "custom"] {
                        let base = BTreeMap::from([(key.to_owned(), value.to_owned())]);
                        let overrides = build_runtime_env(&profile, &base);
                        assert!(WINE_SCALING_KEYS.iter().all(|k| !overrides.contains_key(*k)));
                        assert_eq!(merge_runtime_env(&profile, &base).get(key), base.get(key));
                    }
                }
                for external in [BTreeMap::from([("ENABLE_LSFG_VK".to_owned(), "1".to_owned())]),
                    BTreeMap::from([("ENABLE_VELA".to_owned(), "1".to_owned())])] {
                    let overrides = build_runtime_env(&profile, &external);
                    assert!(WINE_SCALING_KEYS.iter().all(|k| !overrides.contains_key(*k)));
                    for key in external.keys() { assert_eq!(merge_runtime_env(&profile, &external).get(key), external.get(key)); }
                }
            }
        }
    }

    #[test]
    fn w24_scaler_command_assignments_removals_and_wrapper_operands_are_not_overwritten() {
        for filter in [ScalingFilter::Nearest, ScalingFilter::Integer, ScalingFilter::Fsr] {
            let profile = PerformanceProfile { scaling_filter: filter, sharpness: 5, ..Default::default() };
            for key in WINE_SCALING_KEYS {
                let mut explicit = Command::new("not-run");
                explicit.env(key, "0");
                apply_profile_to_command_with(&mut explicit, &profile, &BTreeMap::new(), &[], None);
                let env = cmd_env_map(&explicit);
                assert_eq!(env.get(key).and_then(|v| v.as_deref()), Some("0"));
                assert!(WINE_SCALING_KEYS.iter().filter(|k| **k != key).all(|k| !env.contains_key(*k)));
                let mut unset = Command::new("not-run");
                unset.env_remove(key);
                apply_profile_to_command_with(&mut unset, &profile, &BTreeMap::new(), &[], None);
                assert_eq!(cmd_env_map(&unset).get(key), Some(&None));
                assert!(WINE_SCALING_KEYS.iter().filter(|k| **k != key).all(|k| !cmd_env_map(&unset).contains_key(*k)));
                let mut wrapper = Command::new("systemd-run");
                wrapper.args(["--scope", "--", "env", "-u", key, "not-run"]);
                apply_profile_to_command_with(&mut wrapper, &profile, &BTreeMap::new(), &[], None);
                assert!(WINE_SCALING_KEYS.iter().all(|k| !cmd_env_map(&wrapper).contains_key(*k)));
                let mut assignment = Command::new("env");
                assignment.arg(format!("{key}=0")).arg("not-run");
                apply_profile_to_command_with(&mut assignment, &profile, &BTreeMap::new(), &[], None);
                assert!(WINE_SCALING_KEYS.iter().all(|k| !cmd_env_map(&assignment).contains_key(*k)));
            }
        }
        let mut arg = Command::new("not-run");
        arg.arg("WINE_FULLSCREEN_FSR=ordinary-game-argument");
        let profile = PerformanceProfile { scaling_filter: ScalingFilter::Fsr, sharpness: 5, ..Default::default() };
        apply_profile_to_command_with(&mut arg, &profile, &BTreeMap::new(), &[], None);
        assert_eq!(cmd_env_map(&arg)["WINE_FULLSCREEN_FSR"].as_deref(), Some("1"));
        assert_eq!(cmd_env_map(&arg)["WINE_FULLSCREEN_FSR_STRENGTH"].as_deref(), Some("0"));
    }

    #[test]
    fn w24_scaling_launch_options_projection_respects_ownership_without_claiming_readback() {
        use ScalingLaunchRoute::*;
        assert_eq!(scaling_launch_route_for_options(ScalingFilter::Nearest, None), NearestUnavailable);
        assert_eq!(scaling_launch_route_for_options(ScalingFilter::Integer, None), IntegerRequest);
        assert_eq!(scaling_launch_route_for_options(ScalingFilter::Fsr, None), FsrRequest);
        for raw in ["WINE_FULLSCREEN_FSR=0 %command%", "env -u WINE_FULLSCREEN_INTEGER_SCALING %command%",
            "WINE_FULLSCREEN_FSR_STRENGTH=5 %command%"] {
            assert_eq!(scaling_launch_route_for_options(ScalingFilter::Fsr, Some(raw)), ExternalScaler);
        }
        assert_eq!(scaling_launch_route_for_options(ScalingFilter::Fsr, Some("lsfg-vk %command%")), FrameGeneration);
        assert_eq!(scaling_launch_route_for_options(ScalingFilter::Fsr, Some("%command% WINE_FULLSCREEN_FSR=0")), FsrRequest);
    }

    #[test]
    fn p10_08_conflict_detector_covers_all_five_read_only_rules() {
        let plugins = vec![
            "LSFG-VK + SGSR".to_owned(),
            "Vela".to_owned(),
            "Armada Control".to_owned(),
            "Odin3 NPU Power".to_owned(),
        ];
        let profile = PerformanceProfile {
            fps_limit: FpsLimit::Fps60,
            refresh_target: RefreshTarget::Hz120,
            allow_tearing: true,
            overlay_level: OverlayLevel::Fps,
            scaling_filter: ScalingFilter::Fsr,
            sharpness: 2,
            ..Default::default()
        };
        let notices = evaluate_plugin_overlaps(&PluginOverlapInput {
            active_plugins: &plugins,
            launch_options: Some("MANGOHUD=0 vela-launch %command%"),
            env: None,
            profile,
            armada_tweaks_active: true,
        });
        let kinds: Vec<PluginConflictKind> = notices.iter().map(|n| n.kind).collect();
        assert_eq!(
            kinds,
            vec![
                PluginConflictKind::DualFrameGen,
                PluginConflictKind::FrameGenVsAuroraPerf,
                PluginConflictKind::PowerProfileOverlap,
                PluginConflictKind::MangoHudContradiction,
                PluginConflictKind::NpuReadOnlyInvariant,
            ]
        );
        assert_eq!(notices[0].plugins, vec!["LSFG-VK + SGSR", "Vela"]);
        assert_eq!(notices[1].plugins, vec!["LSFG-VK + SGSR", "Vela"]);
        assert_eq!(notices[2].plugins, vec!["Armada Control"]);
        assert!(notices[2].armada_tweaks_active);
        assert_eq!(notices[4].severity, PluginConflictSeverity::Info);
        assert_eq!(notices[4].plugins, vec!["Odin3 NPU Power"]);

        // Restoring Aurora profile to default clears FrameGenVsAuroraPerf, PowerProfileOverlap,
        // and MangoHudContradiction, while keeping DualFrameGen + NpuReadOnlyInvariant.
        let default_notices = evaluate_plugin_overlaps(&PluginOverlapInput {
            active_plugins: &plugins,
            launch_options: Some("MANGOHUD=0 %command%"),
            env: None,
            profile: PerformanceProfile::default(),
            armada_tweaks_active: true,
        });
        let default_kinds: Vec<PluginConflictKind> = default_notices.iter().map(|n| n.kind).collect();
        assert_eq!(
            default_kinds,
            vec![
                PluginConflictKind::DualFrameGen,
                PluginConflictKind::NpuReadOnlyInvariant,
            ]
        );

        // Odin3 NPU Power alone never false-positives as Vela.
        let npu_only = vec!["Odin3 NPU Power".to_owned()];
        let npu_notices = evaluate_plugin_overlaps(&PluginOverlapInput {
            active_plugins: &npu_only,
            launch_options: None,
            env: None,
            profile,
            armada_tweaks_active: false,
        });
        assert_eq!(npu_notices.len(), 1);
        assert_eq!(npu_notices[0].kind, PluginConflictKind::NpuReadOnlyInvariant);
    }

    #[test]
    fn w32_framegen_overlap_keeps_plugin_names_and_launch_requests_distinct() {
        use PluginConflictKind::{DualFrameGen, FrameGenVsAuroraPerf};
        use PluginConflictSeverity::{Info, Warning};

        let names = ["LSFG-VK + SGSR".into(), "Vela".into()];
        let profile = PerformanceProfile { fps_limit: FpsLimit::Fps60, ..Default::default() };
        let env = BTreeMap::from([("ENABLE_LSFG_VK".to_owned(), "1".to_owned())]);
        let mut input = PluginOverlapInput { profile, ..Default::default() };

        // Cold and loaded caches supply names only; neither proves a request.
        for names in [&names[..1], &names[..]] {
            input.active_plugins = names;
            let notices = evaluate_plugin_overlaps(&input);
            assert_eq!(notices.len(), names.len());
            assert!(notices.iter().all(|notice| notice.severity == Info));
            assert_eq!(notices.last().unwrap().kind, FrameGenVsAuroraPerf);
        }
        input.active_plugins = &[];
        assert!(evaluate_plugin_overlaps(&input).is_empty());
        input.launch_options = Some("ENABLE_LSFG_VK=1 %command%");
        assert_eq!(evaluate_plugin_overlaps(&input)[0].severity, Warning);
        input.active_plugins = &names;
        // The second name alone is not a second request.
        let pair = evaluate_plugin_overlaps(&input);
        assert_eq!((pair[0].kind, pair[0].severity), (DualFrameGen, Info));
        assert_eq!((pair[1].kind, pair[1].severity), (FrameGenVsAuroraPerf, Warning));
        input.launch_options = None;
        input.active_plugins = &[];
        input.env = Some(&env);
        let configured = evaluate_plugin_overlaps(&input);
        assert_eq!(configured.len(), 1);
        assert_eq!((configured[0].kind, configured[0].severity), (FrameGenVsAuroraPerf, Warning));
    }

    #[test]
    fn hardware_profile_legacy_defaults_and_bounds() {
        let mut p: PerformanceProfile = serde_json::from_str("{}").unwrap();
        assert_eq!((p.manual_gpu_clock_mhz, p.cpu_lavd), (None, None));
        p.manual_gpu_clock_mhz = Some(1101); p.sanitize();
        assert_eq!(p.manual_gpu_clock_mhz, Some(1101)); // preserve old candidate; runtime authority decides
        p.manual_gpu_clock_mhz = Some(0); p.sanitize();
        assert_eq!(p.manual_gpu_clock_mhz, None);
        p.manual_gpu_clock_mhz = Some(1150); p.cpu_lavd = Some(true);
        assert_eq!(serde_json::from_str::<PerformanceProfile>(&serde_json::to_string(&p).unwrap()).unwrap(), p);
    }

    #[test]
    fn power_profile_preset_and_scaling_mode_round_trip_per_game() {
        let mut store = ProfileStore::default();
        store.global.armada_power_profile = Some(PowerProfilePreset::Balanced);
        assert!(store.set_per_game_enabled(70300, true));
        assert!(store.update_active(Some(70300), |p| {
            p.armada_power_profile = Some(PowerProfilePreset::Eco);
            p.scaling_mode = ScalingMode::Integer;
            p.half_rate_shading = true;
        }));
        let json = serde_json::to_string(&store).expect("serialize ProfileStore");
        let loaded: ProfileStore = serde_json::from_str(&json).expect("deserialize ProfileStore");
        assert_eq!(
            loaded.active_profile(Some(70300)).armada_power_profile,
            Some(PowerProfilePreset::Eco)
        );
        assert_eq!(
            loaded.active_profile(None).armada_power_profile,
            Some(PowerProfilePreset::Balanced)
        );
        assert_eq!(
            loaded.active_profile(Some(70300)).scaling_mode,
            ScalingMode::Integer
        );
        assert!(loaded.active_profile(Some(70300)).half_rate_shading);

        let env = build_runtime_env(&loaded.active_profile(Some(70300)), &BTreeMap::new());
        assert_eq!(env.get("AURORA_PERF_SCALING_MODE").map(String::as_str), Some("integer"));
        assert_eq!(env.get("AURORA_PERF_HALF_RATE_SHADING").map(String::as_str), Some("1"));
        assert!(!env.keys().any(|k| is_protected_env_key(k)));
    }
}

#[cfg(test)]
#[test]
fn w12_off_cap_round_trip_is_scope_local() {
    let mut s = ProfileStore::default();
    s.update_active(None, |p| p.fps_limit = FpsLimit::Fps60);
    s.update_active(None, |p| p.fps_limit = FpsLimit::Off);
    s.set_per_game_enabled(11, true);
    s.update_active(Some(11), |p| p.fps_limit = FpsLimit::Fps30);
    s.update_active(Some(11), |p| p.fps_limit = FpsLimit::Off);
    s.set_per_game_enabled(22, true);
    s.update_active(Some(22), |p| p.fps_limit = FpsLimit::Fps90);
    s.update_active(Some(22), |p| p.fps_limit = FpsLimit::Off);
    let mut s: ProfileStore = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
    s.sanitize();
    assert_eq!(s.remembered_fps(None), Some(FpsLimit::Fps60));
    assert_eq!(s.remembered_fps(Some(11)), Some(FpsLimit::Fps30));
    assert_eq!(s.remembered_fps(Some(22)), Some(FpsLimit::Fps90));
    assert_eq!(s.active_profile(Some(11)), PerformanceProfile::default());
    assert!(s.active_can_reset(Some(11)), "Off still has a resettable remembered cap");
    let before = s.clone();
    assert!(s.reset_active(Some(11)));
    assert_eq!(before.changed_scopes(&s), vec![ProfileScope::PerGame(11)]);
    let mut saved: ProfileStore = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
    saved.sanitize();
    assert!(!saved.active_can_reset(Some(11)));
    assert_eq!(saved.remembered_fps(Some(11)), None);
    assert_eq!(saved.remembered_fps(None), Some(FpsLimit::Fps60));
    assert_eq!(saved.remembered_fps(Some(22)), Some(FpsLimit::Fps90));
}

#[cfg(test)]
#[test]
fn w52_new_disabled_game_inherits_the_resume_cap_once() {
    let mut store = ProfileStore::default();
    let game = Some(42);
    assert!(store.update_active(None, |p| p.fps_limit = FpsLimit::Fps40));
    assert!(store.update_active(None, |p| p.fps_limit = FpsLimit::Off));
    assert!(store.set_per_game_enabled(42, true));
    assert_eq!(store.active_profile(game).fps_limit, FpsLimit::Off);
    assert_eq!(store.remembered_fps(game), Some(FpsLimit::Fps40));

    // Simulate leaving the game profile, changing the global cap, and
    // reopening from a serialized snapshot. No disk, renderer or device.
    assert!(store.set_per_game_enabled(42, false));
    assert!(store.update_active(game, |p| p.fps_limit = FpsLimit::Fps120));
    assert!(store.update_active(game, |p| p.fps_limit = FpsLimit::Off));
    let mut reopened: ProfileStore = serde_json::from_slice(&serde_json::to_vec(&store).unwrap()).unwrap();
    reopened.sanitize();
    assert!(reopened.set_per_game_enabled(42, true));
    let game_resume = reopened.remembered_fps(game).unwrap();
    assert_eq!(game_resume, FpsLimit::Fps40);
    assert!(reopened.update_active(game, |p| p.fps_limit = game_resume));
    assert_eq!(reopened.active_profile(game).fps_limit, FpsLimit::Fps40);
    assert_eq!(reopened.active_profile(None).fps_limit, FpsLimit::Off);
    assert_eq!(reopened.remembered_fps(None), Some(FpsLimit::Fps120));
    // Explicitly resetting the independent game still forgets its cap.
    assert!(reopened.reset_active(game));
    assert_eq!(reopened.remembered_fps(game), None);
    assert_eq!(reopened.remembered_fps(None), Some(FpsLimit::Fps120));
}

#[cfg(test)]
#[test]
fn m45g_dormant_off_profile_survives_global_edits_and_late_save_receipt() {
    use FpsLimit::{Fps24, Fps120, Off};
    use ProfilePersistenceStatus::{Pending, Verified};

    let id = 42;
    let app = Some(id);
    let mut store = ProfileStore::default();
    assert!(store.set_per_game_enabled(id, true));
    assert!(store.update_active(app, |p| {
        p.fps_limit = Fps120;
        p.refresh_target = RefreshTarget::Hz120;
        p.scaling_mode = ScalingMode::Integer;
        p.overlay_level = OverlayLevel::Detailed;
    }));
    assert!(store.update_active(app, |p| p.fps_limit = Off));
    let game = store.active_profile(app);
    assert_eq!(
        (game.fps_limit, game.scaling_mode, game.overlay_level),
        (Off, ScalingMode::Integer, OverlayLevel::Detailed)
    );
    assert_eq!(game.refresh_target, RefreshTarget::Hz120);
    let mut saves = ProfilePersistenceTracker::default();
    saves.load(&store, LoadStatus::Loaded, 10);

    assert!(store.set_per_game_enabled(id, false));
    saves.record_selection(11, &store, false);
    let dormant = store.clone();
    assert!(store.update_active(app, |p| {
        p.fps_limit = Fps24;
        p.refresh_target = RefreshTarget::Hz60;
        p.scaling_mode = ScalingMode::Fit;
        p.overlay_level = OverlayLevel::HorizontalBar;
    }));
    assert!(store.update_active(app, |p| p.fps_limit = Off));
    assert_eq!(dormant.changed_scopes(&store), [ProfileScope::Global]);
    saves.record_selection(12, &store, false);

    let mut reopened: ProfileStore =
        serde_json::from_slice(&serde_json::to_vec(&store).unwrap()).unwrap();
    reopened.sanitize();
    let global = reopened.active_profile(None);
    assert!(!reopened.is_per_game_enabled(app));
    assert_eq!(
        (global.fps_limit, global.scaling_mode, global.overlay_level),
        (Off, ScalingMode::Fit, OverlayLevel::HorizontalBar)
    );
    assert_eq!(global.refresh_target, RefreshTarget::Hz60);
    assert_eq!(reopened.active_profile(app), global);
    assert_eq!(reopened.remembered_fps(app), Some(Fps24));
    assert_eq!(reopened.launch_profile(app, None), global);
    let closed = reopened.clone();
    assert!(reopened.set_per_game_enabled(id, true));
    saves.record_selection(13, &reopened, false);

    // Both caps are Off. A verified save of the closed game and updated
    // global settings can certify Global, not the newly reopened override.
    assert!(saves.accept_verified(12, closed));
    assert_eq!(saves.status(&reopened, None), Verified);
    assert_eq!(saves.status(&reopened, app), Pending);
    assert!(!saves.accept_verified(11, dormant));
    assert_eq!(reopened.active_profile(app), game);
    assert_eq!(
        reopened.launch_profile(app, Some(ScalingMode::Stretch)),
        game
    );
    assert_eq!(reopened.remembered_fps(app), Some(Fps120));
    assert!(saves.accept_verified(13, reopened.clone()));
    assert_eq!(saves.status(&reopened, app), Verified);

    let resume = reopened.remembered_fps(app).unwrap();
    assert!(reopened.update_active(app, |p| p.fps_limit = resume));
    assert_eq!(reopened.launch_profile(app, None).fps_limit, Fps120);
    assert_eq!(reopened.active_profile(None), global);
    assert_eq!(reopened.remembered_fps(None), Some(Fps24));
}


#[cfg(test)]
#[test]
fn m54d_scoped_restore_waits_for_readback_with_app_and_shortcut_switches() {
    use FpsLimit::{Fps24, Fps30, Fps40, Fps45, Fps60, Fps90, Fps120, Off};
    use ProfilePersistenceStatus::{Pending, Verified};
    const A: AppId = 42;
    const B: AppId = 202;
    const SHORTCUT: AppId = 0x8000_002a;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join(PROFILES_FILENAME);

    let mut seed = ProfileStore::default();
    assert!(seed.update_active(None, |p| p.fps_limit = Fps90));
    assert!(seed.update_active(None, |p| p.fps_limit = Off));
    for (app, cap) in [(A, Fps40), (B, Fps30), (SHORTCUT, Fps60)] {
        assert!(seed.set_per_game_enabled(app, true));
        assert!(seed.update_active(Some(app), |p| p.fps_limit = cap));
    }
    assert!(seed.update_active(Some(SHORTCUT), |p| p.fps_limit = Off));
    let seed = save_to_path_verified(&path, &seed).unwrap();
    let (mut current, loaded) = open_for_edit(&path).unwrap();
    let mut editor = ProfilePersistenceTracker::default();
    editor.load(&current, loaded, 10);
    let global = seed.scope_snapshot(ProfileScope::Global);
    let original_shortcut = seed.scope_snapshot(ProfileScope::PerGame(SHORTCUT));

    assert!(current.update_active(Some(A), |p| p.fps_limit = Fps24));
    let write_a = editor.capture_save(&current, Some(A), 11);
    editor.record_selection(11, &current, false);
    assert_eq!(write_a.scopes(), [ProfileScope::PerGame(A)]);

    // Another editor updates B while A's save is waiting.
    let (mut other, status) = open_for_edit(&path).unwrap();
    let mut other_editor = ProfilePersistenceTracker::default();
    other_editor.load(&other, status, 0);
    assert!(other.update_active(Some(B), |p| p.fps_limit = Fps45));
    let write_b = other_editor.capture_save(&other, Some(B), 1);
    assert_eq!(write_b.scopes(), [ProfileScope::PerGame(B)]);
    let persisted_b = save_scoped_verified(&path, &write_b).unwrap();
    assert_eq!(persisted_b.active_profile(Some(B)).fps_limit, Fps45);
    let readback_a = save_scoped_verified(&path, &write_a).unwrap();

    // Stage a shortcut selection while the earlier readback is in transit.
    assert!(current.update_active(Some(SHORTCUT), |p| p.fps_limit = Fps120));
    let mut write_shortcut = editor.capture_save(&current, Some(SHORTCUT), 12);
    editor.record_selection(12, &current, false);
    assert!(editor.reconcile_verified(11, readback_a.clone(), &write_a.scopes(), &mut current));
    assert_eq!(current.active_profile(Some(B)).fps_limit, Fps45);
    assert_eq!(current.active_profile(Some(SHORTCUT)).fps_limit, Fps120);
    assert_eq!(editor.status(&current, Some(SHORTCUT)), Pending);
    assert_eq!(editor.status(&current, None), Verified);
    write_shortcut.follow_write(11, &readback_a, &write_a.scopes());
    let readback_shortcut = save_scoped_verified(&path, &write_shortcut).unwrap();

    // Returning to the exact prior selection includes the last finite cap.
    // Revision 12 reached disk but must not reselect itself in the editor.
    current.install_scope(ProfileScope::PerGame(SHORTCUT), original_shortcut);
    let mut restore = editor.capture_save(&current, Some(SHORTCUT), 13);
    editor.record_selection(13, &current, false);
    assert!(editor.reconcile_verified(12, readback_shortcut.clone(),
        &write_shortcut.scopes(), &mut current));
    assert_eq!(current.active_profile(Some(SHORTCUT)).fps_limit, Off);
    assert_eq!(current.remembered_fps(Some(SHORTCUT)), Some(Fps60));
    assert_eq!(editor.status(&current, Some(SHORTCUT)), Pending);
    assert_eq!(editor.status(&current, None), Verified);
    assert_eq!(editor.session_status(&current), Some(Pending));
    assert!(!current.scope_applies_live(ProfileScope::Global, Some(SHORTCUT)));
    assert!(!current.scope_applies_live(ProfileScope::PerGame(A), Some(SHORTCUT)));
    assert_eq!(current.scope_snapshot(ProfileScope::Global), global);

    restore.follow_write(12, &readback_shortcut, &write_shortcut.scopes());
    let restored = save_scoped_verified(&path, &restore).unwrap();
    assert!(editor.reconcile_verified(13, restored.clone(), &restore.scopes(), &mut current));
    assert_eq!(editor.session_status(&current), None);
    assert_eq!(editor.status(&current, Some(SHORTCUT)), Verified);
    assert_eq!(current.active_profile(Some(A)).fps_limit, Fps24);
    assert_eq!(current.active_profile(Some(B)).fps_limit, Fps45);
    assert_eq!(current.active_profile(None).fps_limit, Off);
    assert_eq!(current.remembered_fps(None), Some(Fps90));
    assert_eq!(current.scope_snapshot(ProfileScope::PerGame(SHORTCUT)), original_shortcut);
    assert_eq!(open_for_edit(&path).unwrap(), (current, LoadStatus::Loaded));
}

#[cfg(test)]
#[test]
fn m54d_coalesced_global_edit_rechecks_previous_inheriting_view() {
    use FpsLimit::{Fps30, Fps40, Fps60, Fps90};
    const A: AppId = 55;
    const SHORTCUT: AppId = 0x8000_0037;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join(PROFILES_FILENAME);
    let mut seed = ProfileStore::default();
    assert!(seed.update_active(None, |p| p.fps_limit = Fps60));
    let seed = save_to_path_verified(&path, &seed).unwrap();

    let mut editor = ProfilePersistenceTracker::default();
    let mut next = seed.clone();
    editor.load(&next, LoadStatus::Loaded, 0);
    assert!(next.update_active(Some(A), |p| p.fps_limit = Fps40));
    let first = editor.capture_save(&next, Some(A), 1);
    assert_eq!(first.scopes(), [ProfileScope::Global]);
    editor.record_selection(1, &next, false);
    assert!(next.update_active(Some(SHORTCUT), |p| p.fps_limit = Fps30));
    let coalesced = editor.capture_save(&next, Some(SHORTCUT), 2);
    editor.record_selection(2, &next, false);
    assert_eq!(coalesced.scopes(), [ProfileScope::Global]);

    // Only the earlier view forks its own profile; the current shortcut
    // still inherits Global. Both inputs contributed to the pending edit.
    let mut other = seed.clone();
    let mut other_editor = ProfilePersistenceTracker::default();
    other_editor.load(&other, LoadStatus::Loaded, 0);
    assert!(other.set_per_game_enabled(A, true));
    assert!(other.update_active(Some(A), |p| p.fps_limit = Fps90));
    let fork = other_editor.capture_save(&other, Some(A), 1);
    let disk = save_scoped_verified(&path, &fork).unwrap();
    assert!(disk.is_per_game_enabled(Some(A)));
    assert!(!disk.is_per_game_enabled(Some(SHORTCUT)));
    let bytes = std::fs::read(&path).unwrap();

    let err = save_scoped_verified(&path, &coalesced)
        .expect_err("coalesced write lost a prior inheriting view");
    assert!(is_profile_edit_conflict(&err));
    assert!(editor.accept_failure(2, err.kind()));
    assert_eq!(editor.status(&next, None), ProfilePersistenceStatus::Failed);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(open_for_edit(&path).unwrap(), (disk.clone(), LoadStatus::Loaded));

    // A fresh, explicit Home edit may change Global, never A's reviewed fork.
    editor.load(&disk, LoadStatus::Loaded, 2);
    let mut reviewed = disk.clone();
    assert!(reviewed.update_active(None, |p| p.fps_limit = Fps30));
    let reviewed_save = editor.capture_save(&reviewed, None, 3);
    let result = save_scoped_verified(&path, &reviewed_save).unwrap();
    assert_eq!(result.active_profile(Some(A)).fps_limit, Fps90);
    assert_eq!(result.active_profile(Some(SHORTCUT)).fps_limit, Fps30);
    assert_eq!(result.active_profile(None).fps_limit, Fps30);
}
