//! Steam Game Mode per-game performance profile store & QAM binding for Odin 3 (120 Hz DSI-1).
//!
//! Design invariants:
//! - Coupled refresh rate and frame rate limit: Odin 3 DSI-1 supports 40, 45, 60, 90, and 120 Hz.
//!   Any numeric FPS cap is clamped to `<= refresh_hz` and snapped to a clean divisor of the
//!   active refresh rate so frame pacing remains judder-free.
//! - Strict global vs. per-game isolation: toggling "使用逐游戏配置文件" (use per-game profile)
//!   snapshots the global profile into the game's AppID slot without mutating `global` or any
//!   other game. Switching games or returning to the launcher (`None` / `AppId 0`) resolves the
//!   exact active profile with zero cross-game leakage.
//! - Isolated JSON persistence: stored exclusively at `<aurora_config_dir>/perf_profiles.json`
//!   via atomic unique-temp + `sync_all` + `rename`. Never touches Steam VDFs, never follows
//!   symlinks, and gracefully falls back to defaults on corrupt or truncated files.
//! - Advisory TDP & non-destructive launch env: `tdp_limit_watts` (4..=25 W) is strictly
//!   advisory/display unless authorized and never writes to `/run/vela-npu/power/` or any sysfs
//!   power knob. `build_launch_env_overrides` preserves all existing user launch environment
//!   variables non-destructively.

#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// File name stored inside Aurora's isolated config directory.
pub const PERF_PROFILES_FILENAME: &str = "perf_profiles.json";

/// Current on-disk JSON schema version.
pub const SCHEMA_VERSION: u32 = 1;

/// Supported refresh rates (Hz) for the Odin 3 120 Hz DSI-1 panel.
pub const SUPPORTED_REFRESH_RATES: [u32; 5] = [40, 45, 60, 90, 120];

/// Default refresh rate (Hz) for Odin 3 DSI-1.
pub const DEFAULT_REFRESH_HZ: u32 = 120;

/// Maximum SteamOS-style performance overlay level (`0..=4`).
pub const PERF_OVERLAY_MAX: u8 = 4;

/// Maximum FSR sharpness level (`0..=5`).
pub const FSR_SHARPNESS_MAX: u8 = 5;

/// Default FSR sharpness level (`0..=5`).
pub const DEFAULT_FSR_SHARPNESS: u8 = 2;

/// Minimum advisory TDP limit in watts (`4..=25`).
pub const TDP_MIN_WATTS: u8 = 4;

/// Maximum advisory TDP limit in watts (`4..=25`).
pub const TDP_MAX_WATTS: u8 = 25;

/// Upper bound on profile JSON file size (2 MiB) to guard against corrupt/oversized reads.
const MAX_PROFILE_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Frame rate limit setting coupled to the panel refresh rate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameRateLimit {
    /// Uncapped (no explicit frame rate limit).
    #[default]
    Off,
    /// Fixed FPS cap that cleanly divides (and never exceeds) the coupled refresh rate.
    Fps(u32),
}

impl fmt::Display for FrameRateLimit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Off => f.write_str("Off"),
            Self::Fps(fps) => write!(f, "{fps} FPS"),
        }
    }
}

/// Coupled panel refresh rate (Hz) and frame rate limit for Odin 3 120 Hz DSI-1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RefreshFrameLimit {
    /// Panel refresh rate in Hz (`40 | 45 | 60 | 90 | 120`).
    #[serde(default = "default_refresh_hz")]
    pub refresh_hz: u32,
    /// Frame rate cap coupled to `refresh_hz`.
    #[serde(default)]
    pub frame_limit: FrameRateLimit,
}

fn default_refresh_hz() -> u32 {
    DEFAULT_REFRESH_HZ
}

impl Default for RefreshFrameLimit {
    fn default() -> Self {
        Self {
            refresh_hz: DEFAULT_REFRESH_HZ,
            frame_limit: FrameRateLimit::Off,
        }
    }
}

impl RefreshFrameLimit {
    /// Construct a coupled refresh/frame-limit pair, clamping both fields to valid Odin 3 values.
    pub fn new(refresh_hz: u32, frame_limit: FrameRateLimit) -> Self {
        let mut pair = Self {
            refresh_hz,
            frame_limit,
        };
        pair.normalize();
        pair
    }

    /// Snap any arbitrary refresh rate (Hz) to the nearest supported Odin 3 DSI-1 rate.
    /// Exact midpoint ties prefer the higher refresh rate for smoother motion.
    pub fn clamp_refresh_hz(hz: u32) -> u32 {
        let mut best = SUPPORTED_REFRESH_RATES[0];
        let mut best_diff = hz.abs_diff(best);
        for &candidate in &SUPPORTED_REFRESH_RATES[1..] {
            let diff = hz.abs_diff(candidate);
            if diff < best_diff || (diff == best_diff && candidate > best) {
                best = candidate;
                best_diff = diff;
            }
        }
        best
    }

