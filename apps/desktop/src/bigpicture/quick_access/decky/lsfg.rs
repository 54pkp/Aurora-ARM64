//! Read-only LSFG-VK + SGSR state, zone override, reset, locale sync, DLL
//! rescan, and expiring layer telemetry model (`P06a.06`–`P06a.09`, `P06d.06`).
//!
//! Safety invariants:
//! - Reading profiles, telemetry, or DLL candidates is strictly read-only and
//!   NEVER creates, touches, or mutates Vela or LSFG-VK configuration files.
//! - Expired/stale layer telemetry reports are explicitly marked `Stale` and
//!   NEVER present frozen FPS numbers as live.
//! - Unsupported profile schema versions fail closed without migrating files.

#![allow(dead_code)]

use i18n::t;
use serde::Deserialize;
use serde_json::Value;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Maximum profile or telemetry JSON file size accepted during read-only scans.
pub(super) const MAX_FILE_BYTES: u64 = 128 * 1024;
/// Freshness window for live Vulkan layer telemetry reports (`P06d.06`).
pub(super) const TELEMETRY_FRESH_WINDOW: Duration = Duration::from_secs(4);
/// Minimum cooldown between user-triggered `Lossless.dll` rescans (`P06a.09`).
pub(super) const DLL_RESCAN_COOLDOWN: Duration = Duration::from_secs(2);
/// Minimum byte size for a valid `Lossless.dll` candidate (rejects empty/stub files).
pub(super) const MIN_DLL_BYTES: u64 = 1024;
/// Supported LSFG-VK + SGSR profile schema version.
pub(super) const SUPPORTED_SCHEMA_VERSION: u64 = 3;

const ZONE_KEYS: [&[&str]; 3] = [
    // Zone 0: LSFG frame generation
    &[
        "r31_tail_admission",
        "r25_phase_horizon",
        "fg_backend",
        "odin_model",
        "fg_enabled",
        "multiplier",
        "performance_mode",
        "fp16_enabled",
        "passthrough_only",
        "flow_scale",
        "uncapped_present",
        "smooth_divisor_pacing",
        "low_latency_pacing",
        "phase_fifo_pacing",
        "odin_paired_4x",
        "odin_batch_4x",
    ],
    // Zone 1: SGSR upscaling
    &[
        "r25_outer_all",
        "sgsr_enabled",
        "sgsr_sharpness",
        "sgsr_edge_dir",
        "scale_mode",
        "pipeline_order",
        "vela_override_sgsr",
    ],
    // Zone 2: Frame pacing / optimization
    &["cpu_boost_enabled", "thermal_target_c", "steam_tamer_enabled"],
];

const OVERRIDE_FLAGS: [&str; 3] = ["override_lsfg", "override_sgsr", "override_opt"];

/// Independent per-game override zones in LSFG-VK + SGSR (`P06a.06`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProfileZone {
    Lsfg,
    Sgsr,
    Optimization,
}

impl ProfileZone {
    pub(super) const ALL: [Self; 3] = [Self::Lsfg, Self::Sgsr, Self::Optimization];

    const fn index(self) -> usize {
        match self {
            Self::Lsfg => 0,
            Self::Sgsr => 1,
            Self::Optimization => 2,
        }
    }
}

/// Which sections of a per-game profile override the global defaults (`P06a.06`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ZoneOverrides {
    pub lsfg: bool,
    pub sgsr: bool,
    pub optimization: bool,
}

impl ZoneOverrides {
    pub(super) fn from_array(flags: [bool; 3]) -> Self {
        Self {
            lsfg: flags[0],
            sgsr: flags[1],
            optimization: flags[2],
        }
    }

    pub(super) fn as_array(self) -> [bool; 3] {
        [self.lsfg, self.sgsr, self.optimization]
    }

    pub(super) fn is_overridden(self, zone: ProfileZone) -> bool {
        match zone {
            ProfileZone::Lsfg => self.lsfg,
            ProfileZone::Sgsr => self.sgsr,
            ProfileZone::Optimization => self.optimization,
        }
    }

    pub(super) fn set_zone(&mut self, zone: ProfileZone, enabled: bool) {
        match zone {
            ProfileZone::Lsfg => self.lsfg = enabled,
            ProfileZone::Sgsr => self.sgsr = enabled,
            ProfileZone::Optimization => self.optimization = enabled,
        }
    }

    pub(super) fn any_overridden(self) -> bool {
        self.lsfg || self.sgsr || self.optimization
    }
}

/// Read-only profile validation failures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProfileIssue {
    Missing,
    Unreadable,
    Invalid,
    UnsupportedVersion,
}

impl ProfileIssue {
    pub(super) fn localized_message(self) -> &'static str {
        match self {
            Self::Missing => t!("No saved LSFG settings found."),
            Self::Unreadable => t!("Could not read LSFG settings."),
            Self::Invalid => t!("Invalid LSFG settings. No defaults were substituted."),
            Self::UnsupportedVersion => {
                t!("Unsupported profile format. No migration was performed.")
            }
        }
    }
}

/// Validated schema-3 LSFG-VK + SGSR profile settings.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(super) struct ProfileSettings {
    pub fg_enabled: bool,
    pub fg_backend: String,
    pub odin_model: String,
    pub multiplier: u8,
    pub performance_mode: bool,
    pub fp16_enabled: bool,
    pub flow_scale: f64,
    pub passthrough_only: bool,
    pub uncapped_present: bool,
    pub smooth_divisor_pacing: bool,
    pub low_latency_pacing: bool,
    pub phase_fifo_pacing: bool,
    pub sgsr_enabled: bool,
    pub sgsr_sharpness: f64,
    pub scale_mode: String,
    pub pipeline_order: String,
    pub sgsr_edge_dir: bool,
    pub vela_override_sgsr: bool,
    pub cpu_boost_enabled: bool,
    pub steam_tamer_enabled: bool,
    pub thermal_target_c: Option<u8>,
}