    /// Return the ordered list of clean FPS divisors for a supported Odin 3 refresh rate.
    pub fn allowed_fps_limits(refresh_hz: u32) -> &'static [u32] {
        match Self::clamp_refresh_hz(refresh_hz) {
            40 => &[10, 20, 40],
            45 => &[15, 45],
            60 => &[15, 20, 30, 60],
            90 => &[15, 30, 45, 90],
            _ => &[15, 20, 24, 30, 40, 60, 120],
        }
    }

    /// Clamp a frame rate limit against a supported refresh rate so that any numeric FPS
    /// cleanly divides and never exceeds `refresh_hz`. `Fps(0)` normalizes to `Off`.
    /// When snapping a non-divisor FPS, exact distance ties prefer the lower divisor so the
    /// resulting cap stays conservative.
    pub fn clamp_frame_limit(refresh_hz: u32, limit: FrameRateLimit) -> FrameRateLimit {
        let hz = Self::clamp_refresh_hz(refresh_hz);
        match limit {
            FrameRateLimit::Off | FrameRateLimit::Fps(0) => FrameRateLimit::Off,
            FrameRateLimit::Fps(raw_fps) => {
                let capped = raw_fps.min(hz);
                let allowed = Self::allowed_fps_limits(hz);
                if allowed.contains(&capped) {
                    return FrameRateLimit::Fps(capped);
                }
                let mut best = allowed[0];
                let mut best_diff = capped.abs_diff(best);
                for &candidate in &allowed[1..] {
                    let diff = capped.abs_diff(candidate);
                    if diff < best_diff || (diff == best_diff && candidate < best) {
                        best = candidate;
                        best_diff = diff;
                    }
                }
                FrameRateLimit::Fps(best)
            }
        }
    }

    /// Normalize `self` in place to enforce Odin 3 refresh-rate and divisor invariants.
    pub fn normalize(&mut self) {
        self.refresh_hz = Self::clamp_refresh_hz(self.refresh_hz);
        self.frame_limit = Self::clamp_frame_limit(self.refresh_hz, self.frame_limit);
    }

    /// Return a normalized copy of `self`.
    pub fn normalized(mut self) -> Self {
        self.normalize();
        self
    }

    /// Update the refresh rate and re-clamp the existing frame rate limit against it.
    pub fn set_refresh_hz(&mut self, hz: u32) {
        self.refresh_hz = Self::clamp_refresh_hz(hz);
        self.frame_limit = Self::clamp_frame_limit(self.refresh_hz, self.frame_limit);
    }

    /// Update the frame rate limit, clamping it against the current refresh rate.
    pub fn set_frame_limit(&mut self, limit: FrameRateLimit) {
        self.refresh_hz = Self::clamp_refresh_hz(self.refresh_hz);
        self.frame_limit = Self::clamp_frame_limit(self.refresh_hz, limit);
    }

    /// Returns `true` iff `refresh_hz` is supported on Odin 3 and `frame_limit` is `Off`
    /// or a clean divisor `<= refresh_hz`.
    pub fn is_valid(&self) -> bool {
        if !SUPPORTED_REFRESH_RATES.contains(&self.refresh_hz) {
            return false;
        }
        match self.frame_limit {
            FrameRateLimit::Off => true,
            FrameRateLimit::Fps(fps) => {
                fps > 0 && fps <= self.refresh_hz && self.refresh_hz % fps == 0
            }
        }
    }
}

/// SteamOS QAM scaling mode parity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PerfScalingMode {
    #[default]
    Auto,
    Fit,
    Fill,
    Stretch,
    Integer,
}

impl PerfScalingMode {
    pub const ALL: [Self; 5] = [
        Self::Auto,
        Self::Fit,
        Self::Fill,
        Self::Stretch,
        Self::Integer,
    ];

    pub const fn as_env_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Fit => "fit",
            Self::Fill => "fill",
            Self::Stretch => "stretch",
            Self::Integer => "integer",
        }
    }
}

impl fmt::Display for PerfScalingMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Auto => f.write_str("Auto"),
            Self::Fit => f.write_str("Fit"),
            Self::Fill => f.write_str("Fill"),
            Self::Stretch => f.write_str("Stretch"),
            Self::Integer => f.write_str("Integer"),
        }
    }
}

/// SteamOS QAM scaling filter parity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PerfScalingFilter {
    #[default]
    Linear,
    Nearest,
    Fsr,
    Nis,
}

impl PerfScalingFilter {
    pub const ALL: [Self; 4] = [Self::Linear, Self::Nearest, Self::Fsr, Self::Nis];

    pub const fn as_env_str(self) -> &'static str {
        match self {
            Self::Linear => "linear",
            Self::Nearest => "nearest",
            Self::Fsr => "fsr",
            Self::Nis => "nis",
        }
    }
}

impl fmt::Display for PerfScalingFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Linear => f.write_str("Linear"),
            Self::Nearest => f.write_str("Nearest"),
            Self::Fsr => f.write_str("FSR"),
            Self::Nis => f.write_str("NIS"),
        }
    }
}

fn default_fsr_sharpness() -> u8 {
    DEFAULT_FSR_SHARPNESS
}

/// Complete SteamOS QAM Performance tab profile for Odin 3.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerformanceProfile {
    /// Coupled refresh rate (40|45|60|90|120 Hz) and frame rate limit.
    #[serde(default)]
    pub refresh_frame_limit: RefreshFrameLimit,
    /// Allow tearing (VSync off / immediate present) to reduce input latency.
    #[serde(default)]
    pub allow_tearing: bool,
    /// Enable variable / half-rate shading where supported.
    #[serde(default)]
    pub half_rate_shading: bool,
    /// Performance overlay detail level (`0..=4`).
    #[serde(default)]
    pub perf_overlay_level: u8,
    /// Image scaling mode (`Auto | Fit | Fill | Stretch | Integer`).
    #[serde(default)]
    pub scaling_mode: PerfScalingMode,
    /// Upscaling filter (`Linear | Nearest | Fsr | Nis`).
    #[serde(default)]
    pub scaling_filter: PerfScalingFilter,
    /// FSR sharpness level (`0..=5`).
    #[serde(default = "default_fsr_sharpness")]
    pub fsr_sharpness: u8,
    /// Optional TDP limit in watts (`4..=25` W), strictly advisory/display unless authorized.
    #[serde(default)]
    pub tdp_limit_watts: Option<u8>,
}

impl Default for PerformanceProfile {
    fn default() -> Self {
        Self {
            refresh_frame_limit: RefreshFrameLimit::default(),
            allow_tearing: false,
            half_rate_shading: false,
            perf_overlay_level: 0,
            scaling_mode: PerfScalingMode::Auto,
            scaling_filter: PerfScalingFilter::Linear,
            fsr_sharpness: DEFAULT_FSR_SHARPNESS,
            tdp_limit_watts: None,
        }
    }
}

impl PerformanceProfile {
    /// Clamp all bounded fields in place.
    pub fn normalize(&mut self) {
        self.refresh_frame_limit.normalize();
        self.perf_overlay_level = self.perf_overlay_level.min(PERF_OVERLAY_MAX);
        self.fsr_sharpness = self.fsr_sharpness.min(FSR_SHARPNESS_MAX);
        self.tdp_limit_watts = self
            .tdp_limit_watts
            .map(|w| w.clamp(TDP_MIN_WATTS, TDP_MAX_WATTS));
    }

    /// Return a normalized copy of this profile.
    pub fn normalized(&self) -> Self {
        let mut copy = self.clone();
        copy.normalize();
        copy
    }

    /// Set the performance overlay level, clamped to `0..=4`.
    pub fn set_perf_overlay_level(&mut self, level: u8) {
        self.perf_overlay_level = level.min(PERF_OVERLAY_MAX);
    }

    /// Set the FSR sharpness level, clamped to `0..=5`.
    pub fn set_fsr_sharpness(&mut self, sharpness: u8) {
        self.fsr_sharpness = sharpness.min(FSR_SHARPNESS_MAX);
    }