/// Resolved per-game profile combining global defaults and active zone overrides.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ResolvedGameProfile {
    pub profile: ProfileSettings,
    pub overrides: ZoneOverrides,
    pub inferred: bool,
}

impl ResolvedGameProfile {
    /// Localized note when legacy schema-3 profiles omit explicit zone override flags.
    pub(super) fn inference_note(&self) -> Option<&'static str> {
        self.inferred
            .then(|| t!("Scope inferred from a profile without section flags."))
    }

    /// Toggle one per-game zone override (`P06a.06`). Turning an override off
    /// restores that zone's fields from `global` while keeping other zones intact.
    pub(super) fn set_zone_override(
        &mut self,
        global: &ProfileSettings,
        zone: ProfileZone,
        override_enabled: bool,
    ) {
        self.inferred = false;
        self.overrides.set_zone(zone, override_enabled);
        if !override_enabled {
            copy_zone_fields(&mut self.profile, global, zone);
        }
    }

    /// Reset one zone back to global settings (`P06a.07`), leaving other zones untouched.
    pub(super) fn reset_zone_to_global(&mut self, global: &ProfileSettings, zone: ProfileZone) {
        self.set_zone_override(global, zone, false);
    }

    /// Reset all per-game overrides back to the global profile (`P06a.07`).
    pub(super) fn reset_all_to_global(&mut self, global: &ProfileSettings) {
        self.profile = global.clone();
        self.overrides = ZoneOverrides::default();
        self.inferred = false;
    }
}

fn copy_zone_fields(dst: &mut ProfileSettings, src: &ProfileSettings, zone: ProfileZone) {
    match zone {
        ProfileZone::Lsfg => {
            dst.fg_enabled = src.fg_enabled;
            dst.fg_backend = src.fg_backend.clone();
            dst.odin_model = src.odin_model.clone();
            dst.multiplier = src.multiplier;
            dst.performance_mode = src.performance_mode;
            dst.fp16_enabled = src.fp16_enabled;
            dst.flow_scale = src.flow_scale;
            dst.passthrough_only = src.passthrough_only;
            dst.uncapped_present = src.uncapped_present;
            dst.smooth_divisor_pacing = src.smooth_divisor_pacing;
            dst.low_latency_pacing = src.low_latency_pacing;
            dst.phase_fifo_pacing = src.phase_fifo_pacing;
        }
        ProfileZone::Sgsr => {
            dst.sgsr_enabled = src.sgsr_enabled;
            dst.sgsr_sharpness = src.sgsr_sharpness;
            dst.scale_mode = src.scale_mode.clone();
            dst.pipeline_order = src.pipeline_order.clone();
            dst.sgsr_edge_dir = src.sgsr_edge_dir;
            dst.vela_override_sgsr = src.vela_override_sgsr;
        }
        ProfileZone::Optimization => {
            dst.cpu_boost_enabled = src.cpu_boost_enabled;
            dst.steam_tamer_enabled = src.steam_tamer_enabled;
            dst.thermal_target_c = src.thermal_target_c;
        }
    }
}

/// Deterministic factory defaults for resetting the global LSFG-VK + SGSR profile
/// in memory (`P06a.07`). Never writes to disk or touches Vela/NPU configs.
pub(super) fn default_global_profile() -> ProfileSettings {
    ProfileSettings {
        fg_enabled: false,
        fg_backend: "lsfg".into(),
        odin_model: "r1".into(),
        multiplier: 2,
        performance_mode: false,
        fp16_enabled: true,
        flow_scale: 0.75,
        passthrough_only: false,
        uncapped_present: false,
        smooth_divisor_pacing: false,
        low_latency_pacing: false,
        phase_fifo_pacing: false,
        sgsr_enabled: false,
        sgsr_sharpness: 1.0,
        scale_mode: "auto".into(),
        pipeline_order: "pre_fg".into(),
        sgsr_edge_dir: true,
        vela_override_sgsr: false,
        cpu_boost_enabled: false,
        steam_tamer_enabled: false,
        thermal_target_c: None,
    }
}

fn check_schema_version(raw: &Value) -> Result<(), ProfileIssue> {
    if !raw.is_object() {
        return Err(ProfileIssue::Invalid);
    }
    if raw.get("schema_version").and_then(Value::as_u64) != Some(SUPPORTED_SCHEMA_VERSION) {
        return Err(ProfileIssue::UnsupportedVersion);
    }
    Ok(())
}