    /// Set the advisory TDP limit in watts, clamped to `4..=25` when `Some`.
    /// Never performs hardware or NPU power writes.
    pub fn set_tdp_limit_watts(&mut self, watts: Option<u8>) {
        self.tdp_limit_watts = watts.map(|w| w.clamp(TDP_MIN_WATTS, TDP_MAX_WATTS));
    }

    /// Compute which settings in `self` differ from `global`.
    pub fn diff_summary(&self, global: &PerformanceProfile) -> ProfileDiffSummary {
        let active = self.normalized();
        let base = global.normalized();
        let mut entries = Vec::new();

        if active.refresh_frame_limit.refresh_hz != base.refresh_frame_limit.refresh_hz {
            entries.push(ProfileDiffEntry {
                field: ProfileField::RefreshRate,
                global_value: format!("{} Hz", base.refresh_frame_limit.refresh_hz),
                active_value: format!("{} Hz", active.refresh_frame_limit.refresh_hz),
            });
        }
        if active.refresh_frame_limit.frame_limit != base.refresh_frame_limit.frame_limit {
            entries.push(ProfileDiffEntry {
                field: ProfileField::FrameRateLimit,
                global_value: base.refresh_frame_limit.frame_limit.to_string(),
                active_value: active.refresh_frame_limit.frame_limit.to_string(),
            });
        }
        if active.allow_tearing != base.allow_tearing {
            entries.push(ProfileDiffEntry {
                field: ProfileField::AllowTearing,
                global_value: bool_label(base.allow_tearing).to_owned(),
                active_value: bool_label(active.allow_tearing).to_owned(),
            });
        }
        if active.half_rate_shading != base.half_rate_shading {
            entries.push(ProfileDiffEntry {
                field: ProfileField::HalfRateShading,
                global_value: bool_label(base.half_rate_shading).to_owned(),
                active_value: bool_label(active.half_rate_shading).to_owned(),
            });
        }
        if active.perf_overlay_level != base.perf_overlay_level {
            entries.push(ProfileDiffEntry {
                field: ProfileField::PerfOverlayLevel,
                global_value: base.perf_overlay_level.to_string(),
                active_value: active.perf_overlay_level.to_string(),
            });
        }
        if active.scaling_mode != base.scaling_mode {
            entries.push(ProfileDiffEntry {
                field: ProfileField::ScalingMode,
                global_value: base.scaling_mode.to_string(),
                active_value: active.scaling_mode.to_string(),
            });
        }
        if active.scaling_filter != base.scaling_filter {
            entries.push(ProfileDiffEntry {
                field: ProfileField::ScalingFilter,
                global_value: base.scaling_filter.to_string(),
                active_value: active.scaling_filter.to_string(),
            });
        }
        if active.fsr_sharpness != base.fsr_sharpness {
            entries.push(ProfileDiffEntry {
                field: ProfileField::FsrSharpness,
                global_value: base.fsr_sharpness.to_string(),
                active_value: active.fsr_sharpness.to_string(),
            });
        }
        if active.tdp_limit_watts != base.tdp_limit_watts {
            entries.push(ProfileDiffEntry {
                field: ProfileField::TdpLimitWatts,
                global_value: format_tdp(base.tdp_limit_watts),
                active_value: format_tdp(active.tdp_limit_watts),
            });
        }

        ProfileDiffSummary { entries }
    }
}

fn bool_label(v: bool) -> &'static str {
    if v { "On" } else { "Off" }
}

fn format_tdp(watts: Option<u8>) -> String {
    match watts {
        Some(w) => format!("{w} W (advisory)"),
        None => "Off".to_owned(),
    }
}

/// Identifies a single setting in [`PerformanceProfile`] that differs from global.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProfileField {
    RefreshRate,
    FrameRateLimit,
    AllowTearing,
    HalfRateShading,
    PerfOverlayLevel,
    ScalingMode,
    ScalingFilter,
    FsrSharpness,
    TdpLimitWatts,
}

impl ProfileField {
    pub const fn label(self) -> &'static str {
        match self {
            Self::RefreshRate => "Refresh Rate",
            Self::FrameRateLimit => "Frame Rate Limit",
            Self::AllowTearing => "Allow Tearing",
            Self::HalfRateShading => "Half Rate Shading",
            Self::PerfOverlayLevel => "Performance Overlay",
            Self::ScalingMode => "Scaling Mode",
            Self::ScalingFilter => "Scaling Filter",
            Self::FsrSharpness => "FSR Sharpness",
            Self::TdpLimitWatts => "TDP Limit",
        }
    }
}

/// One setting difference between an active/per-game profile and the global profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileDiffEntry {
    pub field: ProfileField,
    pub global_value: String,
    pub active_value: String,
}

/// Summary of all settings that differ between a per-game profile and the global profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileDiffSummary {
    pub entries: Vec<ProfileDiffEntry>,
}

impl ProfileDiffSummary {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn changed_fields(&self) -> Vec<ProfileField> {
        self.entries.iter().map(|e| e.field).collect()
    }

    /// Format a compact one-line summary suitable for QAM subtitles or logs.
    pub fn format_compact(&self) -> String {
        if self.entries.is_empty() {
            return "Matches Global".to_owned();
        }
        self.entries
            .iter()
            .map(|e| format!("{}: {} -> {}", e.field.label(), e.global_value, e.active_value))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Outcome of loading [`PerGamePerformanceStore`] from disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PersistenceLoadStatus {
    /// Successfully loaded and normalized from disk.
    Loaded,
    /// Profile file did not exist yet; returned defaults.
    NotFound,
    /// File was unreadable, a symlink, oversized, or corrupt JSON; fell back to defaults.
    CorruptFallback { reason: String },
}

/// Snapshot of the resolved profile for the currently active game (or launcher).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedPerformanceProfile {
    /// Normalized active AppID (`None` when in launcher or `app_id == 0`).
    pub app_id: Option<u32>,
    /// True when the active game is bound to its own per-game profile.
    pub using_per_game: bool,
    /// Effective normalized performance profile to apply/display.
    pub profile: PerformanceProfile,
    /// Settings differing from the global profile (always empty when `using_per_game` is false).
    pub diff_from_global: ProfileDiffSummary,
}

fn default_schema_version() -> u32 {
    SCHEMA_VERSION
}

/// Store holding the global performance profile and isolated per-game overrides keyed by AppID.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerGamePerformanceStore {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub global: PerformanceProfile,
    #[serde(default)]
    pub per_game: BTreeMap<u32, PerformanceProfile>,
    #[serde(default)]
    pub use_per_game: BTreeMap<u32, bool>,
}