/// Parse and strictly validate one schema-3 LSFG-VK + SGSR profile object.
pub(super) fn parse_profile(raw: &Value) -> Result<ProfileSettings, ProfileIssue> {
    check_schema_version(raw)?;
    for &key in ZONE_KEYS.iter().flat_map(|section| section.iter()) {
        if !matches!(
            key,
            "fg_backend"
                | "odin_model"
                | "multiplier"
                | "flow_scale"
                | "scale_mode"
                | "pipeline_order"
                | "thermal_target_c"
                | "sgsr_sharpness"
        ) && raw.get(key).is_some_and(|v| !v.is_boolean())
        {
            return Err(ProfileIssue::Invalid);
        }
    }
    let profile: ProfileSettings =
        serde_json::from_value(raw.clone()).map_err(|_| ProfileIssue::Invalid)?;
    let obj = raw.as_object().ok_or(ProfileIssue::Invalid)?;
    if !matches!(profile.fg_backend.as_str(), "lsfg" | "odin")
        || !matches!(
            profile.odin_model.as_str(),
            "r1" | "pyramid"
                | "visibility"
                | "subpixel"
                | "joint"
                | "aperture"
                | "thin_visibility"
                | "thin_center"
                | "phase_line_fast"
                | "phase_line_quality"
                | "phase_line_balanced"
                | "r20_narrow"
                | "r22_hinge"
                | "r38_h1"
                | "motion_contour"
        )
        || !matches!(
            profile.scale_mode.as_str(),
            "auto" | "540p" | "720p" | "810p" | "900p" | "off"
        )
        || !matches!(profile.pipeline_order.as_str(), "pre_fg" | "post_fg")
        || !(2..=4).contains(&profile.multiplier)
        || !profile.flow_scale.is_finite()
        || !(0.25..=1.0).contains(&profile.flow_scale)
        || !profile.sgsr_sharpness.is_finite()
        || !(0.0..=2.0).contains(&profile.sgsr_sharpness)
        || !obj.contains_key("thermal_target_c")
        || profile
            .thermal_target_c
            .is_some_and(|target| !(90..=125).contains(&target))
    {
        return Err(ProfileIssue::Invalid);
    }
    Ok(profile)
}

/// Resolve a per-game schema-3 profile against `global_raw`, applying only the
/// overridden zones (`P06a.06`). Never migrates unsupported versions.
pub(super) fn resolve_game_profile(
    global_raw: &Value,
    game_raw: Option<&Value>,
) -> Result<ResolvedGameProfile, ProfileIssue> {
    let Some(raw) = game_raw else {
        return Ok(ResolvedGameProfile {
            profile: parse_profile(global_raw)?,
            overrides: ZoneOverrides::default(),
            inferred: false,
        });
    };
    check_schema_version(raw)?;
    let mut flags = [false; 3];
    let inferred = !OVERRIDE_FLAGS.iter().any(|&key| raw.get(key).is_some());
    if inferred {
        for zone in ProfileZone::ALL {
            let idx = zone.index();
            flags[idx] = ZONE_KEYS[idx].iter().any(|&key| {
                raw.get(key).is_some_and(|value| {
                    let reference = global_raw.get(key).unwrap_or(&Value::Bool(false));
                    if let (Some(a), Some(b)) = (value.as_f64(), reference.as_f64()) {
                        a != b
                    } else {
                        value != reference
                    }
                })
            });
        }
        if !flags.iter().any(|&flag| flag) {
            flags[ProfileZone::Lsfg.index()] = true;
        }
    } else {
        for (idx, key) in OVERRIDE_FLAGS.into_iter().enumerate() {
            if let Some(value) = raw.get(key) {
                flags[idx] = value.as_bool().ok_or(ProfileIssue::Invalid)?;
            }
        }
    }
    let mut merged = global_raw.clone();
    for (idx, keys) in ZONE_KEYS.iter().enumerate() {
        if flags[idx] {
            for &key in *keys {
                if let Some(value) = raw.get(key) {
                    merged[key] = value.clone();
                }
            }
        }
    }
    Ok(ResolvedGameProfile {
        profile: parse_profile(&merged)?,
        overrides: ZoneOverrides::from_array(flags),
        inferred,
    })
}

// ---- P06d.06: Expiring layer telemetry reports (strictly read-only) ----

/// Live Vulkan implicit layer telemetry report for one game.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(super) struct LayerTelemetryReport {
    pub app_id: String,
    pub native_fps: f64,
    pub output_fps: f64,
    pub render_width: u32,
    pub render_height: u32,
    pub output_width: u32,
    pub output_height: u32,
    pub fg_active: bool,
    pub sgsr_active: bool,
    pub passthrough_active: bool,
    pub vela_detected: bool,
    pub vela_yielded_sgsr: bool,
    pub output_frametime_p95_ms: f64,
}

/// Freshness state of a previously loaded live telemetry sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SampleFreshness {
    Live,
    Stale,
}

/// Live telemetry sample bound to a monotonic expiration deadline so frozen FPS
/// readings automatically transition to stale (`P06d.06`).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct TelemetrySample {
    pub report: LayerTelemetryReport,
    pub expires_at: Instant,
}

impl TelemetrySample {
    pub(super) fn freshness_at(&self, now: Instant) -> SampleFreshness {
        if now < self.expires_at {
            SampleFreshness::Live
        } else {
            SampleFreshness::Stale
        }
    }

    /// Returns `(native_fps, output_fps)` ONLY while the sample is live.
    /// Expired samples return `None` so frozen FPS is never shown as live.
    pub(super) fn live_fps_at(&self, now: Instant) -> Option<(f64, f64)> {
        (self.freshness_at(now) == SampleFreshness::Live)
            .then_some((self.report.native_fps, self.report.output_fps))
    }

    pub(super) fn status_notice_at(&self, now: Instant) -> Option<&'static str> {
        (self.freshness_at(now) == SampleFreshness::Stale)
            .then(|| t!("Frame data expired. Refresh for a new sample."))
    }
}

/// Result of evaluating a layer telemetry report (`P06d.06`).
#[derive(Clone, Debug, PartialEq)]
pub(super) enum TelemetryStatus {
    Live {
        report: LayerTelemetryReport,
        age: Duration,
        remaining: Duration,
    },
    /// Report file exists for this game but has exceeded `TELEMETRY_FRESH_WINDOW`.
    /// Frozen FPS values are intentionally withheld from live display.
    Stale {
        app_id: u32,
        expired_for: Duration,
        notice: &'static str,
    },
    /// No valid telemetry report exists for this game.
    Missing {
        app_id: u32,
        notice: &'static str,
    },
}

impl TelemetryStatus {
    pub(super) fn is_live(&self) -> bool {
        matches!(self, Self::Live { .. })
    }

    pub(super) fn is_stale(&self) -> bool {
        matches!(self, Self::Stale { .. })
    }

    /// Live `(native_fps, output_fps)` pair; returns `None` when stale or missing.
    pub(super) fn live_fps(&self) -> Option<(f64, f64)> {
        match self {
            Self::Live { report, .. } => Some((report.native_fps, report.output_fps)),
            Self::Stale { .. } | Self::Missing { .. } => None,
        }
    }

    pub(super) fn into_sample(self, now: Instant) -> Option<TelemetrySample> {
        match self {
            Self::Live {
                report, remaining, ..
            } => Some(TelemetrySample {
                report,
                expires_at: now + remaining,
            }),
            Self::Stale { .. } | Self::Missing { .. } => None,
        }
    }
}

fn validate_telemetry_report(app_id: u32, raw: &Value) -> Option<LayerTelemetryReport> {
    if app_id == 0 {
        return None;
    }
    let report: LayerTelemetryReport = serde_json::from_value(raw.clone()).ok()?;
    if report.app_id != app_id.to_string() {
        return None;
    }
    if ![
        report.native_fps,
        report.output_fps,
        report.output_frametime_p95_ms,
    ]
    .iter()
    .all(|v| v.is_finite() && (0.0..=100_000.0).contains(v))
    {
        return None;
    }
    if ![
        report.render_width,
        report.render_height,
        report.output_width,
        report.output_height,
    ]
    .iter()
    .all(|v| (1..=32_768).contains(v))
    {
        return None;
    }
    Some(report)
}

/// Classify a decoded telemetry JSON payload against its file modification time
/// and current wall-clock time (`P06d.06`).
pub(super) fn evaluate_telemetry_report(
    app_id: u32,
    raw: &Value,
    modified: SystemTime,
    now: SystemTime,
) -> TelemetryStatus {
    let Some(report) = validate_telemetry_report(app_id, raw) else {
        return TelemetryStatus::Missing {
            app_id,
            notice: t!("No recent frame data for this game."),
        };
    };
    let Ok(age) = now.duration_since(modified) else {
        // Future timestamp (clock skew or spoofed mtime) -> fail closed as stale.
        return TelemetryStatus::Stale {
            app_id,
            expired_for: Duration::ZERO,
            notice: t!("Frame data expired. Refresh for a new sample."),
        };
    };
    if let Some(remaining) = TELEMETRY_FRESH_WINDOW.checked_sub(age)
        && !remaining.is_zero()
    {
        TelemetryStatus::Live {
            report,
            age,
            remaining,
        }
    } else {
        TelemetryStatus::Stale {
            app_id,
            expired_for: age.saturating_sub(TELEMETRY_FRESH_WINDOW),
            notice: t!("Frame data expired. Refresh for a new sample."),
        }
    }
}

/// Strictly read-only confined JSON reader. Rejects traversal segments,
/// symlinks/reparse points, non-regular files, and files exceeding `MAX_FILE_BYTES`.
/// Never creates directories or mutates files on disk.
fn read_json_readonly(root: &Path, parts: &[&str]) -> Result<(Value, SystemTime), ProfileIssue> {
    let mut current = root.to_path_buf();
    let root_meta = fs::symlink_metadata(&current).map_err(map_io_issue)?;
    if local::is_symlink_or_reparse(&root_meta) || !root_meta.is_dir() {
        return Err(ProfileIssue::Unreadable);
    }
    for (idx, &part) in parts.iter().enumerate() {
        if part.is_empty()
            || part.contains('/')
            || part.contains('\\')
            || matches!(part, "." | "..")
        {
            return Err(ProfileIssue::Invalid);
        }
        current.push(part);
        let meta = fs::symlink_metadata(&current).map_err(map_io_issue)?;
        if local::is_symlink_or_reparse(&meta) {
            return Err(ProfileIssue::Unreadable);
        }
        let is_last = idx + 1 == parts.len();
        if is_last {
            if !meta.is_file() {
                return Err(ProfileIssue::Invalid);
            }
            if meta.len() > MAX_FILE_BYTES {
                return Err(ProfileIssue::Invalid);
            }
        } else if !meta.is_dir() {
            return Err(ProfileIssue::Unreadable);
        }
    }
    let file = File::open(&current).map_err(map_io_issue)?;
    let meta = file.metadata().map_err(map_io_issue)?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return Err(ProfileIssue::Invalid);
    }
    let mut buffer = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut buffer)
        .map_err(map_io_issue)?;
    if buffer.len() as u64 > MAX_FILE_BYTES {
        return Err(ProfileIssue::Invalid);
    }
    let parsed: Value = serde_json::from_slice(&buffer).map_err(|_| ProfileIssue::Invalid)?;
    let modified = meta.modified().map_err(map_io_issue)?;
    Ok((parsed, modified))
}

fn map_io_issue(err: io::Error) -> ProfileIssue {
    if err.kind() == io::ErrorKind::NotFound {
        ProfileIssue::Missing
    } else {
        ProfileIssue::Unreadable
    }
}