impl Default for PerGamePerformanceStore {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            global: PerformanceProfile::default(),
            per_game: BTreeMap::new(),
            use_per_game: BTreeMap::new(),
        }
    }
}

impl PerGamePerformanceStore {
    /// Normalize all stored profiles and strip invalid AppID `0` entries.
    pub fn normalize(&mut self) {
        self.schema_version = SCHEMA_VERSION;
        self.global.normalize();
        self.per_game.remove(&0);
        self.use_per_game.remove(&0);
        for profile in self.per_game.values_mut() {
            profile.normalize();
        }
    }

    /// Normalize an optional AppID so `Some(0)` is treated identically to `None`.
    pub fn normalize_app_id(app_id: Option<u32>) -> Option<u32> {
        app_id.filter(|&id| id != 0)
    }

    /// Returns `true` if `app_id` (must be non-zero) has per-game profile mode enabled.
    pub fn is_using_per_game(&self, app_id: u32) -> bool {
        app_id != 0 && self.use_per_game.get(&app_id).copied().unwrap_or(false)
    }

    /// Toggle "使用逐游戏配置文件" for `app_id`.
    ///
    /// When enabled for the first time, seamlessly snapshots `self.global` into
    /// `self.per_game[app_id]` without mutating `global` or any other game.
    /// When disabled, falls back to `global` while retaining the game's saved snapshot so
    /// re-enabling restores the user's per-game tweaks.
    /// Returns `false` if `app_id == 0`.
    pub fn set_use_per_game(&mut self, app_id: u32, enabled: bool) -> bool {
        if app_id == 0 {
            return false;
        }
        self.use_per_game.insert(app_id, enabled);
        if enabled {
            let snapshot = self.global.normalized();
            self.per_game.entry(app_id).or_insert(snapshot);
        }
        true
    }

    /// Overwrite `app_id`'s per-game snapshot with the current `global` profile.
    pub fn reset_per_game_to_global(&mut self, app_id: u32) -> bool {
        if app_id == 0 {
            return false;
        }
        self.per_game.insert(app_id, self.global.normalized());
        true
    }

    /// Remove all per-game state for `app_id`, reverting it to global.
    pub fn remove_per_game(&mut self, app_id: u32) {
        self.per_game.remove(&app_id);
        self.use_per_game.remove(&app_id);
    }

    /// Resolve an immutable reference to the active profile for `app_id`.
    /// Switching games or passing `None` / `Some(0)` immediately resolves the exact target profile.
    pub fn active_profile(&self, app_id: Option<u32>) -> &PerformanceProfile {
        if let Some(id) = Self::normalize_app_id(app_id)
            && self.is_using_per_game(id)
            && let Some(profile) = self.per_game.get(&id)
        {
            return profile;
        }
        &self.global
    }

    /// Resolve a mutable reference to the active profile for `app_id`.
    /// Mutating the returned reference affects only `app_id`'s per-game profile when per-game
    /// mode is enabled, or `self.global` otherwise.
    pub fn active_profile_mut(&mut self, app_id: Option<u32>) -> &mut PerformanceProfile {
        if let Some(id) = Self::normalize_app_id(app_id)
            && self.is_using_per_game(id)
        {
            let snapshot = self.global.normalized();
            return self.per_game.entry(id).or_insert(snapshot);
        }
        &mut self.global
    }

    /// Resolve the full active profile state (including diff vs global) for QAM binding and
    /// game-switching transitions.
    pub fn resolve_for_game(&self, app_id: Option<u32>) -> ResolvedPerformanceProfile {
        let normalized_id = Self::normalize_app_id(app_id);
        let using_per_game = normalized_id.is_some_and(|id| self.is_using_per_game(id));
        let profile = self.active_profile(normalized_id).normalized();
        let diff_from_global = if using_per_game {
            profile.diff_summary(&self.global)
        } else {
            ProfileDiffSummary::default()
        };
        ResolvedPerformanceProfile {
            app_id: normalized_id,
            using_per_game,
            profile,
            diff_from_global,
        }
    }

    /// Compute the diff summary between `app_id`'s active profile and `self.global`.
    /// Returns an empty diff when `app_id == 0` or per-game mode is disabled.
    pub fn diff_summary(&self, app_id: u32) -> ProfileDiffSummary {
        if !self.is_using_per_game(app_id) {
            return ProfileDiffSummary::default();
        }
        match self.per_game.get(&app_id) {
            Some(profile) => profile.diff_summary(&self.global),
            None => ProfileDiffSummary::default(),
        }
    }

    /// Build non-destructive launch environment overrides for `app_id` while preserving
    /// all existing user launch options in `existing_env`.
    pub fn build_launch_env_overrides(
        &self,
        app_id: Option<u32>,
        existing_env: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        let profile = self.active_profile(app_id);
        build_launch_env_overrides(profile, existing_env)
    }

    /// Default isolated persistence path inside Aurora's config directory (`perf_profiles.json`).
    pub fn default_path() -> PathBuf {
        default_profiles_path()
    }

    /// Load from Aurora's isolated config directory (`perf_profiles.json`).
    pub fn load() -> (Self, PersistenceLoadStatus) {
        Self::load_from_path(&default_profiles_path())
    }