/// Read the latest per-game layer telemetry report strictly read-only (`P06d.06`).
///
/// Checks user cache, user runtime dir, and `/tmp/lsfg-sgsr-live` in order.
/// Prefers any live report; if only stale report(s) exist, returns `Stale`
/// instead of silently showing frozen FPS as live. Never mutates Vela or LSFG files.
pub(super) fn read_telemetry_readonly(
    home: &Path,
    runtime: Option<&Path>,
    app_id: u32,
    now: SystemTime,
) -> TelemetryStatus {
    if app_id == 0 {
        return TelemetryStatus::Missing {
            app_id,
            notice: t!("No recent frame data for this game."),
        };
    }
    let filename = format!("status-{app_id}.json");
    let mut first_stale: Option<TelemetryStatus> = None;

    let mut probe = |root: &Path, parts: &[&str]| -> Option<TelemetryStatus> {
        let (value, modified) = read_json_readonly(root, parts).ok()?;
        let status = evaluate_telemetry_report(app_id, &value, modified, now);
        match status {
            TelemetryStatus::Live { .. } => Some(status),
            TelemetryStatus::Stale { .. } => {
                if first_stale.is_none() {
                    first_stale = Some(status);
                }
                None
            }
            TelemetryStatus::Missing { .. } => None,
        }
    };

    if let Some(live) = probe(home, &[".cache", "lsfg-vk-sgsr", "live", &filename]) {
        return live;
    }
    if let Some(runtime_dir) = runtime.filter(|path| path.is_absolute())
        && let Some(live) = probe(runtime_dir, &["lsfg-vk-sgsr", "live", &filename])
    {
        return live;
    }
    if let Some(live) = probe(Path::new("/tmp"), &["lsfg-sgsr-live", &filename]) {
        return live;
    }

    first_stale.unwrap_or_else(|| TelemetryStatus::Missing {
        app_id,
        notice: t!("No recent frame data for this game."),
    })
}

// ---- P06a.08: UI language sync ----

/// UI locales supported by the LSFG-VK + SGSR plugin panel (`P06a.08`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LsfgUiLocale {
    ZhCn,
    EnUs,
    JaJp,
    RuRu,
    FrFr,
    EsEs,
}

impl LsfgUiLocale {
    pub(super) fn from_aurora_lang(lang: i18n::Lang) -> Self {
        match lang {
            i18n::Lang::SimplifiedChinese => Self::ZhCn,
            i18n::Lang::English => Self::EnUs,
            i18n::Lang::Russian => Self::RuRu,
            i18n::Lang::French => Self::FrFr,
            i18n::Lang::Spanish => Self::EsEs,
        }
    }

    pub(super) fn from_plugin_tag(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > 32 || trimmed.chars().any(char::is_control) {
            return None;
        }
        let lower = trimmed.to_ascii_lowercase();
        let primary = lower.split(['.', '@']).next()?;
        let mut parts = primary.split(['-', '_']);
        match parts.next()? {
            "zh" | "schinese" => match parts.next() {
                None | Some("cn" | "hans" | "chs" | "sg") => Some(Self::ZhCn),
                _ => None,
            },
            "en" | "english" => Some(Self::EnUs),
            "ja" | "jp" | "japanese" => Some(Self::JaJp),
            "ru" | "russian" => Some(Self::RuRu),
            "fr" | "french" => Some(Self::FrFr),
            "es" | "spanish" => Some(Self::EsEs),
            _ => None,
        }
    }

    pub(super) fn plugin_code(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::EnUs => "en-US",
            Self::JaJp => "ja-JP",
            Self::RuRu => "ru-RU",
            Self::FrFr => "fr-FR",
            Self::EsEs => "es-ES",
        }
    }
}

/// Tracks synchronization between Aurora's active UI language and the LSFG-VK +
/// SGSR plugin panel (`P06a.08`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LocaleSyncState {
    pub aurora_locale: LsfgUiLocale,
    pub plugin_locale: Option<LsfgUiLocale>,
    pub manual_override: Option<LsfgUiLocale>,
}

impl LocaleSyncState {
    pub(super) fn new(aurora_lang: i18n::Lang) -> Self {
        Self {
            aurora_locale: LsfgUiLocale::from_aurora_lang(aurora_lang),
            plugin_locale: None,
            manual_override: None,
        }
    }

    pub(super) fn effective_locale(&self) -> LsfgUiLocale {
        self.manual_override.unwrap_or(self.aurora_locale)
    }

    pub(super) fn needs_sync(&self) -> bool {
        self.plugin_locale != Some(self.effective_locale())
    }

    pub(super) fn apply_aurora_lang(&mut self, aurora_lang: i18n::Lang) -> bool {
        self.aurora_locale = LsfgUiLocale::from_aurora_lang(aurora_lang);
        self.needs_sync()
    }

    pub(super) fn set_manual_override(&mut self, locale: Option<LsfgUiLocale>) -> bool {
        self.manual_override = locale;
        self.needs_sync()
    }

    pub(super) fn mark_synced(&mut self, locale: LsfgUiLocale) {
        self.plugin_locale = Some(locale);
    }
}

// ---- P06a.09: DLL rescan state handling ----

/// Lifecycle state for read-only `Lossless.dll` rescanning (`P06a.09`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum DllScanState {
    #[default]
    NotScanned,
    Scanning {
        started_at: Instant,
    },
    Found {
        path: PathBuf,
        file_size: u64,
        scanned_at: Instant,
    },
    NotFound {
        scanned_at: Instant,
    },
    Error {
        reason: String,
        scanned_at: Instant,
    },
}