    /// Load from an explicit path with symlink rejection, size cap, and corruption fallback.
    pub fn load_from_path(path: &Path) -> (Self, PersistenceLoadStatus) {
        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return (Self::default(), PersistenceLoadStatus::NotFound);
            }
            Err(e) => {
                let reason = format!("failed to stat {}: {e}", path.display());
                tracing::warn!("perf_profile: {reason}; falling back to defaults");
                return (Self::default(), PersistenceLoadStatus::CorruptFallback { reason });
            }
        };

        if meta.file_type().is_symlink() {
            let reason = format!("refusing symlink profile file {}", path.display());
            tracing::warn!("perf_profile: {reason}; falling back to defaults");
            return (Self::default(), PersistenceLoadStatus::CorruptFallback { reason });
        }

        if meta.len() > MAX_PROFILE_FILE_BYTES {
            let reason = format!(
                "profile file {} exceeds max size ({} bytes)",
                path.display(),
                meta.len()
            );
            tracing::warn!("perf_profile: {reason}; falling back to defaults");
            return (Self::default(), PersistenceLoadStatus::CorruptFallback { reason });
        }

        let mut file = match fs::File::open(path) {
            Ok(f) => f,
            Err(e) => {
                let reason = format!("failed to open {}: {e}", path.display());
                tracing::warn!("perf_profile: {reason}; falling back to defaults");
                return (Self::default(), PersistenceLoadStatus::CorruptFallback { reason });
            }
        };

        let mut buf = Vec::with_capacity(meta.len().min(64 * 1024) as usize);
        if let Err(e) = file.take(MAX_PROFILE_FILE_BYTES + 1).read_to_end(&mut buf) {
            let reason = format!("failed to read {}: {e}", path.display());
            tracing::warn!("perf_profile: {reason}; falling back to defaults");
            return (Self::default(), PersistenceLoadStatus::CorruptFallback { reason });
        }

        if buf.len() as u64 > MAX_PROFILE_FILE_BYTES {
            let reason = format!("profile file {} exceeded size cap during read", path.display());
            tracing::warn!("perf_profile: {reason}; falling back to defaults");
            return (Self::default(), PersistenceLoadStatus::CorruptFallback { reason });
        }

        match serde_json::from_slice::<Self>(&buf) {
            Ok(mut store) => {
                store.normalize();
                (store, PersistenceLoadStatus::Loaded)
            }
            Err(e) => {
                let reason = format!("invalid JSON in {}: {e}", path.display());
                tracing::warn!("perf_profile: {reason}; falling back to defaults");
                (Self::default(), PersistenceLoadStatus::CorruptFallback { reason })
            }
        }
    }

    /// Atomically persist to Aurora's isolated config directory (`perf_profiles.json`).
    pub fn save(&self) -> io::Result<()> {
        self.save_to_path(&default_profiles_path())
    }

    /// Atomically persist to `path` using a unique sibling temp file + `sync_all` + `rename`.
    /// Never follows symlinks and never touches Steam VDF files.
    pub fn save_to_path(&self, path: &Path) -> io::Result<()> {
        if let Ok(meta) = fs::symlink_metadata(path)
            && meta.file_type().is_symlink()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("refusing to overwrite symlink {}", path.display()),
            ));
        }

        let parent = path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("profile path has no parent directory: {}", path.display()),
            )
        })?;
        fs::create_dir_all(parent)?;

        let mut normalized = self.clone();
        normalized.normalize();
        let payload = serde_json::to_vec_pretty(&normalized).map_err(|e| {
            io::Error::new(io::ErrorKind::InvalidData, format!("serialize perf profiles: {e}"))
        })?;

        let base_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(PERF_PROFILES_FILENAME);
        let (mut tmp_file, tmp_path) = create_unique_temp_file(parent, base_name)?;

        let write_result = (|| -> io::Result<()> {
            tmp_file.write_all(&payload)?;
            tmp_file.flush()?;
            tmp_file.sync_all()?;
            Ok(())
        })();
        drop(tmp_file);

        if let Err(e) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }

        if let Err(e) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }

        Ok(())
    }
}

/// Resolve the isolated JSON path strictly inside Aurora's config directory.
pub fn default_profiles_path() -> PathBuf {
    client::store::config_dir().join(PERF_PROFILES_FILENAME)
}

fn create_unique_temp_file(dir: &Path, base_name: &str) -> io::Result<(fs::File, PathBuf)> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..32 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".{base_name}.{pid}-{seq}.tmp"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&candidate) {
            Ok(file) => return Ok((file, candidate)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique temp file for perf_profiles.json",
    ))
}

/// Build a non-destructive launch environment map from `profile` and `existing_env`.
///
/// Guarantees:
/// - Every key/value in `existing_env` is preserved untouched (including Auto-HDR, LSFG-VK,
///   Armada Control, Vela, Steam launch options, and any user-provided runtime overrides).
/// - Standard runtime hints (`MANGOHUD`, `DXVK_FRAME_RATE`, `MESA_VK_WSI_PRESENT_MODE`,
///   `WINE_FULLSCREEN_FSR`, `WINE_FULLSCREEN_FSR_STRENGTH`) are only inserted when not already
///   present in `existing_env`.
/// - `MANGOHUD_CONFIG` is merged non-destructively: existing user directives are kept intact,
///   and profile-derived directives are appended only when the corresponding key is absent.
/// - `tdp_limit_watts` is exported strictly as an advisory metadata variable
///   (`AURORA_PERF_TDP_ADVISORY_WATTS`) and never modifies `/run/vela-npu/power/` or hardware.
pub fn build_launch_env_overrides(
    profile: &PerformanceProfile,
    existing_env: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let p = profile.normalized();
    let mut env = existing_env.clone();

    // Aurora-namespaced profile metadata (only filled if user hasn't explicitly overridden).
    env.entry("AURORA_PERF_REFRESH_HZ".to_owned())
        .or_insert_with(|| p.refresh_frame_limit.refresh_hz.to_string());
    env.entry("AURORA_PERF_FPS_LIMIT".to_owned())
        .or_insert_with(|| match p.refresh_frame_limit.frame_limit {
            FrameRateLimit::Off => "0".to_owned(),
            FrameRateLimit::Fps(fps) => fps.to_string(),
        });
    env.entry("AURORA_PERF_ALLOW_TEARING".to_owned())
        .or_insert_with(|| if p.allow_tearing { "1" } else { "0" }.to_owned());
    env.entry("AURORA_PERF_HALF_RATE_SHADING".to_owned())
        .or_insert_with(|| if p.half_rate_shading { "1" } else { "0" }.to_owned());
    env.entry("AURORA_PERF_OVERLAY_LEVEL".to_owned())
        .or_insert_with(|| p.perf_overlay_level.to_string());
    env.entry("AURORA_PERF_SCALING_MODE".to_owned())
        .or_insert_with(|| p.scaling_mode.as_env_str().to_owned());
    env.entry("AURORA_PERF_SCALING_FILTER".to_owned())
        .or_insert_with(|| p.scaling_filter.as_env_str().to_owned());
    env.entry("AURORA_PERF_FSR_SHARPNESS".to_owned())
        .or_insert_with(|| p.fsr_sharpness.to_string());
    if let Some(watts) = p.tdp_limit_watts {
        env.entry("AURORA_PERF_TDP_ADVISORY_WATTS".to_owned())
            .or_insert_with(|| watts.to_string());
    }

    // Frame rate cap hint for DXVK (only if user didn't already configure it).
    if let FrameRateLimit::Fps(fps) = p.refresh_frame_limit.frame_limit {
        env.entry("DXVK_FRAME_RATE".to_owned())
            .or_insert_with(|| fps.to_string());
    }

    // Tearing hint for Vulkan WSI (only if user didn't already configure it).
    if p.allow_tearing {
        env.entry("MESA_VK_WSI_PRESENT_MODE".to_owned())
            .or_insert_with(|| "immediate".to_owned());
    }

    // FSR upscaling hint (only if user didn't already configure it).
    if p.scaling_filter == PerfScalingFilter::Fsr {
        env.entry("WINE_FULLSCREEN_FSR".to_owned())
            .or_insert_with(|| "1".to_owned());
        env.entry("WINE_FULLSCREEN_FSR_STRENGTH".to_owned())
            .or_insert_with(|| p.fsr_sharpness.to_string());
    }

    // MangoHud overlay & frame-limit merge (strictly non-destructive to user MANGOHUD_CONFIG).
    let mut mangohud_additions: Vec<(&str, String)> = Vec::new();
    if p.perf_overlay_level > 0 {
        env.entry("MANGOHUD".to_owned())
            .or_insert_with(|| "1".to_owned());
        mangohud_additions.push(("preset", p.perf_overlay_level.to_string()));
    }
    if let FrameRateLimit::Fps(fps) = p.refresh_frame_limit.frame_limit {
        mangohud_additions.push(("fps_limit", fps.to_string()));
    }
    if !mangohud_additions.is_empty() {
        let merged = merge_mangohud_config(
            existing_env.get("MANGOHUD_CONFIG").map(String::as_str),
            &mangohud_additions,
        );
        env.insert("MANGOHUD_CONFIG".to_owned(), merged);
    }

    env
}

/// Append `(key, value)` pairs to a comma-separated `MANGOHUD_CONFIG` string without
/// overwriting any directive already specified by the user.
fn merge_mangohud_config(existing: Option<&str>, additions: &[(&str, String)]) -> String {
    let mut tokens: Vec<String> = existing
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(ToOwned::to_owned)
        .collect();

    for (key, val) in additions {
        let already_present = tokens.iter().any(|tok| {
            let tok_key = tok.split_once('=').map_or(tok.as_str(), |(k, _)| k).trim();
            tok_key.eq_ignore_ascii_case(key)
        });
        if !already_present {
            tokens.push(format!("{key}={val}"));
        }
    }

    tokens.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coupled_refresh_and_fps_clamping_covers_all_odin3_rates() {
        // Supported refresh rates snap cleanly.
        assert_eq!(RefreshFrameLimit::clamp_refresh_hz(30), 40);
        assert_eq!(RefreshFrameLimit::clamp_refresh_hz(40), 40);
        assert_eq!(RefreshFrameLimit::clamp_refresh_hz(42), 40);
        assert_eq!(RefreshFrameLimit::clamp_refresh_hz(43), 45);
        assert_eq!(RefreshFrameLimit::clamp_refresh_hz(52), 45);
        assert_eq!(RefreshFrameLimit::clamp_refresh_hz(53), 60);
        assert_eq!(RefreshFrameLimit::clamp_refresh_hz(75), 90); // midpoint prefers higher
        assert_eq!(RefreshFrameLimit::clamp_refresh_hz(105), 120); // midpoint prefers higher
        assert_eq!(RefreshFrameLimit::clamp_refresh_hz(144), 120);

        // Every allowed divisor for each Odin 3 refresh rate divides it cleanly.
        for &hz in &SUPPORTED_REFRESH_RATES {
            let divisors = RefreshFrameLimit::allowed_fps_limits(hz);
            assert!(!divisors.is_empty());
            for &fps in divisors {
                let pair = RefreshFrameLimit::new(hz, FrameRateLimit::Fps(fps));
                assert!(pair.is_valid(), "{hz}Hz / {fps}FPS should be valid");
                assert_eq!(pair.refresh_hz, hz);
                assert_eq!(pair.frame_limit, FrameRateLimit::Fps(fps));
            }
        }

        // FPS > refresh rate caps to refresh rate.
        let capped = RefreshFrameLimit::new(60, FrameRateLimit::Fps(120));
        assert_eq!(capped.refresh_hz, 60);
        assert_eq!(capped.frame_limit, FrameRateLimit::Fps(60));

        // Non-divisor FPS snaps to nearest clean divisor (ties prefer lower).
        let snapped_tie = RefreshFrameLimit::new(60, FrameRateLimit::Fps(45));
        assert_eq!(snapped_tie.frame_limit, FrameRateLimit::Fps(30));

        let snapped_120 = RefreshFrameLimit::new(120, FrameRateLimit::Fps(50));
        // Divisors of 120: [15, 20, 24, 30, 40, 60, 120]; 50 is equidistant from 40 & 60 -> 40.
        assert_eq!(snapped_120.frame_limit, FrameRateLimit::Fps(40));

        // Fps(0) normalizes to Off; Off stays Off.
        assert_eq!(
            RefreshFrameLimit::new(90, FrameRateLimit::Fps(0)).frame_limit,
            FrameRateLimit::Off
        );
        assert_eq!(
            RefreshFrameLimit::new(90, FrameRateLimit::Off).frame_limit,
            FrameRateLimit::Off
        );

        // Lowering refresh rate re-clamps an existing FPS limit.
        let mut dynamic = RefreshFrameLimit::new(120, FrameRateLimit::Fps(60));
        dynamic.set_refresh_hz(45);
        assert_eq!(dynamic.refresh_hz, 45);
        assert_eq!(dynamic.frame_limit, FrameRateLimit::Fps(45));
        assert!(dynamic.is_valid());
    }

    #[test]
    fn profile_field_bounds_are_clamped() {
        let mut p = PerformanceProfile {
            refresh_frame_limit: RefreshFrameLimit {
                refresh_hz: 240,
                frame_limit: FrameRateLimit::Fps(200),
            },
            allow_tearing: true,
            half_rate_shading: true,
            perf_overlay_level: 9,
            scaling_mode: PerfScalingMode::Integer,
            scaling_filter: PerfScalingFilter::Fsr,
            fsr_sharpness: 12,
            tdp_limit_watts: Some(2),
        };
        p.normalize();
        assert_eq!(p.refresh_frame_limit.refresh_hz, 120);
        assert_eq!(p.refresh_frame_limit.frame_limit, FrameRateLimit::Fps(120));
        assert_eq!(p.perf_overlay_level, PERF_OVERLAY_MAX);
        assert_eq!(p.fsr_sharpness, FSR_SHARPNESS_MAX);
        assert_eq!(p.tdp_limit_watts, Some(TDP_MIN_WATTS));

        p.set_tdp_limit_watts(Some(99));
        assert_eq!(p.tdp_limit_watts, Some(TDP_MAX_WATTS));
        p.set_tdp_limit_watts(None);
        assert_eq!(p.tdp_limit_watts, None);
    }

    #[test]
    fn global_vs_per_game_isolation_and_snapshot() {
        let mut store = PerGamePerformanceStore::default();
        store.global.refresh_frame_limit = RefreshFrameLimit::new(90, FrameRateLimit::Fps(45));
        store.global.perf_overlay_level = 2;
        store.global.scaling_filter = PerfScalingFilter::Fsr;

        // AppID 0 is rejected and always resolves global.
        assert!(!store.set_use_per_game(0, true));
        assert!(!store.is_using_per_game(0));
        assert_eq!(store.active_profile(Some(0)), &store.global);

        // Enabling per-game for game A (1091500) snapshots global seamlessly.
        let app_a = 1_091_500;
        let app_b = 1_245_620;
        assert!(store.set_use_per_game(app_a, true));
        assert_eq!(store.active_profile(Some(app_a)), &store.global);

        // Mutating game A's active profile must not mutate global or game B.
        {
            let prof_a = store.active_profile_mut(Some(app_a));
            prof_a.refresh_frame_limit = RefreshFrameLimit::new(40, FrameRateLimit::Fps(40));
            prof_a.allow_tearing = true;
            prof_a.set_tdp_limit_watts(Some(15));
        }

        assert_eq!(store.global.refresh_frame_limit.refresh_hz, 90);
        assert!(!store.global.allow_tearing);
        assert_eq!(store.global.tdp_limit_watts, None);

        // Game B is still on global and unaffected by game A.
        assert!(!store.is_using_per_game(app_b));
        assert_eq!(store.active_profile(Some(app_b)), &store.global);

        // Mutating global does not overwrite game A's isolated per-game profile.
        store.global.half_rate_shading = true;
        assert!(!store.active_profile(Some(app_a)).half_rate_shading);
        assert!(store.active_profile(Some(app_b)).half_rate_shading);
    }

    #[test]
    fn game_switching_restores_exact_active_profile() {
        let mut store = PerGamePerformanceStore::default();
        let game_a = 413_150;
        let game_b = 730;
        let game_c = 570;

        store.global.refresh_frame_limit = RefreshFrameLimit::new(120, FrameRateLimit::Off);

        // Game A: 40 Hz / 40 FPS, Integer scaling.
        store.set_use_per_game(game_a, true);
        let a = store.active_profile_mut(Some(game_a));
        a.refresh_frame_limit = RefreshFrameLimit::new(40, FrameRateLimit::Fps(40));
        a.scaling_mode = PerfScalingMode::Integer;

        // Game B: 90 Hz / 90 FPS, allow tearing.
        store.set_use_per_game(game_b, true);
        let b = store.active_profile_mut(Some(game_b));
        b.refresh_frame_limit = RefreshFrameLimit::new(90, FrameRateLimit::Fps(90));
        b.allow_tearing = true;

        // Game C: uses global.
        let r_a = store.resolve_for_game(Some(game_a));
        assert!(r_a.using_per_game);
        assert_eq!(r_a.profile.refresh_frame_limit.refresh_hz, 40);
        assert_eq!(r_a.profile.scaling_mode, PerfScalingMode::Integer);

        let r_b = store.resolve_for_game(Some(game_b));
        assert!(r_b.using_per_game);
        assert_eq!(r_b.profile.refresh_frame_limit.refresh_hz, 90);
        assert!(r_b.profile.allow_tearing);
        assert_eq!(r_b.profile.scaling_mode, PerfScalingMode::Auto);

        let r_c = store.resolve_for_game(Some(game_c));
        assert!(!r_c.using_per_game);
        assert_eq!(r_c.profile, store.global);
        assert!(r_c.diff_from_global.is_empty());

        // Returning to launcher (None) resolves global.
        let r_home = store.resolve_for_game(None);
        assert_eq!(r_home.app_id, None);
        assert!(!r_home.using_per_game);
        assert_eq!(r_home.profile, store.global);

        // Toggling per-game OFF for Game A falls back to global; toggling ON restores A's settings.
        store.set_use_per_game(game_a, false);
        assert_eq!(store.resolve_for_game(Some(game_a)).profile, store.global);
        store.set_use_per_game(game_a, true);
        assert_eq!(
            store.resolve_for_game(Some(game_a)).profile.refresh_frame_limit.refresh_hz,
            40
        );
    }

    #[test]
    fn json_round_trip_and_corruption_recovery() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(PERF_PROFILES_FILENAME);

        // Missing file -> NotFound + defaults.
        let (missing_store, status) = PerGamePerformanceStore::load_from_path(&path);
        assert_eq!(status, PersistenceLoadStatus::NotFound);
        assert_eq!(missing_store, PerGamePerformanceStore::default());

        // Populate and save atomically.
        let mut store = PerGamePerformanceStore::default();
        store.global.refresh_frame_limit = RefreshFrameLimit::new(90, FrameRateLimit::Fps(45));
        store.global.perf_overlay_level = 1;
        store.set_use_per_game(620, true);
        let p620 = store.active_profile_mut(Some(620));
        p620.refresh_frame_limit = RefreshFrameLimit::new(60, FrameRateLimit::Fps(30));
        p620.scaling_filter = PerfScalingFilter::Nis;
        p620.set_tdp_limit_watts(Some(12));

        store.save_to_path(&path).expect("atomic save");

        // No leftover temp files in directory.
        let entries: Vec<_> = fs::read_dir(dir.path())
            .expect("read_dir")
            .filter_map(Result::ok)
            .collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].file_name(), PERF_PROFILES_FILENAME);

        // Reload and verify exact match.
        let (reloaded, status) = PerGamePerformanceStore::load_from_path(&path);
        assert_eq!(status, PersistenceLoadStatus::Loaded);
        assert_eq!(reloaded, store);

        // Out-of-bounds hand-edited JSON is normalized safely on load.
        let out_of_bounds_json = r#"{
            "schema_version": 1,
            "global": {
                "refresh_frame_limit": { "refresh_hz": 240, "frame_limit": { "fps": 144 } },
                "perf_overlay_level": 99,
                "fsr_sharpness": 77,
                "tdp_limit_watts": 99
            },
            "per_game": {
                "0": { "perf_overlay_level": 3 }
            },
            "use_per_game": {
                "0": true
            }
        }"#;
        fs::write(&path, out_of_bounds_json).expect("write hand-edited json");
        let (normalized, status) = PerGamePerformanceStore::load_from_path(&path);
        assert_eq!(status, PersistenceLoadStatus::Loaded);
        assert_eq!(normalized.global.refresh_frame_limit.refresh_hz, 120);
        assert_eq!(
            normalized.global.refresh_frame_limit.frame_limit,
            FrameRateLimit::Fps(120)
        );
        assert_eq!(normalized.global.perf_overlay_level, PERF_OVERLAY_MAX);
        assert_eq!(normalized.global.fsr_sharpness, FSR_SHARPNESS_MAX);
        assert_eq!(normalized.global.tdp_limit_watts, Some(TDP_MAX_WATTS));
        assert!(!normalized.per_game.contains_key(&0));
        assert!(!normalized.use_per_game.contains_key(&0));

        // Corrupt / truncated JSON falls back cleanly to defaults.
        fs::write(&path, b"{ \"global\": { \"refresh_frame_limit\": ").expect("write corrupt");
        let (recovered, status) = PerGamePerformanceStore::load_from_path(&path);
        assert!(matches!(status, PersistenceLoadStatus::CorruptFallback { .. }));
        assert_eq!(recovered, PerGamePerformanceStore::default());
    }

    #[test]
    fn diff_summary_reports_only_changed_fields() {
        let mut store = PerGamePerformanceStore::default();
        let app = 292_030;
        store.set_use_per_game(app, true);

        // Initially matches global.
        assert!(store.diff_summary(app).is_empty());
        assert_eq!(store.diff_summary(app).format_compact(), "Matches Global");

        // Mutate a subset of fields.
        {
            let p = store.active_profile_mut(Some(app));
            p.refresh_frame_limit = RefreshFrameLimit::new(60, FrameRateLimit::Fps(30));
            p.allow_tearing = true;
            p.scaling_filter = PerfScalingFilter::Fsr;
            p.set_fsr_sharpness(5);
            p.set_tdp_limit_watts(Some(14));
        }

        let diff = store.diff_summary(app);
        assert_eq!(
            diff.changed_fields(),
            vec![
                ProfileField::RefreshRate,
                ProfileField::FrameRateLimit,
                ProfileField::AllowTearing,
                ProfileField::ScalingFilter,
                ProfileField::FsrSharpness,
                ProfileField::TdpLimitWatts,
            ]
        );
        assert_eq!(diff.entries[0].global_value, "120 Hz");
        assert_eq!(diff.entries[0].active_value, "60 Hz");
        assert_eq!(diff.entries[5].active_value, "14 W (advisory)");

        // Disabling per-game makes diff_summary empty again.
        store.set_use_per_game(app, false);
        assert!(store.diff_summary(app).is_empty());
    }

    #[test]
    fn build_launch_env_overrides_is_non_destructive() {
        let mut profile = PerformanceProfile::default();
        profile.refresh_frame_limit = RefreshFrameLimit::new(90, FrameRateLimit::Fps(45));
        profile.allow_tearing = true;
        profile.half_rate_shading = true;
        profile.set_perf_overlay_level(3);
        profile.scaling_mode = PerfScalingMode::Fit;
        profile.scaling_filter = PerfScalingFilter::Fsr;
        profile.set_fsr_sharpness(4);
        profile.set_tdp_limit_watts(Some(16));

        let mut existing = BTreeMap::new();
        existing.insert("USER_CUSTOM_FLAG".to_owned(), "keep_me".to_owned());
        existing.insert("DXVK_HDR".to_owned(), "1".to_owned());
        existing.insert("ENABLE_LSFG_VK".to_owned(), "1".to_owned());
        existing.insert("DXVK_FRAME_RATE".to_owned(), "72".to_owned());
        existing.insert("MANGOHUD_CONFIG".to_owned(), "cpu_temp,fps_limit=60".to_owned());

        let env = build_launch_env_overrides(&profile, &existing);

        // User's existing launch options & protected keys are strictly preserved.
        assert_eq!(env.get("USER_CUSTOM_FLAG").map(String::as_str), Some("keep_me"));
        assert_eq!(env.get("DXVK_HDR").map(String::as_str), Some("1"));
        assert_eq!(env.get("ENABLE_LSFG_VK").map(String::as_str), Some("1"));
        assert_eq!(env.get("DXVK_FRAME_RATE").map(String::as_str), Some("72"));

        // MANGOHUD_CONFIG keeps user's cpu_temp and fps_limit=60, appending only missing preset=3.
        assert_eq!(
            env.get("MANGOHUD_CONFIG").map(String::as_str),
            Some("cpu_temp,fps_limit=60,preset=3")
        );
        assert_eq!(env.get("MANGOHUD").map(String::as_str), Some("1"));

        // Profile-derived overrides filled where absent.
        assert_eq!(env.get("AURORA_PERF_REFRESH_HZ").map(String::as_str), Some("90"));
        assert_eq!(env.get("AURORA_PERF_FPS_LIMIT").map(String::as_str), Some("45"));
        assert_eq!(env.get("AURORA_PERF_ALLOW_TEARING").map(String::as_str), Some("1"));
        assert_eq!(env.get("AURORA_PERF_HALF_RATE_SHADING").map(String::as_str), Some("1"));
        assert_eq!(env.get("AURORA_PERF_OVERLAY_LEVEL").map(String::as_str), Some("3"));
        assert_eq!(env.get("AURORA_PERF_SCALING_MODE").map(String::as_str), Some("fit"));
        assert_eq!(env.get("AURORA_PERF_SCALING_FILTER").map(String::as_str), Some("fsr"));
        assert_eq!(env.get("AURORA_PERF_FSR_SHARPNESS").map(String::as_str), Some("4"));
        assert_eq!(
            env.get("AURORA_PERF_TDP_ADVISORY_WATTS").map(String::as_str),
            Some("16")
        );
        assert_eq!(
            env.get("MESA_VK_WSI_PRESENT_MODE").map(String::as_str),
            Some("immediate")
        );
        assert_eq!(env.get("WINE_FULLSCREEN_FSR").map(String::as_str), Some("1"));
        assert_eq!(
            env.get("WINE_FULLSCREEN_FSR_STRENGTH").map(String::as_str),
            Some("4")
        );

        // Fresh env (no user overrides) gets profile's DXVK_FRAME_RATE and full MANGOHUD_CONFIG.
        let clean_env = build_launch_env_overrides(&profile, &BTreeMap::new());
        assert_eq!(clean_env.get("DXVK_FRAME_RATE").map(String::as_str), Some("45"));
        assert_eq!(
            clean_env.get("MANGOHUD_CONFIG").map(String::as_str),
            Some("preset=3,fps_limit=45")
        );
    }
}