/// Reason a new DLL rescan request was throttled or rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DllRescanBlocked {
    AlreadyScanning,
    CooldownActive { remaining: Duration },
}

/// Deterministic tracker for `Lossless.dll` rescan transitions (`P06a.09`).
#[derive(Clone, Debug, Default)]
pub(super) struct DllRescanTracker {
    state: DllScanState,
    last_completed: Option<Instant>,
}

impl DllRescanTracker {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn state(&self) -> &DllScanState {
        &self.state
    }

    pub(super) fn begin_rescan(&mut self, now: Instant) -> Result<(), DllRescanBlocked> {
        if matches!(self.state, DllScanState::Scanning { .. }) {
            return Err(DllRescanBlocked::AlreadyScanning);
        }
        if let Some(prev) = self.last_completed {
            let elapsed = now.saturating_duration_since(prev);
            if elapsed < DLL_RESCAN_COOLDOWN {
                return Err(DllRescanBlocked::CooldownActive {
                    remaining: DLL_RESCAN_COOLDOWN - elapsed,
                });
            }
        }
        self.state = DllScanState::Scanning { started_at: now };
        Ok(())
    }

    pub(super) fn finish_rescan(&mut self, result: DllScanState, completed_at: Instant) {
        self.state = result;
        self.last_completed = Some(completed_at);
    }
}

/// Strictly read-only scan of candidate `Lossless.dll` paths (`P06a.09`).
///
/// Rejects symlinks/reparse points, non-regular files, wrong filenames, and
/// undersized stub files (`< MIN_DLL_BYTES`). Never modifies or creates files.
pub(super) fn scan_dll_candidates_readonly(candidates: &[PathBuf], now: Instant) -> DllScanState {
    for path in candidates {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.eq_ignore_ascii_case("Lossless.dll") {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(path) else {
            continue;
        };
        if local::is_symlink_or_reparse(&meta) || !meta.is_file() || meta.len() < MIN_DLL_BYTES {
            continue;
        }
        return DllScanState::Found {
            path: path.clone(),
            file_size: meta.len(),
            scanned_at: now,
        };
    }
    DllScanState::NotFound { scanned_at: now }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_global_json() -> Value {
        json!({
            "schema_version": 3,
            "fg_enabled": true,
            "fg_backend": "lsfg",
            "odin_model": "r1",
            "multiplier": 2,
            "performance_mode": false,
            "fp16_enabled": true,
            "flow_scale": 0.75,
            "passthrough_only": false,
            "uncapped_present": false,
            "smooth_divisor_pacing": false,
            "low_latency_pacing": false,
            "phase_fifo_pacing": false,
            "sgsr_enabled": true,
            "sgsr_sharpness": 1.2,
            "scale_mode": "720p",
            "pipeline_order": "pre_fg",
            "sgsr_edge_dir": true,
            "vela_override_sgsr": false,
            "cpu_boost_enabled": false,
            "steam_tamer_enabled": true,
            "thermal_target_c": 95
        })
    }

    fn sample_telemetry_json(app_id: u32) -> Value {
        json!({
            "app_id": app_id.to_string(),
            "native_fps": 30.0,
            "output_fps": 60.0,
            "render_width": 1280,
            "render_height": 720,
            "output_width": 1920,
            "output_height": 1080,
            "fg_active": true,
            "sgsr_active": true,
            "passthrough_active": false,
            "vela_detected": true,
            "vela_yielded_sgsr": false,
            "output_frametime_p95_ms": 16.8
        })
    }

    #[test]
    fn p06a_06_zone_overrides_isolate_lsfg_sgsr_and_optimization_sections() {
        let global_raw = sample_global_json();
        let global = parse_profile(&global_raw).unwrap();

        // Explicit per-zone flags: override SGSR only, keep LSFG and Optimization global.
        let game_raw = json!({
            "schema_version": 3,
            "override_lsfg": false,
            "override_sgsr": true,
            "override_opt": false,
            "multiplier": 4,
            "fg_backend": "odin",
            "scale_mode": "810p",
            "sgsr_sharpness": 1.8,
            "cpu_boost_enabled": true,
            "thermal_target_c": null
        });
        let mut resolved = resolve_game_profile(&global_raw, Some(&game_raw)).unwrap();
        assert!(!resolved.inferred);
        assert_eq!(resolved.overrides.as_array(), [false, true, false]);
        assert!(resolved.inference_note().is_none());
        // LSFG stayed global:
        assert_eq!(resolved.profile.multiplier, 2);
        assert_eq!(resolved.profile.fg_backend, "lsfg");
        // SGSR used per-game override:
        assert_eq!(resolved.profile.scale_mode, "810p");
        assert_eq!(resolved.profile.sgsr_sharpness, 1.8);
        // Optimization stayed global:
        assert!(!resolved.profile.cpu_boost_enabled);
        assert_eq!(resolved.profile.thermal_target_c, Some(95));

        // Toggling SGSR override off restores global SGSR values immediately.
        resolved.set_zone_override(&global, ProfileZone::Sgsr, false);
        assert!(!resolved.overrides.any_overridden());
        assert_eq!(resolved.profile.scale_mode, global.scale_mode);
        assert_eq!(resolved.profile.sgsr_sharpness, global.sgsr_sharpness);

        // Legacy schema-3 file without override_* flags infers changed zones read-only.
        let legacy_game = json!({
            "schema_version": 3,
            "cpu_boost_enabled": true
        });
        let inferred = resolve_game_profile(&global_raw, Some(&legacy_game)).unwrap();
        assert!(inferred.inferred);
        assert_eq!(inferred.overrides.as_array(), [false, false, true]);
        assert!(inferred.inference_note().is_some());
        assert!(inferred.profile.cpu_boost_enabled);

        // Unsupported schema versions fail closed without migration.
        assert_eq!(
            resolve_game_profile(&global_raw, Some(&json!({"schema_version": 2}))),
            Err(ProfileIssue::UnsupportedVersion)
        );
    }

    #[test]
    fn p06a_07_config_reset_restores_single_zone_game_or_global_defaults() {
        let global_raw = sample_global_json();
        let global = parse_profile(&global_raw).unwrap();
        let game_raw = json!({
            "schema_version": 3,
            "override_lsfg": true,
            "override_sgsr": true,
            "override_opt": true,
            "multiplier": 3,
            "scale_mode": "900p",
            "cpu_boost_enabled": true,
            "thermal_target_c": 100
        });
        let mut resolved = resolve_game_profile(&global_raw, Some(&game_raw)).unwrap();
        assert_eq!(resolved.overrides.as_array(), [true, true, true]);

        // Resetting only LSFG restores LSFG fields while keeping SGSR and Optimization overrides.
        resolved.reset_zone_to_global(&global, ProfileZone::Lsfg);
        assert_eq!(resolved.overrides.as_array(), [false, true, true]);
        assert_eq!(resolved.profile.multiplier, global.multiplier);
        assert_eq!(resolved.profile.scale_mode, "900p");
        assert!(resolved.profile.cpu_boost_enabled);

        // Full game reset clears all zone overrides and restores global settings.
        resolved.reset_all_to_global(&global);
        assert!(!resolved.overrides.any_overridden());
        assert_eq!(resolved.profile, global);

        // Global factory reset is safe, off-by-default, and direct-scanout friendly.
        let factory = default_global_profile();
        assert!(!factory.fg_enabled);
        assert!(!factory.sgsr_enabled);
        assert_eq!(factory.multiplier, 2);
        assert!(!factory.vela_override_sgsr);
        assert_eq!(factory.thermal_target_c, None);
    }

    #[test]
    fn p06a_08_ui_language_sync_tracks_aurora_locale_and_manual_overrides() {
        let mut sync = LocaleSyncState::new(i18n::Lang::SimplifiedChinese);
        assert_eq!(sync.effective_locale(), LsfgUiLocale::ZhCn);
        assert_eq!(sync.effective_locale().plugin_code(), "zh-CN");
        assert!(sync.needs_sync());

        sync.mark_synced(LsfgUiLocale::ZhCn);
        assert!(!sync.needs_sync());

        // Switching Aurora UI language marks sync needed again.
        assert!(sync.apply_aurora_lang(i18n::Lang::English));
        assert_eq!(sync.effective_locale(), LsfgUiLocale::EnUs);
        assert!(sync.needs_sync());
        sync.mark_synced(LsfgUiLocale::EnUs);
        assert!(!sync.needs_sync());

        // Manual plugin locale override takes precedence until cleared.
        assert!(sync.set_manual_override(Some(LsfgUiLocale::JaJp)));
        assert_eq!(sync.effective_locale().plugin_code(), "ja-JP");
        assert!(sync.needs_sync());
        sync.mark_synced(LsfgUiLocale::JaJp);
        assert!(!sync.needs_sync());

        // Clearing manual override reverts to Aurora's current language.
        assert!(sync.set_manual_override(None));
        assert_eq!(sync.effective_locale(), LsfgUiLocale::EnUs);

        // Tag normalization handles BCP 47 / POSIX / Steam tags and rejects malformed inputs.
        assert_eq!(
            LsfgUiLocale::from_plugin_tag("zh_CN.UTF-8"),
            Some(LsfgUiLocale::ZhCn)
        );
        assert_eq!(
            LsfgUiLocale::from_plugin_tag("schinese"),
            Some(LsfgUiLocale::ZhCn)
        );
        assert_eq!(
            LsfgUiLocale::from_plugin_tag("en-US"),
            Some(LsfgUiLocale::EnUs)
        );
        assert_eq!(LsfgUiLocale::from_plugin_tag("zh\nCN"), None);
        assert_eq!(LsfgUiLocale::from_plugin_tag(""), None);
    }

    #[test]
    fn p06a_09_dll_rescan_state_machine_enforces_cooldown_and_read_only_validation() {
        let tmp = tempfile::tempdir().unwrap();
        let valid_dll = tmp.path().join("Lossless.dll");
        let stub_dll = tmp.path().join("sub").join("Lossless.dll");
        fs::create_dir_all(stub_dll.parent().unwrap()).unwrap();
        fs::write(&stub_dll, b"too-small").unwrap();
        let wrong_name = tmp.path().join("other.dll");
        fs::write(&wrong_name, vec![0x90u8; 4096]).unwrap();

        let t0 = Instant::now();
        let mut tracker = DllRescanTracker::new();
        assert_eq!(tracker.state(), &DllScanState::NotScanned);

        // First scan finds nothing because stub is too small and wrong_name is ignored.
        tracker.begin_rescan(t0).unwrap();
        assert_eq!(
            tracker.begin_rescan(t0),
            Err(DllRescanBlocked::AlreadyScanning)
        );
        let first = scan_dll_candidates_readonly(&[wrong_name.clone(), stub_dll.clone()], t0);
        assert_eq!(first, DllScanState::NotFound { scanned_at: t0 });
        tracker.finish_rescan(first, t0);

        // Cooldown prevents immediate rescan spam.
        assert!(matches!(
            tracker.begin_rescan(t0 + Duration::from_secs(1)),
            Err(DllRescanBlocked::CooldownActive { .. })
        ));

        // After cooldown elapses and a valid Lossless.dll is present, rescan finds it read-only.
        let payload = vec![0x4du8; 4096];
        fs::write(&valid_dll, &payload).unwrap();
        let t1 = t0 + DLL_RESCAN_COOLDOWN;
        tracker.begin_rescan(t1).unwrap();
        let second =
            scan_dll_candidates_readonly(&[stub_dll, valid_dll.clone()], t1);
        assert_eq!(
            second,
            DllScanState::Found {
                path: valid_dll.clone(),
                file_size: 4096,
                scanned_at: t1,
            }
        );
        tracker.finish_rescan(second, t1);
        assert_eq!(fs::read(&valid_dll).unwrap(), payload);
    }

    #[test]
    fn p06d_06_stale_telemetry_is_marked_stale_and_never_mutates_vela_files() {
        let now = SystemTime::now();
        let raw = sample_telemetry_json(70300);

        // 1. Fresh report is Live and exposes native/output FPS.
        let live = evaluate_telemetry_report(70300, &raw, now - Duration::from_secs(1), now);
        assert!(live.is_live());
        assert!(!live.is_stale());
        assert_eq!(live.live_fps(), Some((30.0, 60.0)));

        // Sample automatically expires once its monotonic deadline passes (never shows frozen FPS).
        let t0 = Instant::now();
        let sample = live.into_sample(t0).expect("live status should yield sample");
        assert_eq!(sample.freshness_at(t0), SampleFreshness::Live);
        assert_eq!(sample.live_fps_at(t0), Some((30.0, 60.0)));
        assert!(sample.status_notice_at(t0).is_none());
        let after_expiry = t0 + TELEMETRY_FRESH_WINDOW + Duration::from_millis(1);
        assert_eq!(sample.freshness_at(after_expiry), SampleFreshness::Stale);
        assert_eq!(sample.live_fps_at(after_expiry), None);
        assert_eq!(
            sample.status_notice_at(after_expiry),
            Some(t!("Frame data expired. Refresh for a new sample."))
        );

        // 2. Expired report on disk is explicitly marked Stale and withholds frozen FPS.
        let stale = evaluate_telemetry_report(
            70300,
            &raw,
            now - TELEMETRY_FRESH_WINDOW - Duration::from_secs(2),
            now,
        );
        assert!(stale.is_stale());
        assert!(!stale.is_live());
        assert_eq!(stale.live_fps(), None);
        assert!(matches!(
            stale,
            TelemetryStatus::Stale {
                app_id: 70300,
                notice,
                ..
            } if notice == t!("Frame data expired. Refresh for a new sample.")
        ));

        // 3. Future-timestamped report fails closed as Stale (never treated as live).
        let future = evaluate_telemetry_report(70300, &raw, now + Duration::from_secs(10), now);
        assert!(future.is_stale());
        assert_eq!(future.live_fps(), None);

        // 4. Mismatched app_id or invalid units fail closed as Missing.
        let wrong_app = evaluate_telemetry_report(553420, &raw, now, now);
        assert!(matches!(wrong_app, TelemetryStatus::Missing { app_id: 553420, .. }));
        assert_eq!(wrong_app.live_fps(), None);

        // 5. Reading telemetry from disk NEVER mutates Vela or LSFG config files.
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let vela_dir = home.join(".config").join("vela");
        let lsfg_cfg_dir = home.join(".config").join("lsfg-vk-sgsr");
        let live_dir = home.join(".cache").join("lsfg-vk-sgsr").join("live");
        fs::create_dir_all(&vela_dir).unwrap();
        fs::create_dir_all(&lsfg_cfg_dir).unwrap();
        fs::create_dir_all(&live_dir).unwrap();

        let vela_cfg = vela_dir.join("config.json");
        let vela_bytes = br#"{"service":"vela","read_only_sentinel":true}"#;
        fs::write(&vela_cfg, vela_bytes).unwrap();

        let lsfg_global = lsfg_cfg_dir.join("global.json");
        let lsfg_bytes = serde_json::to_vec(&sample_global_json()).unwrap();
        fs::write(&lsfg_global, &lsfg_bytes).unwrap();

        let status_path = live_dir.join("status-70300.json");
        let status_bytes = serde_json::to_vec(&raw).unwrap();
        fs::write(&status_path, &status_bytes).unwrap();

        // Reading at `now` sees a fresh report; reading at `now + 10s` marks it Stale.
        let fresh_disk = read_telemetry_readonly(home, None, 70300, SystemTime::now());
        assert!(fresh_disk.is_live());
        let stale_disk = read_telemetry_readonly(
            home,
            None,
            70300,
            SystemTime::now() + TELEMETRY_FRESH_WINDOW + Duration::from_secs(5),
        );
        assert!(stale_disk.is_stale());
        assert_eq!(stale_disk.live_fps(), None);

        // Verify Vela config, LSFG config, and telemetry files are 100% untouched.
        assert_eq!(fs::read(&vela_cfg).unwrap(), vela_bytes);
        assert_eq!(fs::read(&lsfg_global).unwrap(), lsfg_bytes);
        assert_eq!(fs::read(&status_path).unwrap(), status_bytes);
    }
}
