//! Read-only frame-generation inventory, launch intent and layer-reported metrics.
//! A configured multiplier or installed manifest is never proof of presented frames.
//! Scanout eligibility is not compositor/DRM feedback.

use i18n::t;
use std::path::PathBuf;

#[cfg(any(test, target_os = "linux"))]
mod layer_sample;
#[cfg(any(test, target_os = "linux"))]
pub(crate) use layer_sample::measured_layer_mfps;
#[cfg(target_os = "linux")]
pub(crate) use layer_sample::read_layer_status_bytes;
#[cfg(test)]
use layer_sample::{local_user_private_group, trusted_mode};

/// Default LSFG-VK frame multiplier when `ENABLE_LSFG_VK=1` is set without `LSFG_MULTIPLIER`.
pub(crate) const DEFAULT_LSFG_MULTIPLIER: u8 = 2;
/// Minimum valid frame-generation multiplier (`1` means no multiplication).
pub(crate) const MIN_LSFG_MULTIPLIER: u8 = 2;
/// Upper bound to which oversized `LSFG_MULTIPLIER` values are safely clamped.
pub(crate) const MAX_LSFG_MULTIPLIER: u8 = 4;

const REL_CLI_PATH: &str = ".local/bin/lsfg-vk-arm64-cli";
const USER_LAYER_DIR: &str = ".local/share/vulkan/implicit_layer.d";
const USER_LAYERS: [(&str, &str); 6] = [
    ("LSFG-VK", "VkLayer_LSFGVK_ARM64_frame_generation.json"),
    ("LSFG-SGSR", "VkLayer_LSFG_SGSR.json"),
    ("MAKO", "VkLayer_MAKO_render.json"),
    ("Vela NPU", "VkLayer_VELA_npu.json"),
    ("Vela SR", "VkLayer_VELA_npu_20_sr.json"),
    ("Aurora overlay", "VkLayer_aurora_overlay.json"),
];
const SYSTEM_LAYER_PATH: &str = "/usr/share/vulkan/implicit_layer.d/VkLayer_LS_frame_generation.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FrameGenBackend {
    #[default]
    None,
    LsfgVk,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum FrameGenState {
    #[default]
    NotRequested,
    InstalledInactive,
    Requested {
        multiplier: u8,
        present_mode: Option<String>,
    },
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FrameGenSnapshot {
    pub backend: FrameGenBackend,
    pub state: FrameGenState,
    pub cli_path: Option<PathBuf>,
    pub layer_manifest: Option<PathBuf>,
    /// Configuration hint only: the detected session request does not itself
    /// exclude scanout. Actual direct scanout requires independent feedback.
    pub direct_scanout_preserved: bool,
    pub installed_layers: Vec<&'static str>,
    pub(super) launch: Option<(model::AppId, u64)>,
    pub report: Option<(std::time::SystemTime, LayerReport)>,
}

impl Default for FrameGenSnapshot {
    fn default() -> Self {
        Self {
            backend: FrameGenBackend::None,
            state: FrameGenState::NotRequested,
            cli_path: None,
            layer_manifest: None,
            direct_scanout_preserved: true,
            installed_layers: Vec::new(),
            launch: None,
            report: None,
        }
    }
}

/// Pure, owned environment snapshot for deterministic read-only LSFG-VK detection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FrameGenEnv {
    pub enable_lsfg_vk: Option<String>,
    pub multiplier: Option<String>,
    pub present_mode: Option<String>,
}

impl FrameGenEnv {
    /// Capture LSFG-VK environment variables strictly read-only from the current process.
    pub(crate) fn from_process_env() -> Self {
        let get = |key: &str| std::env::var(key).ok();
        let disabled = is_env_flag_enabled(get("DISABLE_LSFG_VK").as_deref());
        Self {
            enable_lsfg_vk: if disabled {
                None
            } else {
                get("ENABLE_LSFG_VK").or_else(|| get("ENABLE_LSFG"))
            },
            multiplier: get("LSFG_MULTIPLIER"),
            present_mode: get("LSFG_PRESENT_MODE").or_else(|| get("LSFG_VK_PRESENT_MODE")),
        }
    }
}

fn is_env_flag_enabled(raw: Option<&str>) -> bool {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    matches!(
        val.to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Parse and validate `LSFG_MULTIPLIER`.
///
/// - `None` or blank defaults to `DEFAULT_LSFG_MULTIPLIER` (`2`).
/// - Values `2..=4` are accepted verbatim.
/// - Values `> 4` are clamped to `MAX_LSFG_MULTIPLIER` (`4`).
/// - `0`, `1`, negative, or non-numeric strings are rejected (`None`).
pub(crate) fn parse_lsfg_multiplier(raw: Option<&str>) -> Option<u8> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Some(DEFAULT_LSFG_MULTIPLIER);
    };
    let parsed = trimmed.parse::<u16>().ok()?;
    if parsed < u16::from(MIN_LSFG_MULTIPLIER) {
        return None;
    }
    let clamped = parsed.min(u16::from(MAX_LSFG_MULTIPLIER));
    Some(clamped as u8)
}

fn sanitize_present_mode(raw: Option<&str>) -> Option<String> {
    let trimmed = raw.map(str::trim).filter(|s| !s.is_empty())?;
    if trimmed.len() > 32
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

fn detect_framegen_with_paths(
    cli_path: Option<PathBuf>,
    layer_manifest: Option<PathBuf>,
    env: &FrameGenEnv,
) -> FrameGenSnapshot {
    let installed = cli_path.is_some() || layer_manifest.is_some();
    let requested = is_env_flag_enabled(env.enable_lsfg_vk.as_deref());
    let state = match (installed, requested, layer_manifest.is_some()) {
        (_, true, false) => FrameGenState::Unavailable,
        (true, true, true) => match parse_lsfg_multiplier(env.multiplier.as_deref()) {
            Some(multiplier) => FrameGenState::Requested {
                multiplier,
                present_mode: sanitize_present_mode(env.present_mode.as_deref()),
            },
            None => FrameGenState::InstalledInactive,
        },
        (true, false, _) => FrameGenState::InstalledInactive,
        _ => FrameGenState::NotRequested,
    };
    FrameGenSnapshot {
        backend: if installed { FrameGenBackend::LsfgVk } else { FrameGenBackend::None },
        direct_scanout_preserved: !matches!(state, FrameGenState::Requested { .. }),
        state,
        cli_path,
        layer_manifest,
        ..Default::default()
    }
}

/// Pure, testable probe classifying frame-generation & direct-scanout safety from
/// installation booleans and environment values.
#[cfg(test)]
pub(crate) fn detect_framegen_from(
    cli_exists: bool,
    layer_exists: bool,
    env: &FrameGenEnv,
) -> FrameGenSnapshot {
    let cli_path = cli_exists.then(|| PathBuf::from(format!("~/{REL_CLI_PATH}")));
    let layer_manifest = layer_exists.then(|| PathBuf::from(SYSTEM_LAYER_PATH));
    detect_framegen_with_paths(cli_path, layer_manifest, env)
}

fn home_dir_readonly() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        return Some(PathBuf::from(home));
    }
    directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf())
}

fn existing_file(path: PathBuf) -> Option<PathBuf> {
    std::fs::metadata(&path)
        .ok()
        .filter(|meta| meta.is_file())
        .map(|_| path)
}

fn probe_user_layers(
    home: Option<&std::path::Path>, mut inspect: impl FnMut(PathBuf) -> Option<PathBuf>,
) -> (Vec<&'static str>, Option<PathBuf>) {
    let mut installed = Vec::new();
    let mut fg_manifest = None;
    if let Some(home) = home {
        let dir = home.join(USER_LAYER_DIR);
        for (index, (label, name)) in USER_LAYERS.into_iter().enumerate() {
            if let Some(path) = inspect(dir.join(name)) {
                installed.push(label);
                // MAKO/Vela/overlay alone are not LSFG frame-generation support.
                if index < 2 && fg_manifest.is_none() { fg_manifest = Some(path); }
            }
        }
    }
    (installed, fg_manifest)
}

/// Live read-only probe for LSFG-VK binaries, Vulkan implicit layer manifests, and
/// active process environment variables. Never writes config files or activates frame-gen.
pub(crate) fn detect_framegen_live() -> FrameGenSnapshot {
    let home = home_dir_readonly();
    let cli_path = home
        .as_deref()
        .map(|h| h.join(REL_CLI_PATH))
        .and_then(existing_file);
    let (installed, fg_manifest) = probe_user_layers(home.as_deref(), existing_file);
    let layer = fg_manifest.or_else(|| existing_file(PathBuf::from(SYSTEM_LAYER_PATH)));
    let mut snapshot = detect_framegen_with_paths(cli_path, layer, &FrameGenEnv::from_process_env());
    snapshot.installed_layers = installed;
    snapshot
}

// The two producer backends have independent lifetime counters even with
// identical AppID, launch revision, multiplier and measured geometry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ProducerBackend {
    #[default]
    Unspecified, // legacy producer without this field
    Lsfg,
    Odin,
    Invalid,
}

/// LSFG's per-game status protocol (tools/odin3-layer-test.py). Output FPS
/// includes native frames; it is not the FPS of generated frames alone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct LayerReport {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    presentation: LayerPresentation,
    // Cache ownership is always the current launch; legacy producers also need a trusted file window.
    launch: (model::AppId, u64),
    legacy: bool,
    // Keep the remaining lifetime of the producer's timestamp on a
    // monotonic clock. A backward wall-clock step cannot extend a live read.
    sample_window: Option<(std::time::Instant, std::time::Instant)>,
    pub sgsr_active: Option<bool>,
    pub render_size: Option<(u32, u32)>,
    pub output_size: Option<(u32, u32)>,
    pub native_mfps: Option<u32>,
    pub output_mfps: Option<u32>,
    pub generated_count: Option<u64>,
    // Producer metadata is a continuity boundary, never a measured rate.
    producer_backend: ProducerBackend,
    producer_multiplier: Option<u64>,
}

impl LayerReport {
    #[cfg(any(test, target_os = "linux"))]
    pub(super) fn seal_sample(
        mut self,
        stamp: std::time::SystemTime,
        wall: std::time::SystemTime,
        now: std::time::Instant,
    ) -> Option<Self> {
        let remaining = HUD_MAX_AGE.checked_sub(wall.duration_since(stamp).ok()?)?;
        self.sample_window = Some((now, now.checked_add(remaining)?));
        Some(self)
    }

    fn fresh_at(self, stamp: std::time::SystemTime, wall: std::time::SystemTime,
        now: std::time::Instant) -> bool {
        wall.duration_since(stamp).is_ok_and(|age| age <= HUD_MAX_AGE)
            && match self.sample_window {
                Some((sampled, expires)) => sampled <= now && now <= expires,
                // In production only a successfully validated file read
                // can publish runtime measurements.
                None => cfg!(test),
            }
    }

    pub(super) fn upscale(self) -> crate::bigpicture::perf_hud_layout::UpscaleReadout {
        crate::bigpicture::perf_hud_layout::UpscaleReadout {
            active: self.sgsr_active, render: self.render_size, output: self.output_size,
        }
    }
}

#[cfg(any(test, target_os = "linux"))]
pub(super) fn parse_layer_report(raw: &[u8], launch: (model::AppId, u64)) -> Option<LayerReport> {
    let (app, revision) = launch;
    if !valid_launch(&launch) || raw.len() > 128 * 1024 { return None; }
    let report: serde_json::Value = serde_json::from_slice(raw).ok()?;
    let expected = app.to_string();
    if report.get("app_id")?.as_str()? != expected.as_str() { return None; }
    let producer_revision = report.get("launch_revision");
    if producer_revision.is_some_and(|value| value.as_u64() != Some(revision)) { return None; }
    let size = |width: &str, height: &str| {
        let dimension = |key: &str| {
            u32::try_from(report.get(key)?.as_u64()?).ok().filter(|&v| (1..=65535).contains(&v))
        };
        Some((dimension(width)?, dimension(height)?))
    };
    let rate = |key: &str| measured_layer_mfps(report.get(key)?.as_f64()?);
    let fg = report.get("fg_active").and_then(|v| v.as_bool()) == Some(true);
    // A still-loaded layer can be passing frames through. Its output FPS
    // remains a real measurement, but a retained generation counter is not
    // evidence of effective generation in bypass. Old producers omit the flag.
    let generating = fg && matches!(report.get("passthrough_active").map(|v| v.as_bool()),
        None | Some(Some(false)));
    let producer_backend = if generating {
        match report.get("fg_backend") {
            None => ProducerBackend::Unspecified,
            Some(v) => match v.as_str() {
                Some("lsfg") => ProducerBackend::Lsfg,
                Some("odin") => ProducerBackend::Odin,
                _ => ProducerBackend::Invalid,
            },
        }
    } else {
        ProducerBackend::Unspecified
    };
    let values = LayerReport {
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        presentation: if !fg {
            LayerPresentation::Inactive
        } else if generating {
            LayerPresentation::Generating
        } else {
            LayerPresentation::Passthrough
        },
        launch,
        legacy: producer_revision.is_none(),
        sample_window: None,
        sgsr_active: report.get("sgsr_active").and_then(|v| v.as_bool()),
        render_size: size("render_width", "render_height"),
        output_size: size("output_width", "output_height"),
        native_mfps: rate("native_fps"),
        output_mfps: if fg { rate("output_fps") } else { None },
        // An explicit unsupported/malformed backend cannot establish a
        // positive counter stream. Preserve a measured zero and the
        // independently measured native/output rates.
        generated_count: if generating {
            report.get("actual_gen_frames").and_then(|v| v.as_u64())
                .filter(|&n| n == 0 || producer_backend != ProducerBackend::Invalid)
        } else { None },
        producer_backend,
        producer_multiplier: if generating { report.get("multiplier").and_then(|v| v.as_u64()) } else { None },
    };
    (values.native_mfps.is_some() || values.output_mfps.is_some() || values.generated_count.is_some()
        || values.sgsr_active.is_some()).then_some(values)
}

/// A revisionless file can be accepted only from the current observation window.
/// Refuse its first wall-clock second: a coarse timestamp cannot distinguish two launches there.
#[cfg(any(test, target_os = "linux"))]
fn parse_current_file(raw: &[u8], launch: Launch, since: std::time::SystemTime,
    when: std::time::SystemTime, now: std::time::SystemTime) -> Option<LayerReport> {
    if when < since || now.duration_since(when).ok()? > HUD_MAX_AGE { return None; }
    let r = parse_layer_report(raw, launch)?;
    if r.legacy && when.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs()
        <= since.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() { return None; }
    Some(r)
}

impl FrameGenSnapshot {
    /// A cached sample is never carried across a revision or refreshed by repainting.
    #[cfg(test)]
    pub(super) fn measured_for(
        &self, launch: Option<(model::AppId, u64)>, now: std::time::SystemTime,
    ) -> Option<LayerReport> {
        self.measured_at(launch, now, std::time::Instant::now())
    }

    fn measured_at(
        &self, launch: Option<Launch>, wall: std::time::SystemTime, now: std::time::Instant,
    ) -> Option<LayerReport> {
        let required = launch.filter(valid_launch)?;
        let (recorded, report) = self.report?;
        (self.launch == Some(required) && report.launch == required
            && report.fresh_at(recorded, wall, now)).then_some(report)
    }

    /// Expiration is destructive: a clock correction or return to an old
    /// scope cannot resurrect a sample that the UI already rejected.
    #[cfg(test)]
    pub(super) fn take_current_readout(
        &mut self, launch: Option<(model::AppId, u64)>, now: std::time::SystemTime,
    ) -> Option<LayerReport> {
        let current = self.measured_for(launch, now);
        if current.is_none() { self.report = None; }
        current
    }

    // Unlike the standalone HUD fallback, the QAM must not attribute an
    // unversioned producer to a new visit or relaunch of the same AppID.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn take_qam_readout(
        &mut self, launch: Launch, since: std::time::SystemTime, wall: std::time::SystemTime,
    ) -> Option<(std::time::SystemTime, LayerReport)> {
        self.take_qam_readout_at(launch, since, wall, std::time::Instant::now())
    }

    pub(super) fn take_qam_readout_at(
        &mut self, launch: Launch, since: std::time::SystemTime, wall: std::time::SystemTime,
        now: std::time::Instant,
    ) -> Option<(std::time::SystemTime, LayerReport)> {
        let current = self.measured_at(Some(launch), wall, now).and_then(|report| {
            let (stamp, _) = self.report?;
            (!report.legacy && stamp > since).then_some((stamp, report))
        });
        if current.is_none() { self.report = None; }
        current
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CounterScope {
    launch: Launch,
    legacy: bool,
    producer_backend: ProducerBackend,
    producer_multiplier: Option<u64>,
    sgsr: Option<bool>,
    render: Option<(u32, u32)>,
    output: Option<(u32, u32)>,
}

impl From<LayerReport> for CounterScope {
    fn from(report: LayerReport) -> Self {
        Self {
            launch: report.launch,
            legacy: report.legacy,
            producer_backend: report.producer_backend,
            producer_multiplier: report.producer_multiplier,
            sgsr: report.sgsr_active,
            render: report.render_size,
            output: report.output_size,
        }
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LayerPresentation {
    #[default]
    Inactive,
    Generating,
    Passthrough,
    Paused,
}

/// Producer routing evidence for deciding whether to issue a fresh DRM read.
/// Even a first report can suggest a route change, but never proves scanout
/// or an advancing generation counter.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct QamPlaneLayer {
    presentation: LayerPresentation,
    scope: CounterScope,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl LayerReport {
    pub(super) fn qam_plane_layer(self) -> Option<QamPlaneLayer> {
        if self.presentation == LayerPresentation::Inactive && self.sgsr_active != Some(true) {
            return None;
        }
        let presentation = if self.presentation != LayerPresentation::Inactive
            && (self.native_mfps == Some(0) || self.output_mfps == Some(0))
        {
            LayerPresentation::Paused
        } else {
            self.presentation
        };
        Some(QamPlaneLayer { presentation, scope: CounterScope::from(self) })
    }
}

/// Observation of distinct producer counter receipts within one live HUD/QAM
/// scope, not a configuration toggle or a measured multiplier.
#[derive(Clone, Copy, Default)]
pub(super) struct QamCounterWindow {
    last: Option<(CounterScope, std::time::SystemTime, u64)>,
    advancing: bool,
}

impl QamCounterWindow {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn is_advancing(&self) -> bool {
        self.advancing
    }

    pub(super) fn observe(
        &mut self, sample: Option<(std::time::SystemTime, LayerReport)>,
    ) -> bool {
        let Some((scope, stamp, count)) = sample.and_then(|(t, r)| {
            // A paused source/output is not active generation, even if the
            // producer still has a cumulative positive count. Missing rates
            // remain missing; they are never a guessed multiple.
            if r.native_mfps == Some(0) || r.output_mfps == Some(0) {
                return None;
            }
            r.generated_count.map(|n| (CounterScope::from(r), t, n))
        }) else {
            *self = Self::default();
            return false;
        };
        if let Some((old_scope, previous, total)) = self.last
            && old_scope.launch == scope.launch
        {
            if stamp < previous || (stamp == previous && (old_scope != scope || total != count)) {
                // Withdraw the current claim, but do not make the conflicting
                // content a baseline for the next independently timed receipt.
                self.advancing = false;
                return false;
            }
            if stamp == previous {
                return self.advancing;
            }
            // A change in measured producer geometry/mode is a new baseline;
            // the lifetime count may legitimately include the old mode.
            self.advancing = old_scope == scope
                && count > total
                && stamp.duration_since(previous).is_ok_and(|gap| gap <= HUD_MAX_AGE);
        } else {
            self.advancing = false;
        }
        self.last = Some((scope, stamp, count));
        self.advancing
    }
}

#[cfg(target_os = "linux")]
pub(super) fn read_layer_report(
    launch: (model::AppId, u64), since: std::time::SystemTime,
) -> Option<(std::time::SystemTime, LayerReport)> {
    use std::time::{Instant, SystemTime};

    if !valid_launch(&launch) { return None; }
    let (when, raw) = read_layer_status_bytes(launch.0, since, HUD_MAX_AGE)?;
    let now = Instant::now();
    let wall = SystemTime::now();
    let report = parse_current_file(&raw, launch, since, when, wall)?
        .seal_sample(when, wall, now)?;
    Some((when, report))
}

/// A saved launch configuration is evidence of intent, not proof of a
/// presented frame. Never treat a manifest or a display refresh rate as FPS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ConfiguredPipeline {
    #[default]
    None,
    FrameGeneration(Option<u8>),
    Upscale,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PipelineIntent {
    pub(super) lsfg: bool,
    pub(super) vela: bool,
    pub(super) sgsr: bool,
    pub(super) rejected_conflict: bool,
    invalid: bool,
    multiplier: Option<u8>,
}

impl PipelineIntent {
    pub(super) fn overlap(self) -> bool {
        self.lsfg && self.vela
    }

    pub(super) fn configured(self) -> ConfiguredPipeline {
        if self.lsfg { ConfiguredPipeline::FrameGeneration(self.multiplier) }
        else if self.sgsr || self.vela { ConfiguredPipeline::Upscale }
        else { ConfiguredPipeline::None }
    }

    pub(super) fn saved_label(self) -> String {
        let label = self.label();
        if self.invalid || self.rejected_conflict { return label; }
        let label = if self.lsfg && let Some(multiplier) = self.multiplier {
            format!("{label} (LSFG {multiplier}x)")
        } else { label };
        format!("{label}\n{}", t!("Saved for the next launch"))
    }

    pub(super) fn label(self) -> String {
        if self.rejected_conflict { return t!("Conflicting flags").to_owned(); }
        if self.invalid { return t!("Not confirmed").to_owned(); }
        let mut parts = Vec::new();
        if self.lsfg { parts.push("LSFG-VK"); }
        if self.sgsr { parts.push("SGSR"); }
        if self.vela { parts.push("Vela"); }
        if parts.is_empty() { t!("None").to_owned() } else { parts.join(" + ") }
    }
}

pub(super) fn game_pipeline_intent(raw: &str) -> PipelineIntent {
    game_pipeline_intent_with_strict(raw, client::runtime_config::strict_consent())
}

fn game_pipeline_intent_with_strict(raw: &str, strict: bool) -> PipelineIntent {
    use client::runtime_config::validate_per_game_launch_options_with_strict;
    if raw.is_empty() { return PipelineIntent::default(); }
    if raw.len() > 4096 { return PipelineIntent { invalid: true, ..Default::default() }; }
    let parsed = match validate_per_game_launch_options_with_strict(raw, strict) {
        Ok(options) => options,
        Err(problem) => {
            // The launch validator currently has one broad invalid-options enum variant.
            // Compare its structured diagnostic to the known conflicting pair, rather
            // than parsing shell text, displaying it, or trusting a localized substring.
            static CONFLICT: std::sync::OnceLock<Option<client::runtime_config::LaunchFailureDiagnostic>>
                = std::sync::OnceLock::new();
            let conflict = CONFLICT.get_or_init(|| validate_per_game_launch_options_with_strict(
                "ENABLE_LSFG_VK=1 VELA_ENABLED=1 %command%", strict).err());
            return PipelineIntent { invalid: true, rejected_conflict: conflict.as_ref() == Some(&problem),
                ..Default::default() };
        }
    };
    let mut fg = false;
    let mut sgsr = false;
    let mut vela = false;
    let mut lsfg_disabled = false;
    let mut multiplier_disabled = false;
    let mut sgsr_disabled = false;
    let mut vela_disabled = false;
    let mut multiplier = None;
    // Game arguments after %command% are not part of the wrapper environment.
    for word in &parsed.wrapper {
        let name = word.rsplit('/').next().unwrap_or(word);
        fg |= name == "lsfg-vk";
        vela |= matches!(name, "vela" | "vela-run" | "vela-launch");
    }
    for (key, value) in parsed.env.iter().map(|(k, v)| (k.as_str(), v.as_str()))
        .chain(parsed.wrapper.iter().filter_map(|s| s.split_once('=')))
    {
        let v = value.trim();
        match key {
            "ENABLE_LSFG" | "ENABLE_LSFG_VK" => {
                fg |= is_env_flag_enabled(Some(v));
                lsfg_disabled |= matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no");
            }
            "DISABLE_LSFG_VK" => {
                fg |= matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no");
                lsfg_disabled |= is_env_flag_enabled(Some(v));
            }
            "ENABLE_SGSR" | "ENABLE_LSFG_SGSR" => {
                sgsr |= is_env_flag_enabled(Some(v));
                sgsr_disabled |= matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no");
            }
            "DISABLE_LSFG_SGSR" => {
                sgsr |= matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no");
                sgsr_disabled |= is_env_flag_enabled(Some(v));
            }
            "LSFG_MULTIPLIER" => {
                if let Some(m) = (!v.is_empty()).then(|| parse_lsfg_multiplier(Some(v))).flatten() {
                    fg = true;
                    multiplier = Some(m);
                } else {
                    multiplier = None;
                    multiplier_disabled |= v.parse::<u16>().is_ok_and(|m| m < 2);
                }
            }
            "ENABLE_VELA" | "VELA_ENABLED" | "VELA_FRAMEGEN" => {
                vela |= is_env_flag_enabled(Some(v));
                vela_disabled |= matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no");
            }
            // Vela NPU SR (`VELA_NPUSR=1`) coexists with LSFG-VK without framegen
            // conflict; `VELA_NPUFG=0` must not suppress an active Vela SR request.
            "VELA_NPUSR" | "VELA_NPUFG" => {
                vela |= is_env_flag_enabled(Some(v));
            }
            "DISABLE_VELA" => {
                vela |= matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no");
                vela_disabled |= is_env_flag_enabled(Some(v));
            }
            _ => {}
        }
    }
    let lsfg = fg && !lsfg_disabled && !multiplier_disabled;
    PipelineIntent { lsfg, vela: vela && !vela_disabled,
        sgsr: sgsr && !sgsr_disabled, multiplier: if lsfg { multiplier } else { None }, ..Default::default() }
}

pub(super) fn configured_pipeline(raw: &str) -> ConfiguredPipeline {
    game_pipeline_intent(raw).configured()
}

/// A Decky preference summary is not a mounted pipeline receipt. It contains
/// only validated booleans/multiplier, never the original launch option text.
const PIPELINE_PREFERENCE_KEY: &str = "aurora_scoped_pipeline_preference";
const PIPELINE_PREFERENCE_AGE: std::time::Duration = std::time::Duration::from_secs(5);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PipelinePreferenceScope {
    owner: u64, login_epoch: u64, app: model::AppId, launch_revision: u64,
    viewport: egui::ViewportId, configure: u64,
}
impl PipelinePreferenceScope {
    pub(super) fn new(owner: u64, login_epoch: u64, app: model::AppId, launch_revision: u64,
        viewport: egui::ViewportId, configure: u64) -> Option<Self> {
        (owner != 0 && login_epoch != 0 && app != 0 && launch_revision != 0 && configure != 0)
            .then_some(Self { owner, login_epoch, app, launch_revision, viewport, configure })
    }
}
#[derive(Clone, Copy)]
pub(super) struct PipelinePreference {
    scope: PipelinePreferenceScope,
    pub(super) intent: Option<PipelineIntent>,
    sampled_at: std::time::Instant,
}
pub(super) fn publish_pipeline_preference(ctx: &egui::Context, scope: Option<PipelinePreferenceScope>,
    intent: Option<PipelineIntent>, now: std::time::Instant) {
    let key = egui::Id::unique(PIPELINE_PREFERENCE_KEY);
    // viewport_id reads the same Context lock that data_mut holds for writing.
    let scope = scope.filter(|s| s.viewport == ctx.viewport_id());
    ctx.data_mut(|d| {
        if let Some(scope) = scope {
            d.insert_temp(key, PipelinePreference { scope, intent, sampled_at: now });
        } else {
            d.remove::<PipelinePreference>(key);
        }
    });
}
pub(super) fn current_pipeline_preference(ctx: &egui::Context, scope: PipelinePreferenceScope,
    now: std::time::Instant) -> Option<PipelinePreference> {
    ctx.data(|d| d.get_temp::<PipelinePreference>(egui::Id::unique(PIPELINE_PREFERENCE_KEY)))
        .filter(|r| r.scope == scope && scope.viewport == ctx.viewport_id()
            && now.checked_duration_since(r.sampled_at).is_some_and(|age| age < PIPELINE_PREFERENCE_AGE))
}

/// Shared only between the two QAM panels; never persisted or used to write
/// a game profile. The revision separates two launches of the same AppId.
pub(super) const TIMING_SAMPLE_KEY: &str = "aurora_w21_scanout_sample";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TimingSample {
    pub app: Option<model::AppId>,
    pub revision: u64,
    pub direct: bool,
    pub refresh_mhz: Option<u32>,
    // Saved with the underlying read, not each repaint of its cached value.
    pub sampled_at: Option<std::time::Instant>,
}

impl TimingSample {
    pub(super) fn current(self, now: std::time::Instant) -> bool {
        self.sampled_at.and_then(|at| now.checked_duration_since(at))
            .is_some_and(|age| age <= HUD_MAX_AGE)
    }
}

/// Independent read-only HUD sampler. Nothing here reads the QAM snapshot.
type Launch = (model::AppId, u64);

fn valid_launch(&(app, revision): &Launch) -> bool {
    app != 0 && revision != 0
}

const HUD_INTERVAL: std::time::Duration = std::time::Duration::from_secs(3);
const HUD_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(5);
// Ordinary slew, sample aging and small corrections keep the existing
// monotonic seal. Only a large wall-vs-monotonic setback rotates the window.
const HUD_CLOCK_SETBACK: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(crate) struct StandaloneMetrics {
    pub output_fps: Option<f32>,
    pub generated: Option<u64>,
    pub direct: Option<bool>,
}

#[derive(Clone, Copy)]
struct Observed {
    launch: Launch,
    output_generation: Option<u64>,
    at: std::time::Instant,
    layer: Option<(std::time::SystemTime, LayerReport)>,
    direct: Option<bool>,
}

impl Observed {
    fn expires(self, launch: Launch, output_generation: Option<u64>,
        since: Option<std::time::Instant>, now: std::time::Instant) -> Option<std::time::Instant> {
        let expires = self.at.checked_add(HUD_MAX_AGE)?;
        (self.launch == launch && self.output_generation == output_generation
            && since.is_none_or(|start| self.at >= start)
            && self.at <= now && now < expires).then_some(expires)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LayerRates {
    native: Option<u32>, output: Option<u32>, sgsr: Option<bool>,
    render: Option<(u32,u32)>, display: Option<(u32,u32)>,
}
impl From<LayerReport> for LayerRates {
    fn from(report: LayerReport) -> Self {
        Self { native: report.native_mfps, output: report.output_mfps,
            sgsr: report.sgsr_active, render: report.render_size, display: report.output_size }
    }
}
// A producer timestamp identifies one observation. A conflicting counter
// cannot overwrite it or seed the next increment, even when the measured
// rates agree. Keep those independent rates rather than inventing a pause.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CounterReceipt {
    Consistent { count: Option<u64>, multiplier: Option<u64>, backend: ProducerBackend },
    Contradicted,
}

impl CounterReceipt {
    fn reconcile(self, current: Self) -> Self {
        if self == current { self } else { Self::Contradicted }
    }

    fn count(self) -> Option<u64> {
        match self {
            Self::Consistent { count, .. } => count,
            Self::Contradicted => None,
        }
    }
}

#[derive(Default)]
pub(super) struct ReportLifetime {
    // Keep a tombstone for the last rejected/expired mtime. A repaint or an
    // identical file at the next poll is not a new sample, even after a
    // SystemTime correction. Files with a new mtime still go through the
    // producer, launch, scope-start and ownership checks in read_layer_report.
    last: Option<(Launch, std::time::SystemTime, Option<std::time::Instant>)>,
    receipt: Option<(Launch, std::time::SystemTime, LayerRates, CounterReceipt)>,
}

impl ReportLifetime {
    /// QAM replaces the snapshot while staying in the same visit. A worker
    /// rereading the same producer file cannot extend the first deadline.
    pub(super) fn read_qam(
        &mut self, layer: Option<(std::time::SystemTime, LayerReport)>,
        launch: Launch, now: std::time::Instant, wall: std::time::SystemTime,
    ) -> Option<(std::time::SystemTime, LayerReport, std::time::Instant)> {
        if let Some((stamp, _)) = layer
            && self.last.is_some_and(|(owner, previous, _)| owner == launch && stamp < previous)
        {
            self.retire();
            return None;
        }
        let (report, deadline) = self.read(layer, launch, now, wall, now.checked_add(HUD_MAX_AGE))?;
        Some((layer?.0, report, deadline))
    }

    fn retire(&mut self) {
        if let Some((_, _, expiry)) = self.last.as_mut() { *expiry = None; }
    }

    fn read(
        &mut self, layer: Option<(std::time::SystemTime, LayerReport)>,
        launch: Launch, now: std::time::Instant, wall: std::time::SystemTime,
        observed_until: Option<std::time::Instant>,
    ) -> Option<(LayerReport, std::time::Instant)> {
        let Some((timestamp, mut report)) = layer.filter(|(_, report)| report.launch == launch) else {
            self.retire();
            return None;
        };
        // Same-mtime replacement cannot change measured FPS/upscale evidence.
        // Counter-only conflicts invalidate that counter permanently for the
        // timestamp, without suppressing equal independent measured rates.
        let rates = LayerRates::from(report);
        let mut counter = CounterReceipt::Consistent {
            count: report.generated_count,
            multiplier: report.producer_multiplier,
            backend: report.producer_backend,
        };
        if let Some((owner, previous, old_rates, old_counter)) = self.receipt
            && owner == launch
        {
            if timestamp < previous || (timestamp == previous && old_rates != rates) {
                self.retire();
                return None;
            }
            if timestamp == previous {
                counter = old_counter.reconcile(counter);
            }
        }
        self.receipt = Some((launch, timestamp, rates, counter));
        report.generated_count = counter.count();
        let observed_expiry = observed_until.and_then(|until| {
            // Keep both the producer's monotonic seal and the same-mtime
            // tombstone. A wall correction before the first paint must not
            // extend the worker's already sealed sample.
            if !report.fresh_at(timestamp, wall, now) { return None; }
            let age = wall.duration_since(timestamp).ok()?;
            let remaining = HUD_MAX_AGE.checked_sub(age)?;
            let deadline = now.checked_add(remaining)?.min(until);
            Some(match report.sample_window {
                Some((_, sealed_until)) => deadline.min(sealed_until),
                None => deadline, // unsealed fixture; fresh_at rejects this in production
            })
        });
        let expires = match self.last {
            Some((owner, previous, expiry)) if owner == launch && previous == timestamp => {
                expiry.zip(observed_expiry).map(|(old, new)| old.min(new))
            }
            _ => observed_expiry,
        }.filter(|&until| now < until);
        self.last = Some((launch, timestamp, expires));
        expires.map(|until| (report, until))
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
enum StandaloneRead {
    #[default]
    ReportOnly,
    ReportAndScanout,
}

impl StandaloneRead {
    fn probes_scanout(self) -> bool {
        self == Self::ReportAndScanout
    }
}

/// Post-setback proof is local to the standalone reader. The producer has
/// wall timestamps, not a clock epoch, so require two distinct, still-fresh
/// receipts in the new observation window before restoring its rates.
#[derive(Default)]
struct ClockRecovery {
    owner: Option<Launch>,
    rotated: bool,
    confirmed: bool,
    first: Option<(std::time::SystemTime, std::time::Instant)>,
    // Known pre-reset receipts remain ineligible even if the wall clock
    // eventually catches their old timestamps. Keep them for this launch.
    retired: Vec<(Launch, std::time::SystemTime)>,
}

impl ClockRecovery {
    fn retire_stamp(&mut self, launch: Launch, stamp: std::time::SystemTime) {
        if !self.retired.contains(&(launch, stamp)) {
            self.retired.push((launch, stamp));
        }
    }

    fn reset_scope(&mut self) {
        self.first = None;
        self.confirmed = false;
    }

    fn accept(&mut self, sample: Option<(std::time::SystemTime, std::time::Instant)>,
        now: std::time::Instant) -> bool {
        if !self.rotated { return true; }
        let Some((stamp, until)) = sample else {
            self.reset_scope();
            return false;
        };
        if self.confirmed { return true; }
        match self.first {
            Some((previous, deadline)) if stamp > previous && now < deadline => {
                self.confirmed = true;
                self.first = None;
            }
            Some((previous, deadline)) if stamp == previous => {
                self.first = Some((previous, deadline.min(until)));
            }
            _ => self.first = Some((stamp, until)),
        }
        self.confirmed
    }
}

/// Visit-local epochs for the QAM layer reader. Only producer timestamps actually
/// accepted in this open visit are tracked (once each, not once per UI frame).
/// Known old file identities remain revoked if wall time later revisits them.
#[derive(Default)]
pub(super) struct QamReportEpoch {
    pair: Option<(std::time::Instant, std::time::SystemTime)>,
    mono_floor: Option<std::time::Instant>,
    seen: std::collections::BTreeSet<std::time::SystemTime>,
    retired: std::collections::BTreeSet<std::time::SystemTime>,
    proof: ClockRecovery,
}

impl QamReportEpoch {
    pub(super) fn observe_clock(&mut self, now: std::time::Instant, wall: std::time::SystemTime) -> bool {
        let setback = if let Some((mono, previous)) = self.pair {
            let Some(elapsed) = now.checked_duration_since(mono) else { return false };
            previous.checked_add(elapsed).and_then(|expected| expected.duration_since(wall).ok())
                .is_some_and(|skew| skew > HUD_CLOCK_SETBACK)
        } else { false };
        self.pair = Some((now, wall));
        if setback {
            self.retired.append(&mut self.seen);
            self.output_boundary(now);
            self.proof.rotated = true;
        }
        setback
    }

    pub(super) fn output_boundary(&mut self, now: std::time::Instant) {
        self.mono_floor = Some(now);
        self.proof.reset_scope();
    }

    pub(super) fn latest(&self) -> Option<std::time::SystemTime> { self.seen.last().copied() }

    pub(super) fn allows(&mut self, stamp: std::time::SystemTime, report: LayerReport) -> bool {
        // Once a pre-boundary seal identifies the file as old, a later worker
        // must not launder the same producer timestamp by sealing it again.
        if let Some((floor, (sampled, _))) = self.mono_floor.zip(report.sample_window)
            && sampled < floor
        {
            self.retired.insert(stamp);
        }
        !self.retired.contains(&stamp)
            && (self.mono_floor.is_none() || report.sample_window.is_some() || cfg!(test))
    }

    pub(super) fn confirm(&mut self, sample: Option<(std::time::SystemTime, std::time::Instant)>,
        now: std::time::Instant) -> bool {
        if let Some((stamp, _)) = sample { self.seen.insert(stamp); }
        self.proof.accept(sample, now)
    }
}

/// Enforce a single in-flight read and a global rate limit, including when
/// visibility or a launch changes rapidly. Replacing a scope retires its
/// receiver before any result from the previous scope can be consumed.
#[derive(Default)]
pub(crate) struct StandaloneHudSampler {
    scope: Option<Launch>,
    output_generation: Option<u64>,
    read: StandaloneRead,
    #[cfg(any(test, target_os = "linux"))]
    legacy_launches: layer_sample::LegacyLayerLaunches,
    scope_started: Option<std::time::SystemTime>,
    scope_started_mono: Option<std::time::Instant>,
    // Retained across hide/reopen so a clock step while hidden is observable.
    clock_pair: Option<(std::time::Instant, std::time::SystemTime)>,
    clock_recovery: ClockRecovery,
    last_poll: Option<std::time::Instant>,
    observed: Option<Observed>,
    report_lifetime: ReportLifetime,
    counter: QamCounterWindow,
    pending: Option<(tokio::sync::oneshot::Receiver<Observed>, tokio::task::JoinHandle<()>)>,
}

impl StandaloneHudSampler {
    pub(crate) fn hide(&mut self) {
        self.scope = None;
        self.output_generation = None;
        self.scope_started = None;
        self.scope_started_mono = None;
        self.clock_recovery.reset_scope();
        self.retire_observation();
    }

    fn retire_observation(&mut self) {
        self.observed = None;
        self.report_lifetime.retire();
        self.counter = QamCounterWindow::default();
        if let Some((_, task)) = self.pending.take() { task.abort(); }
    }

    fn observe_clock(&mut self, now: std::time::Instant, wall: std::time::SystemTime) {
        let setback = if let Some((previous_mono, previous_wall)) = self.clock_pair {
            let Some(elapsed) = now.checked_duration_since(previous_mono) else { return; };
            previous_wall.checked_add(elapsed)
                .and_then(|expected| expected.duration_since(wall).ok())
                .is_some_and(|skew| skew > HUD_CLOCK_SETBACK)
        } else { false };
        self.clock_pair = Some((now, wall));
        if !setback { return; }

        if let Some((launch, stamp, _, _)) = self.report_lifetime.receipt {
            self.clock_recovery.retire_stamp(launch, stamp);
        }
        if let Some((launch, stamp, _)) = self.report_lifetime.last {
            self.clock_recovery.retire_stamp(launch, stamp);
        }
        if let Some(observed) = self.observed
            && let Some((stamp, _)) = observed.layer {
            self.clock_recovery.retire_stamp(observed.launch, stamp);
        }
        // Retire the old receiver before another worker tick can be consumed.
        // A fresh wall origin may be smaller than old rates; don't keep that
        // epoch's ordering watermark, but retain its explicit tombstones.
        self.clock_recovery.owner = self.scope
            .or(self.report_lifetime.receipt.map(|(owner, _, _, _)| owner))
            .or(self.clock_recovery.owner);
        self.retire_observation();
        self.report_lifetime = ReportLifetime::default();
        self.clock_recovery.rotated = self.clock_recovery.owner.is_some();
        self.clock_recovery.reset_scope();
        self.scope_started = self.scope.map(|_| wall);
        self.scope_started_mono = self.scope.map(|_| now);
        // Do not refund the existing monotonic polling budget.
    }

    pub(crate) fn sample(&mut self, launch: Option<Launch>, rt: &tokio::runtime::Runtime,
        ctx: &egui::Context) -> StandaloneMetrics {
        self.sample_scoped(launch, None, StandaloneRead::ReportAndScanout, rt, ctx)
    }

    pub(crate) fn sample_for_output(&mut self, launch: Option<Launch>, output_generation: u64,
        rt: &tokio::runtime::Runtime, ctx: &egui::Context) -> StandaloneMetrics {
        let generation = (output_generation != 0).then_some(output_generation);
        self.sample_scoped(launch.filter(|_| generation.is_some()), generation,
            StandaloneRead::ReportAndScanout, rt, ctx)
    }

    /// Low HUD levels may read a report the game layer already produced.
    /// They must not start the independent DRM plane/scanout probe.
    pub(crate) fn sample_report_for_output(&mut self, launch: Launch, output_generation: u64,
        rt: &tokio::runtime::Runtime, ctx: &egui::Context) -> StandaloneMetrics {
        let generation = (output_generation != 0).then_some(output_generation);
        self.sample_scoped(generation.map(|_| launch), generation,
            StandaloneRead::ReportOnly, rt, ctx)
    }

    fn select_scope(&mut self, launch: Option<Launch>, output_generation: Option<u64>,
        read: StandaloneRead, wall: std::time::SystemTime, now: std::time::Instant) {
        self.observe_clock(now, wall);
        #[cfg(any(test, target_os = "linux"))]
        if let Some(launch) = launch {
            self.legacy_launches.observe(launch);
        }
        if (self.scope, self.output_generation, self.read) != (launch, output_generation, read) {
            self.hide();
            if let Some(key) = launch
                && self.clock_recovery.owner.is_some_and(|owner| owner != key) {
                // A genuinely new launch has its own scope-start proof and
                // must not inherit the previous launch's recovery gate.
                self.clock_recovery = ClockRecovery::default();
            }
            self.scope = launch;
            self.output_generation = output_generation;
            self.read = read;
            self.scope_started = launch.map(|_| wall);
            self.scope_started_mono = launch.map(|_| now);
        }
    }

    fn readout_at(&mut self, launch: Launch, now: std::time::Instant, wall: std::time::SystemTime)
        -> (StandaloneMetrics, Option<LayerReport>, Option<std::time::Instant>)
    {
        // Recheck after receiving/spawning: a setback can land within this
        // paint. Old workers and already-sealed old observations cannot cross.
        self.observe_clock(now, wall);
        let observed_until = self.observed.and_then(|value|
            value.expires(launch, self.output_generation, self.scope_started_mono, now));
        let sample = observed_until.and(self.observed.and_then(|value| value.layer))
            .filter(|(stamp, report)| {
                #[cfg(any(test, target_os = "linux"))]
                if report.legacy && !self.legacy_launches.allows(launch) {
                    return false;
                }
                // A launch revision is not an output/visibility revision.
                // Reject future/stale samples before they can poison the new
                // rates watermark, and do not renew known old wall stamps.
                self.scope_started.is_none_or(|since| *stamp > since)
                    && !self.clock_recovery.retired.contains(&(launch, *stamp))
                    && self.scope_started_mono.is_none_or(|since| {
                        report.sample_window.map_or(cfg!(test), |(sampled, _)| sampled >= since)
                    })
                    && report.fresh_at(*stamp, wall, now)
            });
        let layer = self.report_lifetime.read(sample, launch, now, wall, observed_until);
        #[cfg(any(test, target_os = "linux"))]
        if let Some((report, _)) = layer
            && !report.legacy && report.sample_window.is_some()
        {
            self.legacy_launches.require_versioned(launch.0);
        }
        let advancing = self.counter.observe(layer.and_then(|(report, _)|
            sample.map(|(stamp, _)| (stamp, report))));
        let recovered = self.clock_recovery.accept(
            layer.and_then(|(_, until)| sample.map(|(stamp, _)| (stamp, until))), now);
        let direct = observed_until.and(self.observed.and_then(|value| value.direct));
        let expires = layer.map(|(_, until)| until).into_iter()
            .chain(observed_until.filter(|_| direct.is_some())).min();
        // Like QAM, only distinct, advancing counter receipts may label
        // current FG output. Keep independently measured rates and real zero.
        let report = layer.filter(|_| recovered).map(|(mut report, _)| {
            if !advancing && report.generated_count != Some(0) {
                report.generated_count = None;
            }
            report
        });
        if observed_until.is_none() { self.observed = None; }
        (StandaloneMetrics {
            output_fps: report.and_then(|r| r.output_mfps).map(|n| n as f32 / 1000.0),
            generated: report.and_then(|r| r.generated_count),
            direct,
        }, report, expires)
    }

    fn next_repaint_at(&self, expires: Option<std::time::Instant>) -> Option<std::time::Instant> {
        let next_poll = if self.pending.is_none() {
            self.last_poll.and_then(|at| at.checked_add(HUD_INTERVAL))
        } else {
            None
        };
        next_poll.into_iter().chain(expires).min()
    }

    fn sample_scoped(&mut self, launch: Option<Launch>, output_generation: Option<u64>,
        read: StandaloneRead, rt: &tokio::runtime::Runtime, ctx: &egui::Context) -> StandaloneMetrics {
        use tokio::sync::oneshot::error::TryRecvError;
        use crate::bigpicture::perf_hud_layout::{HudObservation, stage_standalone_observation};
        stage_standalone_observation(ctx, None);
        let launch = launch.filter(valid_launch);
        let now = std::time::Instant::now();
        self.select_scope(launch, output_generation, read, std::time::SystemTime::now(), now);
        let Some(key) = launch else { return StandaloneMetrics::default(); };
        if !cfg!(target_os = "linux") { return StandaloneMetrics::default(); }
        if let Some((rx, _)) = &mut self.pending {
            match rx.try_recv() {
                Ok(value) => {
                    self.pending = None;
                    self.observed = (value.launch == key && value.output_generation == output_generation
                        && self.scope_started_mono.is_none_or(|since| value.at >= since)).then_some(value);
                }
                Err(TryRecvError::Closed) => { self.pending = None; self.observed = None; }
                Err(TryRecvError::Empty) => {}
            }
        }
        if self.pending.is_none() && self.last_poll.is_none_or(|last| now.duration_since(last) >= HUD_INTERVAL) {
            self.last_poll = Some(now);
            let (tx, rx) = tokio::sync::oneshot::channel();
            let ctx = ctx.clone();
            let viewport = ctx.viewport_id();
            let Some(since) = self.scope_started else { return StandaloneMetrics::default() };
            let task = rt.spawn(async move {
                let observed = collect_standalone(key, output_generation, now, since, read).await;
                if tx.send(observed).is_ok() { ctx.request_repaint_of(viewport); }
            });
            self.pending = Some((rx, task));
        }
        // The worker can finish between the earlier clock read and try_recv.
        let now = std::time::Instant::now();
        let (metrics, report, expires) = self.readout_at(key, now, std::time::SystemTime::now());
        // Passive HUDs need not get another input or present. Schedule the
        // next bounded poll and clearing presentation without depending on the
        // numeric value changing. An in-flight worker already wakes on return.
        if let Some(next) = self.next_repaint_at(expires) {
            ctx.request_repaint_after_for(next.saturating_duration_since(now), ctx.viewport_id());
        }
        if let Some(r) = report {
            stage_standalone_observation(ctx, Some(HudObservation { launch: key,
                native_mfps: r.native_mfps, output_mfps: r.output_mfps, generated: r.generated_count,
                upscale: r.upscale(), direct: metrics.direct }));
        }
        metrics
    }
}

impl Drop for StandaloneHudSampler {
    fn drop(&mut self) { self.hide(); }
}

async fn collect_standalone(launch: Launch, output_generation: Option<u64>,
    at: std::time::Instant, since: std::time::SystemTime, read: StandaloneRead) -> Observed {
    #[cfg(target_os = "linux")]
    let layer = tokio::task::spawn_blocking(move || read_layer_report(launch, since)).await.ok().flatten();
    #[cfg(not(target_os = "linux"))]
    let layer = { let _ = since; None };
    let direct = if read.probes_scanout() {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            use crate::odin_sway::drm_probe::{LiveScanoutProbe, probe_live_planes_snapshot};
            match probe_live_planes_snapshot(false).await {
                LiveScanoutProbe::Snapshot(raw) => panel_scanout(&raw),
                _ => None,
            }
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { None }
    } else { None };
    Observed { launch, output_generation, at, layer, direct }
}

/// Read the bounded *live* physical panel snapshot, not pre-menu history
/// or layer configuration. Missing/ambiguous/virtual observations stay None.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn panel_scanout(raw: &[u8]) -> Option<bool> {
    #[derive(serde::Deserialize)]
    struct Plane {
        #[serde(rename = "type")] kind: String,
        crtc: u32, fb: u32, #[serde(default)] panel_crtc: u32,
        stable: bool, rotation_mask: u64, buffer: Option<[u32; 2]>, destination: [u32; 2],
    }
    if raw.is_empty() || raw.len() > 64 * 1024 { return None; }
    let mut rows = Vec::new();
    for line in std::str::from_utf8(raw).ok()?.lines().filter(|l| !l.trim().is_empty()) {
        if rows.len() == 128 { return None; }
        rows.push(serde_json::from_str::<Plane>(line).ok()?);
    }
    let crtc = rows.iter().map(|p| p.panel_crtc).find(|n| *n != 0)?;
    if rows.iter().any(|p| p.panel_crtc != 0 && p.panel_crtc != crtc) { return None; }
    let mut primary = None;
    let mut overlay = false;
    for p in rows.iter().filter(|p| p.crtc == crtc && p.fb != 0) {
        match p.kind.as_str() {
            "primary" if primary.is_none() => primary = Some(p),
            "overlay" if p.stable => overlay = true,
            "cursor" => {},
            _ => return None,
        }
    }
    let p = primary?;
    let [bw,bh] = p.buffer?;
    let [dw,dh] = p.destination;
    if !p.stable || [bw,bh,dw,dh].contains(&0) { return None; }
    if overlay || (p.rotation_mask == 1 && [bw,bh] == [dw,dh]) { return Some(false); }
    (matches!(p.rotation_mask, 2 | 8) && dw < dh && bw > bh
        && ((bw == dh && bh == dw) || (bw <= dh && bh <= 1088))).then_some(true)
}

/// The existing shared painter enriches from a same-frame QAM observation.
/// Mask only that frame-local optional input during the standalone paint.
/// Do not mutate the QAM collector or publish a standalone result into it.
pub(crate) fn with_standalone_snapshot<R>(ctx: &egui::Context, paint: impl FnOnce() -> R) -> R {
    use crate::bigpicture::perf_hud_layout::{StampedHud, hud_paint_stamp};
    let key = egui::Id::unique("w22-scoped-hud");
    let stamp = hud_paint_stamp(ctx);
    let saved = ctx.data_mut(|d| {
        let v = d.get_temp::<StampedHud>(key).filter(|(s, _)| *s == stamp)?;
        d.remove::<StampedHud>(key);
        Some(v)
    });
    let result = crate::bigpicture::perf_hud_layout::paint_with_staged_observation(ctx, paint);
    if let Some(v) = saved {
        ctx.data_mut(|d| if d.get_temp::<StampedHud>(key).is_none() { d.insert_temp(key, v); });
    }
    result
}

#[cfg(test)]
mod standalone_tests {
    use super::*;
    #[test]
    fn zero_count_and_output_alone_are_measurements_not_generated_frames() {
        let base = LayerReport { launch: (0x8000_0001, 9), native_mfps: Some(60_000),
            output_mfps: Some(60_000), generated_count: None, ..Default::default() };
        for generated_count in [None, Some(0), Some(1)] {
            let row = LayerReport { generated_count, ..base };
            assert_eq!(observed_framegen(Some(row)), generated_count == Some(1));
            assert_eq!(row.output_mfps, Some(60_000));
        }
    }

    #[test]
    fn delayed_results_never_cross_a_launch_or_a_freshness_boundary() {
        use std::time::{Instant, SystemTime, Duration};
        let now = Instant::now();
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(10);
        let layer = LayerReport { launch: (7, 2), native_mfps: Some(41000), output_mfps: Some(82500),
            generated_count: Some(9), ..Default::default() };
        let sample = Observed { launch: (7, 2), output_generation: None, at: now, layer: Some((wall, layer)), direct: Some(false) };
        let read = |launch, now, wall| {
            let mut sampler = StandaloneHudSampler::default();
            sampler.observed = Some(sample);
            sampler.readout_at(launch, now, wall).0
        };
        assert_eq!(read((7,2),now,wall), StandaloneMetrics {
            output_fps: Some(82.5), generated: None, direct: Some(false) });
        for next in [(7, 3), (8, 2)] { assert_eq!(read(next, now, wall), StandaloneMetrics::default()); }
        assert_eq!(read((7,2),now + Duration::from_secs(6),wall), StandaloneMetrics::default());
        let stale = read((7,2),now,wall + Duration::from_secs(6));
        assert_eq!((stale.output_fps, stale.generated, stale.direct), (None,None,Some(false)));
    }
    #[test]
    fn w52_standalone_framegen_advances_only_on_fresh_same_launch_receipts() {
        use std::time::{Duration, Instant, SystemTime};
        let now = Instant::now();
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let launch = (7, 2);
        let mut hud = StandaloneHudSampler::default();
        hud.select_scope(Some(launch), Some(4), StandaloneRead::ReportOnly, wall, now);
        let base = LayerReport { launch, native_mfps: Some(41300),
            output_mfps: Some(81700), generated_count: Some(900), ..Default::default() };
        let read = |hud: &mut StandaloneHudSampler, tick, stamp, report: LayerReport| {
            let at = now + Duration::from_secs(tick);
            hud.observed = Some(Observed { launch: report.launch, output_generation: hud.output_generation, at,
                layer: Some((wall + Duration::from_secs(stamp), report)), direct: Some(false) });
            let (metrics, staged, _) = hud.readout_at(report.launch, at, wall + Duration::from_secs(tick));
            let staged = staged.unwrap();
            assert_eq!(staged.native_mfps, report.native_mfps);
            assert_eq!(staged.output_mfps, report.output_mfps);
            assert_eq!(staged.generated_count, metrics.generated);
            assert_eq!(metrics.output_fps, report.output_mfps.map(|n| n as f32 / 1000.0));
            assert_eq!(metrics.direct, Some(false));
            metrics.generated
        };
        let next = LayerReport { generated_count: Some(901), ..base };
        assert_eq!(read(&mut hud, 1, 1, base), None); // first cumulative baseline
        assert_eq!(read(&mut hud, 2, 2, next), Some(901));
        assert_eq!(read(&mut hud, 3, 2, next), Some(901)); // same receipt, still fresh
        assert_eq!(read(&mut hud, 3, 2, LayerReport { generated_count: Some(902), ..next }), None);
        assert_eq!(read(&mut hud, 3, 2, next), None); // contradictory receipt stays retired
        assert_eq!(read(&mut hud, 4, 4, next), None); // new stamp, unchanged total
        let advanced = LayerReport { generated_count: Some(902), ..next };
        assert_eq!(read(&mut hud, 5, 5, advanced), Some(902));
        let paused = LayerReport { output_mfps: Some(0), generated_count: Some(903), ..next };
        assert_eq!(read(&mut hud, 6, 6, paused), None);
        let resumed = LayerReport { generated_count: Some(904), ..base };
        assert_eq!(read(&mut hud, 7, 7, resumed), None);
        assert_eq!(read(&mut hud, 8, 8, LayerReport { generated_count: Some(905), ..resumed }), Some(905));
        let bypass = LayerReport { generated_count: None, ..base };
        assert_eq!(read(&mut hud, 9, 9, bypass), None);
        assert_eq!(read(&mut hud, 10, 10, resumed), None);
        assert_eq!(read(&mut hud, 11, 11, LayerReport { generated_count: Some(905), ..resumed }), Some(905));
        // Expiration clears both the rates and the advancing state. A new
        // receipt must prove advancement again and preserve a genuine zero.
        assert_eq!(hud.readout_at(launch, now + Duration::from_secs(17),
            wall + Duration::from_secs(17)).0, StandaloneMetrics::default());
        assert_eq!(read(&mut hud, 18, 18, resumed), None);
        assert_eq!(read(&mut hud, 19, 19, LayerReport { generated_count: Some(0), ..base }), Some(0));
        // Switching output generation or launch cannot inherit the old counter.
        hud.select_scope(Some(launch), Some(5), StandaloneRead::ReportOnly,
            wall + Duration::from_secs(20), now + Duration::from_secs(20));
        assert_eq!(read(&mut hud, 21, 21, resumed), None);
        let other = LayerReport { launch: (7, 3), generated_count: Some(1000), ..base };
        hud.select_scope(Some(other.launch), Some(5), StandaloneRead::ReportOnly,
            wall + Duration::from_secs(22), now + Duration::from_secs(22));
        assert_eq!(read(&mut hud, 23, 23, other), None);
        assert_eq!(read(&mut hud, 24, 24, LayerReport { generated_count: Some(1001), ..other }), Some(1001));
    }

    #[test]
    fn w52_m25j_hud_counter_and_rates_do_not_survive_stream_or_scope_loss() {
        use std::time::{Duration, Instant, UNIX_EPOCH};

        let now = Instant::now();
        let wall = UNIX_EPOCH + Duration::from_secs(100);
        let a = (42, 5);
        let b = (43, 1);
        let low = StandaloneRead::ReportOnly;
        let high = StandaloneRead::ReportAndScanout;
        let mut hud = StandaloneHudSampler::default();
        let select = |hud: &mut StandaloneHudSampler, tick, launch, generation, mode| {
            hud.select_scope(launch, generation, mode,
                wall + Duration::from_secs(tick), now + Duration::from_secs(tick));
        };
        let read = |hud: &mut StandaloneHudSampler, active, tick, stamp,
            evidence: Option<(Launch, u64, Option<u32>, Option<u32>, Option<u64>)>| {
            let at = now + Duration::from_secs(tick);
            hud.observed = evidence.map(|(launch, output_generation, native_mfps, output_mfps, generated_count)| {
                let layer = LayerReport { launch, native_mfps, output_mfps, generated_count, ..Default::default() };
                Observed { launch, output_generation: Some(output_generation), at,
                    layer: Some((wall + Duration::from_secs(stamp), layer)), direct: None }
            });
            let (metrics, report, _) = hud.readout_at(active, at, wall + Duration::from_secs(tick));
            (report.and_then(|r| r.native_mfps), metrics.output_fps, metrics.generated)
        };
        let rates_a = |count| Some((a, 4, Some(41_300), Some(81_700), count));
        let rates_b = |count| Some((b, 5, Some(35_000), Some(65_000), count));
        let blank = (None, None, None);
        let native_a = |count| (Some(41_300), Some(81.7), count);
        let native_b = |count| (Some(35_000), Some(65.0), count);

        select(&mut hud, 0, Some(a), Some(4), low);
        assert_eq!(read(&mut hud, a, 1, 1, rates_a(Some(90))), native_a(None));
        assert_eq!(read(&mut hud, a, 2, 2, rates_a(Some(91))), native_a(Some(91)));
        // Contradictory zero or counter withdrawal cannot look like a fresh
        // measurement. A measured pause from a new stamp is still real zero.
        assert_eq!(read(&mut hud, a, 3, 2, rates_a(Some(0))), native_a(None));
        assert_eq!(read(&mut hud, a, 3, 2, rates_a(Some(91))), native_a(None));
        assert_eq!(read(&mut hud, a, 4, 4, Some((a, 4, Some(0), Some(0), Some(91)))),
            (Some(0), Some(0.0), None));
        assert_eq!(read(&mut hud, a, 5, 4, None), blank);
        assert_eq!(read(&mut hud, a, 5, 4, rates_a(Some(91))), blank);

        // L1/L2 report-only -> L3/L4 report+scanout, then launcher and B.
        select(&mut hud, 6, Some(a), Some(4), high);
        assert_eq!(read(&mut hud, a, 7, 5, rates_a(Some(92))), blank);
        assert_eq!(read(&mut hud, a, 7, 7, rates_a(Some(93))), native_a(None));
        select(&mut hud, 8, None, None, high);
        assert_eq!(read(&mut hud, a, 8, 7, rates_a(Some(93))), blank);
        select(&mut hud, 9, Some(b), Some(5), low);
        assert_eq!(read(&mut hud, b, 10, 10, rates_a(Some(100))), blank);
        assert_eq!(read(&mut hud, b, 10, 10, rates_b(Some(7))), native_b(None));
        assert_eq!(read(&mut hud, b, 11, 11, rates_b(Some(8))), native_b(Some(8)));
    }

    #[test]
    fn first_visible_hud_cannot_downgrade_a_verified_producer_after_output_loss() {
        use std::time::{Duration, Instant, UNIX_EPOCH};

        let wall = UNIX_EPOCH + Duration::from_secs(100);
        let mono = Instant::now();
        let sec = Duration::from_secs;
        // No earlier draw of this AppID: the prior process could have run
        // with the HUD off. The shared status filename is not process evidence.
        let current = (7, 4);
        let mut hud = StandaloneHudSampler::default();
        let select = |hud: &mut StandaloneHudSampler, tick, scope: Option<(Launch, u64)>| {
            let (launch, generation) = scope.map_or((None, None), |(l, g)| (Some(l), Some(g)));
            hud.select_scope(launch, generation, StandaloneRead::ReportOnly,
                wall + sec(tick), mono + sec(tick));
        };
        let read = |hud: &mut StandaloneHudSampler, active: Launch, generation, tick, fields: &str| {
            let stamp = wall + sec(tick);
            let at = mono + sec(tick);
            let raw = format!(r#"{{"app_id":"{}","fg_active":true{fields}}}"#, active.0);
            hud.observed = Some(Observed {
                launch: active, output_generation: Some(generation), at, direct: None,
                layer: parse_current_file(raw.as_bytes(), active, hud.scope_started.unwrap(), stamp, stamp)
                    .and_then(|r| r.seal_sample(stamp, stamp, at)).map(|r| (stamp, r)),
            });
            let (metrics, layer, _) = hud.readout_at(active, at, stamp);
            (layer.and_then(|r| r.native_mfps), metrics.output_fps, metrics.generated)
        };
        let blank = (None, None, None);
        select(&mut hud, 0, Some((current, 4)));
        assert_eq!(read(&mut hud, current, 3, 1,
            r#","launch_revision":4,"output_fps":160,"actual_gen_frames":80"#), blank,
            "a versioned result from the wrong output must not retire first-launch compatibility");
        assert_eq!(read(&mut hud, current, 4, 2,
            r#","launch_revision":3,"output_fps":190,"actual_gen_frames":90"#), blank);
        assert_eq!(read(&mut hud, current, 4, 3,
            r#","native_fps":41.3,"output_fps":81.7,"actual_gen_frames":8"#),
            (Some(41_300), Some(81.7), None), "a legacy-only first observation still works");
        assert_eq!(read(&mut hud, current, 4, 4,
            r#","native_fps":41.3,"output_fps":82.1,"actual_gen_frames":9"#),
            (Some(41_300), Some(82.1), Some(9)));
        assert_eq!(read(&mut hud, current, 4, 5,
            r#","launch_revision":4,"native_fps":56.7,"output_fps":111.3,"actual_gen_frames":12"#),
            (Some(56_700), Some(111.3), None));

        // Refresh-rate/output generation changes while the layer is absent.
        select(&mut hud, 6, None);
        select(&mut hud, 7, Some((current, 5)));
        assert_eq!(read(&mut hud, current, 5, 8, ""), blank);
        let late_one = read(&mut hud, current, 5, 9,
            r#","native_fps":40,"output_fps":160,"actual_gen_frames":400"#);
        let late_two = read(&mut hud, current, 5, 10,
            r#","native_fps":40,"output_fps":161,"actual_gen_frames":401"#);
        assert_eq!((late_one, late_two), (blank, blank),
            "two fresh mtimes cannot prove which instance wrote a versionless slot after a versioned receipt");
        assert_eq!(read(&mut hud, current, 5, 11,
            r#","launch_revision":4,"native_fps":0,"output_fps":10000,"actual_gen_frames":"bad""#),
            (Some(0), None, None));
        assert_eq!(read(&mut hud, current, 5, 12,
            r#","launch_revision":4,"native_fps":52.5,"output_fps":101.1,"actual_gen_frames":10"#),
            (Some(52_500), Some(101.1), None), "first recovered receipt does not prove an increment");
        assert_eq!(read(&mut hud, current, 5, 13,
            r#","launch_revision":4,"native_fps":52.5,"output_fps":103.1,"actual_gen_frames":11"#),
            (Some(52_500), Some(103.1), Some(11)));
        let next = (7, 6);
        select(&mut hud, 14, Some((next, 5)));
        assert_eq!(read(&mut hud, next, 5, 15,
            r#","launch_revision":4,"output_fps":180,"actual_gen_frames":402"#), blank);
        assert_eq!(read(&mut hud, next, 5, 16,
            r#","launch_revision":6,"output_fps":97.3,"actual_gen_frames":1"#),
            (None, Some(97.3), None));
    }

    #[test]
    fn w53_m43c_standalone_relaunch_needs_versioned_layer_receipts() {
        use std::time::{Duration, Instant, UNIX_EPOCH};

        let wall = UNIX_EPOCH + Duration::from_secs(100);
        let mono = Instant::now();
        let sec = Duration::from_secs;
        let first = (7, 2);
        let next = (7, 4);
        let other = (8, 3);
        let mut hud = StandaloneHudSampler::default();
        let select = |hud: &mut StandaloneHudSampler, tick, launch| {
            hud.select_scope(launch, launch.map(|_| 4), StandaloneRead::ReportOnly,
                wall + sec(tick), mono + sec(tick));
        };
        let read = |hud: &mut StandaloneHudSampler, launch: Launch, start, tick,
            revision: &str, native: &str, output: &str, count: &str| {
            let stamp = wall + sec(tick);
            let at = mono + sec(tick);
            let raw = format!(r#"{{"app_id":"{}"{revision},"fg_active":true{native}{output}{count}}}"#, launch.0);
            hud.observed = Some(Observed {
                launch, output_generation: Some(4), at, direct: None,
                layer: parse_current_file(raw.as_bytes(), launch, wall + sec(start), stamp, stamp)
                    .and_then(|r| r.seal_sample(stamp, stamp, at)).map(|r| (stamp, r)),
            });
            let (metrics, layer, _) = hud.readout_at(launch, at, stamp);
            (layer.and_then(|r| r.native_mfps), metrics.output_fps, metrics.generated)
        };
        let native = r#","native_fps":59.5"#;
        let output = r#","output_fps":119"#;
        let count1 = r#","actual_gen_frames":40"#;
        let count2 = r#","actual_gen_frames":41"#;
        let blank = (None, None, None);
        let measured = |count| (Some(59_500), Some(119.0), count);

        select(&mut hud, 0, Some(first));
        assert_eq!(read(&mut hud, first, 0, 1, "", native, output, count1), measured(None));
        assert_eq!(read(&mut hud, first, 0, 2, "", native, output, count2), measured(Some(41)));
        select(&mut hud, 3, None);
        assert_eq!(hud.readout_at(first, mono + sec(3), wall + sec(3)).0, StandaloneMetrics::default());
        select(&mut hud, 4, Some(other));
        assert_eq!(read(&mut hud, other, 4, 5, "", native, output, count1), measured(None));
        select(&mut hud, 6, Some(next));

        // Same per-app file and both stamps newer than the HUD scope. The
        // leaving legacy process can still publish two final receipts.
        let first_late = read(&mut hud, next, 6, 7, "", native, output, count1);
        let second_late = read(&mut hud, next, 6, 8, "", native, output, count2);
        assert_eq!((first_late, second_late), (blank, blank));
        assert_eq!(read(&mut hud, next, 6, 9, r#","launch_revision":2"#, native, output, count2), blank);

        let current = r#","launch_revision":4"#;
        let invalid_count = r#","actual_gen_frames":"400""#;
        let invalid_output = r#","output_fps":-1"#;
        assert_eq!(read(&mut hud, next, 6, 10, current, native, invalid_output, invalid_count),
            (Some(59_500), None, None));
        assert_eq!(read(&mut hud, next, 6, 11, current, "", "", count1), blank);
        // A genuinely present counter may prove advancement independently
        // of absent FPS, but its value is never substituted for a rate.
        assert_eq!(read(&mut hud, next, 6, 12, current, "", "", count2), (None, None, Some(41)));
        select(&mut hud, 13, None);
        select(&mut hud, 14, Some(next));
        assert_eq!(read(&mut hud, next, 14, 15, "", native, output, count2), blank);
        assert_eq!(read(&mut hud, next, 14, 16, current, native, output, count1), measured(None));
        assert_eq!(read(&mut hud, next, 14, 17, current, native, output, count2), measured(Some(41)));
        assert_eq!(hud.readout_at(next, mono + sec(23), wall + sec(23)).0, StandaloneMetrics::default());
    }

    #[test]
    fn w52_lsfg_rotation_rebases_on_measured_mode_change_and_ambiguous_receipt() {
        use std::time::{Duration, UNIX_EPOCH};
        let anchor = UNIX_EPOCH + Duration::from_secs(100);
        let base = LayerReport {
            launch: (7, 3),
            native_mfps: Some(40_000),
            output_mfps: Some(80_000),
            generated_count: Some(100),
            sgsr_active: Some(true),
            render_size: Some((1280, 720)),
            output_size: Some((1920, 1080)),
            ..Default::default()
        };
        for changed in [
            LayerReport { render_size: Some((1600, 900)), ..base },
            LayerReport { output_size: Some((2560, 1440)), ..base },
            LayerReport { sgsr_active: Some(false), ..base },
            LayerReport { output_size: None, ..base },
            LayerReport { legacy: true, ..base },
        ] {
            let mut counter = QamCounterWindow::default();
            let mut observe = |tick, total, report: LayerReport| {
                counter.observe(Some((anchor + Duration::from_millis(tick),
                    LayerReport { generated_count: Some(total), ..report })))
            };
            assert!(!observe(1, 100, base));
            assert!(observe(2, 101, base));
            assert!(!observe(3, 115, changed)); // new geometry, not a new FG claim
            assert!(!observe(3, 115, changed)); // no new producer receipt
            assert!(observe(4, 116, changed));
            assert!(!observe(4, 117, changed));
            assert!(!observe(4, 116, changed)); // cannot revive the disputed stamp
            assert!(!observe(5, 116, changed)); // disputed count was not promoted
            assert!(observe(6, 119, changed));
            assert!(!observe(7, 120, base)); // returning also rotates
            assert!(observe(8, 121, base));
        }
    }

    #[test]
    fn w52_lsfg_rotation_standalone_requires_sample_after_output_and_reopen_boundary() {
        use std::time::{Duration, Instant, UNIX_EPOCH};
        let base_time = UNIX_EPOCH + Duration::from_secs(100);
        let mono = Instant::now();
        let sec = Duration::from_secs(1);
        let launch = (7, 2);
        let mut sampler = StandaloneHudSampler::default();
        let report = LayerReport { launch, native_mfps: Some(60_000),
            output_mfps: Some(120_000), ..Default::default() };
        let check = |sampler: &mut StandaloneHudSampler, stamp, tick, count| {
            let at = mono + tick * sec;
            sampler.observed = Some(Observed {
                launch, output_generation: sampler.output_generation, at, direct: None,
                layer: Some((base_time + stamp * sec,
                    LayerReport { generated_count: Some(count), ..report })),
            });
            sampler.readout_at(launch, at, base_time + tick * sec).0
        };
        sampler.select_scope(Some(launch), Some(4), StandaloneRead::ReportOnly, base_time, mono);
        assert_eq!(check(&mut sampler, 0, 0, 100), StandaloneMetrics::default());
        assert_eq!(check(&mut sampler, 1, 1, 101).generated, None);
        assert_eq!(check(&mut sampler, 2, 2, 102).generated, Some(102));
        sampler.select_scope(Some(launch), Some(5), StandaloneRead::ReportOnly, base_time + 3 * sec, mono + 3 * sec);
        assert_eq!(check(&mut sampler, 2, 3, 102), StandaloneMetrics::default());
        assert_eq!(check(&mut sampler, 3, 3, 103), StandaloneMetrics::default());
        assert_eq!(check(&mut sampler, 4, 4, 104).output_fps, Some(120.0));
        assert_eq!(check(&mut sampler, 4, 4, 104).generated, None);
        assert_eq!(check(&mut sampler, 5, 5, 105).generated, Some(105));
        sampler.hide();
        sampler.select_scope(Some(launch), Some(5), StandaloneRead::ReportOnly, base_time + 6 * sec, mono + 6 * sec);
        assert_eq!(check(&mut sampler, 6, 6, 106), StandaloneMetrics::default());
        assert_eq!(check(&mut sampler, 7, 7, 107).generated, None);
        assert_eq!(check(&mut sampler, 8, 8, 108).generated, Some(108));
    }

    #[test]
    fn w52_lsfg_rotation_qam_slow_rate_does_not_echo_zero_or_unknown() {
        for (raw, expected) in [
            ("0.0004", "0.001"), ("0.017", "0.017"), ("0.05", "0.05"),
            ("0.5", "0.5"), ("0.999", "0.999"), ("0", "0.0"), ("41.27", "41.3"),
        ] {
            let report = parse_layer_report(
                format!(r#"{{"app_id":"7","launch_revision":2,"fg_active":true,"native_fps":{raw},"actual_gen_frames":0}}"#).as_bytes(),
                (7, 2),
            ).unwrap();
            assert_eq!(layer_readouts(Some(report)), [expected, t!("Not measured"), "0"]);
        }
    }


    #[test]
    fn w52_counter_window_rejects_explicit_pause_and_cross_launch_totals() {
        use std::time::{Duration, SystemTime};
        let stamp = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let mut window = QamCounterWindow::default();
        let base = LayerReport { launch: (7, 3), native_mfps: Some(41300),
            output_mfps: Some(81700), generated_count: Some(4), ..Default::default() };
        let mut observe = |tick, report| window.observe(Some((stamp + Duration::from_secs(tick), report)));
        assert!(!observe(0, base));
        assert!(observe(1, LayerReport { generated_count: Some(5), ..base }));
        assert!(!observe(2, LayerReport { native_mfps: Some(0), generated_count: Some(6), ..base }));
        assert!(!observe(3, LayerReport { generated_count: Some(7), ..base }));
        assert!(observe(4, LayerReport { generated_count: Some(8), ..base }));
        assert!(!observe(5, LayerReport { output_mfps: Some(0), generated_count: Some(9), ..base }));
        let unknown = LayerReport { native_mfps: None, output_mfps: None,
            generated_count: Some(10), ..base };
        assert!(!observe(6, unknown));
        assert!(observe(7, LayerReport { generated_count: Some(11), ..unknown }));
        // A real increment may still be reported with unknown rates; the
        // independent source/output rates are not invented by that evidence.
        let [native, output, count] = layer_readouts(Some(unknown));
        assert_eq!(native, t!("Not measured"));
        assert_eq!(output, t!("Not measured"));
        assert_eq!(count, "10");
        let changed = LayerReport { launch: (7, 4), generated_count: Some(100), ..base };
        assert!(!observe(8, changed));
        assert!(observe(9, LayerReport { generated_count: Some(101), ..changed }));
    }

    #[test]
    fn repeated_file_cannot_extend_expiry_through_wall_clock_correction() {
        use std::time::{Duration, Instant, SystemTime};
        let now = Instant::now();
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(30);
        let three = Duration::from_secs(3);
        let four = Duration::from_secs(4);
        let launch = (7, 2);
        let report = LayerReport { launch, native_mfps: Some(60_000), output_mfps: Some(60_000), ..Default::default() };
        let original = Observed { launch, output_generation: Some(4), at: now, layer: Some((wall - three, report)), direct: None };
        let mut hud = StandaloneHudSampler::default();
        hud.select_scope(Some(launch), Some(4), StandaloneRead::ReportOnly, wall - four, now);
        hud.last_poll = Some(now);
        hud.observed = Some(original);
        let (first, _, deadline) = hud.readout_at(launch, now, wall);
        assert_eq!(first.output_fps, Some(60.0));
        assert_eq!(deadline, Some(now + Duration::from_secs(2)));
        assert_eq!(hud.next_repaint_at(deadline), deadline);
        // Same file but a new worker tick, and the wall clock moved back.
        hud.observed = Some(Observed { at: now + three, ..original });
        assert_eq!(hud.readout_at(launch, now + three, wall - three).0, StandaloneMetrics::default());
        assert!(!hud.clock_recovery.rotated); // a small correction is not a reset
        // A truly newer file with the exact same rate is a new observation.
        hud.observed = Some(Observed { at: now + four, layer: Some((wall, report)), ..original });
        assert_eq!(hud.readout_at(launch, now + four, wall).0.output_fps, Some(60.0));
        let retired = hud.observed.unwrap();
        hud.hide();
        assert_eq!(hud.readout_at(launch, now + four, wall).0, StandaloneMetrics::default());
        hud.select_scope(Some(launch), Some(5), StandaloneRead::ReportOnly, wall, now + four);
        hud.observed = Some(retired);
        assert_eq!(hud.readout_at(launch, now + four, wall).0, StandaloneMetrics::default());
    }

    #[test]
    fn w52_framegen_clock_reset_recovers_only_on_ordered_current_output_samples() {
        use std::time::{Duration, Instant, UNIX_EPOCH};
        let start = Instant::now();
        let second = Duration::from_secs;
        let wall = UNIX_EPOCH + second(7200);
        let launch = (7, 2);
        let base = LayerReport {
            launch, native_mfps: Some(60_000), output_mfps: Some(120_000),
            generated_count: Some(100), ..Default::default()
        };
        let observation = |generation, at, stamp, report: LayerReport| Observed {
            launch: report.launch, output_generation: generation, at,
            layer: Some((stamp, report.seal_sample(stamp, stamp, at).unwrap())),
            direct: None,
        };
        let mut hud = StandaloneHudSampler::default();
        hud.select_scope(Some(launch), Some(4), StandaloneRead::ReportOnly, wall, start);
        let before = observation(Some(4), start + second(1), wall + second(1), base);
        hud.observed = Some(before);
        assert_eq!(hud.readout_at(launch, before.at, wall + second(1)).0.output_fps, Some(120.0));
        let old = observation(Some(4), start + second(2), wall + second(2),
            LayerReport { generated_count: Some(101), ..base });
        hud.observed = Some(old);
        assert_eq!(hud.readout_at(launch, old.at, wall + second(2)).0.generated, Some(101));
        hud.last_poll = Some(old.at);
        // Pure channel fixture: the old job never performs a file or device read.
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let (late_tx, late_rx) = tokio::sync::oneshot::channel();
        hud.pending = Some((late_rx, rt.spawn(std::future::pending::<()>())));

        let reset_mono = start + second(3);
        let reset_wall = wall + second(3) - second(3600);
        hud.select_scope(Some(launch), Some(4), StandaloneRead::ReportOnly, reset_wall, reset_mono);
        assert_eq!(hud.scope_started, Some(reset_wall));
        assert_eq!(hud.scope_started_mono, Some(reset_mono));
        assert_eq!(hud.last_poll, Some(old.at)); // no poll-budget refund
        assert!(hud.observed.is_none() && hud.pending.is_none());
        assert!(late_tx.send(old).is_err(), "retired receiver rejects the late completion");
        assert!(hud.report_lifetime.last.is_none() && hud.report_lifetime.receipt.is_none());
        assert!(hud.counter.last.is_none());
        assert!(hud.clock_recovery.retired.contains(&(launch, wall + second(2))));
        hud.observed = Some(old); // old worker cannot cross the monotonic boundary
        assert_eq!(hud.readout_at(launch, reset_mono, reset_wall).0, StandaloneMetrics::default());

        let wrong = observation(Some(3), reset_mono + second(1), reset_wall + second(1), base);
        hud.observed = Some(wrong);
        assert_eq!(hud.readout_at(launch, wrong.at, reset_wall + second(1)).0, StandaloneMetrics::default());
        let other_launch = observation(Some(4), reset_mono + second(2), reset_wall + second(2),
            LayerReport { launch: (7, 3), ..base });
        hud.observed = Some(other_launch);
        assert_eq!(hud.readout_at(launch, other_launch.at, reset_wall + second(2)).0, StandaloneMetrics::default());

        let first = observation(Some(4), reset_mono + second(3), reset_wall + second(3), base);
        hud.observed = Some(first);
        assert_eq!(hud.readout_at(launch, first.at, reset_wall + second(3)).0, StandaloneMetrics::default());
        // Even a newly sealed worker receipt with the same file timestamp
        // cannot become a second observation or extend the initial expiry.
        let same = observation(Some(4), reset_mono + second(4), reset_wall + second(3), base);
        hud.observed = Some(same);
        assert_eq!(hud.readout_at(launch, same.at, reset_wall + second(4)).0, StandaloneMetrics::default());
        assert_eq!(hud.clock_recovery.first, Some((reset_wall + second(3), first.at + HUD_MAX_AGE)));
        let changed = observation(Some(4), reset_mono + second(5), reset_wall + second(3),
            LayerReport { output_mfps: Some(90_000), ..base });
        hud.observed = Some(changed);
        assert_eq!(hud.readout_at(launch, changed.at, reset_wall + second(5)).0, StandaloneMetrics::default());
        hud.observed = Some(observation(Some(4), reset_mono + second(6), reset_wall + second(3), base));
        assert_eq!(hud.readout_at(launch, reset_mono + second(6), reset_wall + second(6)).0, StandaloneMetrics::default());

        let new = |tick, count| observation(Some(4), reset_mono + second(tick), reset_wall + second(tick),
            LayerReport { generated_count: Some(count), ..base });
        hud.observed = Some(new(7, 105));
        assert_eq!(hud.readout_at(launch, reset_mono + second(7), reset_wall + second(7)).0, StandaloneMetrics::default());
        hud.observed = Some(new(8, 106));
        let metrics = hud.readout_at(launch, reset_mono + second(8), reset_wall + second(8)).0;
        assert_eq!((metrics.output_fps, metrics.generated), (Some(120.0), Some(106)));
        // Expiration again requires a distinct fresh pair, never resurrection.
        assert_eq!(hud.readout_at(launch, reset_mono + second(14), reset_wall + second(14)).0,
            StandaloneMetrics::default());
        hud.observed = Some(new(15, 107));
        assert_eq!(hud.readout_at(launch, reset_mono + second(15), reset_wall + second(15)).0,
            StandaloneMetrics::default());
        hud.observed = Some(new(16, 108));
        assert_eq!(hud.readout_at(launch, reset_mono + second(16), reset_wall + second(16)).0.generated, Some(108));
    }

    #[test]
    fn w52_framegen_clock_reset_hidden_reopen_never_revives_old_stamp() {
        use std::time::{Duration, Instant, UNIX_EPOCH};
        let start = Instant::now();
        let sec = Duration::from_secs;
        let wall = UNIX_EPOCH + sec(7200);
        let launch = (8, 4);
        let report = LayerReport { launch, output_mfps: Some(81_000), ..Default::default() };
        let sample = |generation, now, stamp| Observed {
            launch, output_generation: Some(generation), at: now,
            layer: Some((stamp, report.seal_sample(stamp, stamp, now).unwrap())),
            direct: None,
        };
        let mut hud = StandaloneHudSampler::default();
        hud.select_scope(Some(launch), Some(4), StandaloneRead::ReportOnly, wall, start);
        let retired_stamp = wall + sec(1);
        hud.observed = Some(sample(4, start + sec(1), retired_stamp));
        assert_eq!(hud.readout_at(launch, start + sec(1), retired_stamp).0.output_fps, Some(81.0));
        hud.hide();
        let reset_mono = start + sec(2);
        let reset_wall = wall + sec(2) - sec(3600);
        hud.select_scope(Some(launch), Some(5), StandaloneRead::ReportOnly, reset_wall, reset_mono);
        assert!(hud.clock_recovery.rotated);
        assert!(hud.clock_recovery.retired.contains(&(launch, retired_stamp)));
        let first = reset_wall + sec(1);
        let second = reset_wall + sec(2);
        hud.observed = Some(sample(5, reset_mono + sec(1), first));
        assert_eq!(hud.readout_at(launch, reset_mono + sec(1), first).0.output_fps, None);
        hud.observed = Some(sample(5, reset_mono + sec(2), second));
        assert_eq!(hud.readout_at(launch, reset_mono + sec(2), second).0.output_fps, Some(81.0));
        // A former file timestamp eventually falls inside the new wall window.
        // Re-sealing that same old receipt cannot renew it in this launch.
        let caught_up = reset_mono + sec(3599);
        hud.observed = Some(sample(5, caught_up, retired_stamp));
        assert_eq!(hud.readout_at(launch, caught_up, retired_stamp).0, StandaloneMetrics::default());
        assert!(!hud.clock_recovery.confirmed);
        hud.select_scope(Some(launch), Some(6), StandaloneRead::ReportOnly,
            retired_stamp, caught_up);
        let first = retired_stamp + sec(1);
        let second = retired_stamp + sec(2);
        hud.observed = Some(sample(5, caught_up + sec(1), first));
        assert_eq!(hud.readout_at(launch, caught_up + sec(1), first).0, StandaloneMetrics::default());
        hud.observed = Some(sample(6, caught_up + sec(1), first));
        assert_eq!(hud.readout_at(launch, caught_up + sec(1), first).0, StandaloneMetrics::default());
        hud.observed = Some(sample(6, caught_up + sec(2), second));
        assert_eq!(hud.readout_at(launch, caught_up + sec(2), second).0.output_fps, Some(81.0));
        // A new launch does not inherit the old launch's recovery penalty.
        let next_launch = (8, 5);
        let next_mono = caught_up + sec(3);
        let next_wall = retired_stamp + sec(3);
        hud.select_scope(Some(next_launch), Some(6), StandaloneRead::ReportOnly, next_wall, next_mono);
        assert!(!hud.clock_recovery.rotated && hud.clock_recovery.retired.is_empty());
        let stamp = next_wall + sec(1);
        let at = next_mono + sec(1);
        hud.observed = Some(Observed {
            launch: next_launch, output_generation: Some(6), at, direct: None,
            layer: Some((stamp, LayerReport { launch: next_launch, ..report }.seal_sample(stamp, stamp, at).unwrap())),
        });
        assert_eq!(hud.readout_at(next_launch, at, stamp).0.output_fps, Some(81.0));
    }

    #[test]
    fn w52_framegen_clock_reset_rebased_file_window_preserves_launch_and_legacy_rules() {
        use std::time::{Duration, UNIX_EPOCH};
        let sec = Duration::from_secs;
        let launch = (7, 2);
        let before = UNIX_EPOCH + sec(7200);
        let after = before - sec(3600);
        let explicit = br#"{"app_id":"7","launch_revision":2,"fg_active":true,"output_fps":120}"#;
        let legacy = br#"{"app_id":"7","fg_active":true,"output_fps":120}"#;
        assert!(parse_current_file(explicit, launch, before, before, before).is_some());
        assert!(parse_current_file(explicit, launch, before, after + sec(1), after + sec(1)).is_none());
        assert!(parse_current_file(explicit, launch, after, before, after + sec(1)).is_none());
        assert!(parse_current_file(explicit, launch, after, after + sec(1), after + sec(1)).is_some());
        assert!(parse_current_file(explicit, (7, 3), after, after + sec(1), after + sec(1)).is_none());
        assert!(parse_current_file(legacy, launch, after, after, after).is_none());
        assert!(parse_current_file(legacy, launch, after, after + sec(1), after + sec(1)).is_some());
    }

    #[test]
    fn w41_framegen_tombstone_retains_worker_monotonic_seal_before_first_paint() {
        use std::time::{Duration, Instant, SystemTime};
        let now = Instant::now();
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(30);
        let launch = (7, 2);
        let report = LayerReport { launch, output_mfps: Some(60_000), ..Default::default() }
            .seal_sample(wall, wall + Duration::from_secs(4), now).unwrap();
        let sample = Observed { launch, output_generation: None, at: now, layer: Some((wall, report)), direct: None };
        let mut hud = StandaloneHudSampler::default();
        hud.observed = Some(sample);
        let (metrics, _, deadline) = hud.readout_at(launch, now, wall + Duration::from_secs(1));
        assert_eq!(metrics.output_fps, Some(60.0));
        assert_eq!(deadline, Some(now + Duration::from_secs(1)));
        let later = now + Duration::from_secs(2);
        hud.observed = Some(Observed { at: later, ..sample });
        assert_eq!(hud.readout_at(launch, later, wall).0, StandaloneMetrics::default());
        let resealed = report.seal_sample(wall, wall, later).unwrap();
        hud.observed = Some(Observed { at: later, layer: Some((wall, resealed)), ..sample });
        assert_eq!(hud.readout_at(launch, later, wall).0, StandaloneMetrics::default());
    }

    #[test]
    fn w35_report_only_retires_probe_and_scope_without_refunding_poll_budget() {
        use std::time::{Instant, SystemTime};
        let now = Instant::now();
        let wall = SystemTime::UNIX_EPOCH;
        let mut sampler = StandaloneHudSampler::default();
        let high = StandaloneRead::ReportAndScanout;
        let low = StandaloneRead::ReportOnly;
        assert!(high.probes_scanout());
        assert!(!low.probes_scanout());
        sampler.select_scope(Some((7, 2)), Some(3), high, wall, now);
        sampler.last_poll = Some(now);
        sampler.observed = Some(Observed { launch: (7, 2), output_generation: Some(3), at: now, layer: None, direct: Some(true) });
        sampler.select_scope(Some((7, 2)), Some(3), low, wall, now);
        assert!(sampler.observed.is_none());
        assert_eq!(sampler.last_poll, Some(now));
        let measured = Observed { launch: (7, 2), output_generation: Some(3), at: now, layer: None, direct: None };
        sampler.observed = Some(measured);
        sampler.select_scope(Some((7, 2)), Some(4), low, wall, now);
        assert!(sampler.observed.is_none());
        sampler.observed = Some(measured);
        sampler.select_scope(Some((7, 3)), Some(4), low, wall, now);
        assert!(sampler.observed.is_none());
        sampler.observed = Some(Observed { launch: (7, 3), ..measured });
        sampler.hide();
        assert!(sampler.observed.is_none());
        assert_eq!(sampler.last_poll, Some(now));
    }

    #[test]
    fn standalone_paint_cannot_read_even_same_frame_qam_evidence() {
        use crate::bigpicture::perf_hud_layout::{HudObservation, StampedHud, publish_hud_observation};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            publish_hud_observation(ctx, Some(HudObservation { launch: (7, 1), native_mfps: None,
                output_mfps: Some(99999), generated: Some(77), direct: Some(true), upscale: Default::default() }));
            let read = || ctx.data(|d| d.get_temp::<StampedHud>(egui::Id::unique("w22-scoped-hud")))
                .and_then(|(_, v)| v).and_then(|v| v.generated);
            assert_eq!(with_standalone_snapshot(ctx, read), None);
            // The standalone draw did not erase the other panel's own reading.
            assert_eq!(read(), Some(77));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn physical_receipt_is_not_an_assumption_about_an_overlay_or_layer() {
        let direct = r#"{"type":"primary","crtc":1,"fb":3,"panel_crtc":1,"stable":true,"rotation_mask":8,"buffer":[1920,1080],"destination":[1080,1920]}"#;
        assert_eq!(panel_scanout(direct.as_bytes()), Some(true));
        assert_eq!(panel_scanout(direct.replace("true","false").as_bytes()), None);
        assert_eq!(panel_scanout(direct.replace("\"panel_crtc\":1","\"panel_crtc\":0").as_bytes()), None);
        assert_eq!(panel_scanout(format!("{direct}\n{direct}").as_bytes()), None);
        let composited = direct.replace("[1920,1080]", "[1080,1920]").replace("\"rotation_mask\":8", "\"rotation_mask\":1");
        assert_eq!(panel_scanout(composited.as_bytes()), Some(false));
    }
}

// ---- Localized summary & status detail formatters ----

pub(crate) fn framegen_row_label() -> &'static str {
    t!("Measured frame generation")
}

pub(super) fn framegen_request_row_label() -> &'static str {
    t!("Frame generation request")
}

pub(crate) fn format_framegen_summary(snapshot: &FrameGenSnapshot) -> String {
    match &snapshot.state {
        FrameGenState::NotRequested => t!("No session frame-generation request").to_owned(),
        FrameGenState::InstalledInactive => t!("LSFG installed; no valid session request").to_owned(),
        FrameGenState::Unavailable => t!("LSFG requested; layer unavailable").to_owned(),
        FrameGenState::Requested { multiplier, present_mode: Some(mode) } =>
            t!("LSFG requested: {multiplier}x ({mode})", multiplier = multiplier, mode = mode),
        FrameGenState::Requested { multiplier, .. } =>
            t!("LSFG requested: {multiplier}x", multiplier = multiplier),
    }
}

pub(super) fn format_inventory(snapshot: &FrameGenSnapshot) -> Option<String> {
    let mut parts = snapshot.installed_layers.clone();
    if snapshot.backend == FrameGenBackend::LsfgVk {
        if snapshot.cli_path.is_some() { parts.push("LSFG CLI"); }
        if snapshot.layer_manifest.is_some() && !parts.iter().any(|n| matches!(*n, "LSFG-VK" | "LSFG-SGSR")) {
            parts.push("LSFG-VK");
        }
    }
    (!parts.is_empty()).then(|| t!("Installed Vulkan components: {components}", components = parts.join(", ")))
}

/// Separate observed fields, never a display refresh rate, target, or calculated multiple.
pub(super) fn layer_readouts(report: Option<LayerReport>) -> [String; 3] {
    let r = report.unwrap_or_default();
    let missing = t!("Not measured");
    let rate = |n: Option<u32>| match n {
        None => missing.to_owned(),
        Some(v @ 1..=999) => format!("0.{v:03}").trim_end_matches('0').to_owned(),
        Some(v) => format!("{:.1}", f64::from(v) / 1000.0),
    };
    [rate(r.native_mfps), rate(r.output_mfps),
        r.generated_count.map_or_else(|| missing.to_owned(), |v| v.to_string())]
}

/// Only producer evidence with generation enabled and not in pass-through is positive.
/// A native-only sample is not proof that a saved request is effective.
pub(super) fn observed_framegen(report: Option<LayerReport>) -> bool {
    // An active layer can present ordinary frames before it generates its
    // first frame. Neither output FPS nor a zero counter proves generation.
    report.is_some_and(|r| r.generated_count.is_some_and(|count| count > 0))
}

/// The UI explicitly distinguishes layer requests/installation from scanout
/// observation and from what the layer actually counted.
pub(super) fn format_scanout_hint(snapshot: &FrameGenSnapshot, direct: bool, virtual_output: bool) -> &'static str {
    if virtual_output { t!("Virtual output; no physical scanout") }
    else if direct { t!("Direct scanout observed") }
    else if snapshot.direct_scanout_preserved { t!("Direct scanout eligible; not confirmed") }
    else { t!("Scanout not confirmed with this frame-generation request") }
}

#[cfg(test)]
mod tests {

    #[test]
    fn m54m_native_hud_levels_and_readbacks_survive_close_and_app_aba_without_old_measurements() {
        use super::super::{
            ManagedHudSession, NativeQamPaintScope, SteamRailTab,
            hud_state::{CoveredHudVisit, preview_level},
        };
        use crate::overlay::PerfOverlayLevel::{DetailVertical, FpsOnly, FullVertical, HorizontalBar, Off};
        use std::time::{Duration, Instant, UNIX_EPOCH};

        let wall = UNIX_EPOCH + Duration::from_secs(100);
        let mono = Instant::now();
        let ms = Duration::from_millis;
        let a = ManagedHudSession {
            owner: 7, launch_epoch: 8, login: 9, app: 42, playing_revision: 10,
            game_instance: 11, wake: 12,
        };
        let b = ManagedHudSession { app: 43, game_instance: 12, ..a };
        let a_relaunch = ManagedHudSession { playing_revision: 13, game_instance: 14, ..a };
        let cover = |session, visit, frame| CoveredHudVisit::new(session, NativeQamPaintScope {
            viewport: egui::ViewportId::ROOT, pass: frame, instance: 2, visit, page: 4,
            tab: SteamRailTab::Performance,
        }, Some(6), frame);
        let measure = |key: Launch, tick, fields: &str| {
            let stamp = wall + ms(tick);
            let data = format!(r#"{{"app_id":"{}","launch_revision":{},{fields}}}"#, key.0, key.1);
            let report = parse_layer_report(data.as_bytes(), key).unwrap()
                .seal_sample(stamp, stamp, mono + ms(tick)).unwrap();
            FrameGenSnapshot { launch: Some(key), report: Some((stamp, report)), ..Default::default() }
        };
        let read = |snap: &mut FrameGenSnapshot, key, since, tick| {
            let report = snap.take_qam_readout_at(key, wall + ms(since), wall + ms(tick), mono + ms(tick));
            layer_readouts(report.map(|(_, report)| report))
        };
        let missing = t!("Not measured");
        let unknown = [missing; 3];

        let first = cover(a, 3, 10);
        assert_eq!(preview_level(first, first, Some(FpsOnly)), Some(FpsOnly));
        let a_key = (42, 10);
        let mut a_native = measure(a_key, 2, r#""fg_active":false,"native_fps":57.0,"output_fps":199.0,"actual_gen_frames":999"#);
        assert_eq!(read(&mut a_native, a_key, 1, 2), ["57.0", missing, missing]);
        let bar = cover(a, 3, 11);
        assert_eq!(preview_level(bar, bar, Some(HorizontalBar)), Some(HorizontalBar));

        assert_eq!(preview_level(None, bar, Some(HorizontalBar)), None, "closed drawer");
        let b_visit = cover(b, 4, 12);
        assert_eq!(preview_level(b_visit, bar, Some(DetailVertical)), None, "old game witness");
        let mut unrelated = a_native.clone();
        assert_eq!(read(&mut unrelated, (43, 10), 1, 3), unknown);
        assert!(unrelated.report.is_none());
        assert_eq!(preview_level(b_visit, b_visit, Some(DetailVertical)), Some(DetailVertical));

        let a_again = cover(a_relaunch, 5, 13);
        assert_eq!(preview_level(a_again, bar, Some(FullVertical)), None, "same AppID, new launch");
        assert_eq!(read(&mut a_native, (42, 13), 1, 4), unknown);
        assert!(a_native.report.is_none(), "a denied report cannot come back after A→B→A");
        assert_eq!(preview_level(a_again, a_again, Some(FullVertical)), Some(FullVertical));
        let mut at_open = measure((42, 13), 5, r#""native_fps":93.0"#);
        assert_eq!(read(&mut at_open, (42, 13), 5, 6), unknown, "same stamp as opening is not fresh");
        let mut recovered = measure((42, 13), 6, r#""native_fps":61.0"#);
        assert_eq!(read(&mut recovered, (42, 13), 5, 6), ["61.0", missing, missing]);
        assert_eq!(preview_level(a_again, a_again, Some(Off)), None);
    }

    use super::*;

    #[test]
    fn m51w_same_app_backend_and_native_resume_never_borrow_generation_count() {
        use std::time::{Duration, Instant, UNIX_EPOCH};
        let origin = UNIX_EPOCH + Duration::from_secs(500);
        let mono = Instant::now();
        let sec = Duration::from_secs;
        let launch = (42, 7);
        let mut life = ReportLifetime::default();
        let mut window = QamCounterWindow::default();
        let mut epoch = QamReportEpoch::default();
        let mut hud = StandaloneHudSampler::default();
        hud.select_scope(Some(launch), Some(3), StandaloneRead::ReportOnly, origin, mono);
        let packet = |stamp: u64, detail: &str| {
            let when = origin + sec(stamp);
            let raw = format!(r#"{{"app_id":"42","launch_revision":7,{detail}}}"#);
            let report = parse_current_file(raw.as_bytes(), launch, origin, when, when)
                .unwrap().seal_sample(when, when, mono + sec(stamp)).unwrap();
            Some((when, report))
        };
        let active = |backend: &str, count: u64| format!(
            r#""fg_active":true,"fg_backend":{backend},"multiplier":2,"native_fps":41.25,"output_fps":78.5,"actual_gen_frames":{count}"#
        );
        let mut since = 0;
        let project = |life: &mut ReportLifetime, window: &mut QamCounterWindow,
                       epoch: &mut QamReportEpoch, hud: &mut StandaloneHudSampler,
                       since: u64, tick: u64, sample, wanted: [Option<u32>; 2], count: Option<u64>| {
            let now = mono + sec(tick);
            let wall = origin + sec(tick);
            let mut snap = FrameGenSnapshot { launch: Some(launch), report: sample, ..Default::default() };
            assert!(!epoch.observe_clock(now, wall));
            let sample_for_qam = snap.take_qam_readout_at(launch, origin + sec(since), wall, now)
                .filter(|&(stamp, report)| epoch.allows(stamp, report));
            let current = life.read_qam(sample_for_qam, launch, now, wall);
            let advanced = window.observe(current.map(|(stamp, report, _)| (stamp, report)));
            assert!(epoch.confirm(current.map(|(stamp, _, until)| (stamp, until)), now));
            let qam = current.map(|(_, mut report, _)| {
                if !advanced && report.generated_count != Some(0) { report.generated_count = None; }
                report
            });
            hud.observed = Some(Observed { launch, output_generation: hud.output_generation,
                at: now, layer: sample, direct: None });
            let (metrics, staged, _) = hud.readout_at(launch, now, wall);
            let rates = |r: Option<LayerReport>| [r.and_then(|r| r.native_mfps), r.and_then(|r| r.output_mfps)];
            assert_eq!(rates(qam), wanted, "QAM rates at {tick}");
            assert_eq!(rates(staged), wanted, "HUD rates at {tick}");
            assert_eq!(metrics.output_fps, wanted[1].map(|n| n as f32 / 1000.0));
            assert_eq!(qam.and_then(|r| r.generated_count), count, "QAM counter at {tick}");
            assert_eq!(metrics.generated, count, "HUD counter at {tick}");
            assert_eq!(staged.and_then(|r| r.generated_count), count);
            assert_eq!(observed_framegen(qam), count.is_some_and(|n| n > 0));
        };
        let measured = [Some(41_250), Some(78_500)];
        macro_rules! read {
            ($tick:expr, $sample:expr, $rates:expr, $counter:expr) => {
                project(&mut life, &mut window, &mut epoch, &mut hud,
                    since, $tick, $sample, $rates, $counter)
            }
        }
        read!(1, packet(1, &active(r#""lsfg""#, 10)), measured, None);
        read!(2, packet(2, &active(r#""lsfg""#, 11)), measured, Some(11));
        // Same AppID, launch revision, multiplier, dimensions and FPS.
        // Another backend's lifetime total cannot prove an increment.
        read!(3, packet(3, &active(r#""odin""#, 100)), measured, None);
        let odin = packet(4, &active(r#""odin""#, 101));
        read!(4, odin, measured, Some(101));
        // Same timestamp and total, but contradictory producer identity.
        read!(4, packet(4, &active(r#""lsfg""#, 101)), measured, None);
        read!(4, odin, measured, None);
        read!(5, packet(5, &active(r#""odin""#, 102)), measured, None);
        let old = packet(6, &active(r#""odin""#, 103));
        read!(6, old, measured, Some(103));

        read!(7, packet(7, r#""fg_active":false,"fg_backend":"odin","native_fps":62,"output_fps":124,"actual_gen_frames":999"#),
            [Some(62_000), None], None);
        read!(8, old, [None, None], None);
        read!(9, packet(9, &active(r#""lsfg""#, 0)), measured, Some(0));
        read!(10, packet(10, &active(r#""lsfg""#, 1)), measured, Some(1));
        read!(11, packet(11, r#""fg_active":true,"fg_backend":"lsfg","multiplier":2,"native_fps":0,"output_fps":0,"actual_gen_frames":50"#),
            [Some(0), Some(0)], None);
        read!(12, packet(12, &active(r#""lsfg""#, 51)), measured, None);
        let before_hide = packet(13, &active(r#""lsfg""#, 52));
        read!(13, before_hide, measured, Some(52));

        // Same launch, distinct shown visit, delayed worker payload.
        hud.hide();
        since = 14;
        hud.select_scope(Some(launch), Some(3), StandaloneRead::ReportOnly, origin + sec(since), mono + sec(since));
        life = ReportLifetime::default();
        window = QamCounterWindow::default();
        epoch = QamReportEpoch::default();
        read!(15, before_hide, [None, None], None);
        read!(16, packet(16, &active(r#""lsfg""#, 200)), measured, None);
        let latest = packet(17, &active(r#""lsfg""#, 201));
        read!(17, latest, measured, Some(201));
        read!(22, latest, [None, None], None);
        read!(23, packet(23, &active(r#""lsfg""#, 0)), measured, Some(0));
    }

    #[test]
    fn m51w_explicit_unrecognized_backend_is_not_a_positive_counter_stream() {
        use std::time::{Duration, Instant, UNIX_EPOCH};
        let origin = UNIX_EPOCH + Duration::from_secs(100);
        let now = Instant::now();
        let key = (9, 2);
        let mut window = QamCounterWindow::default();
        let sec = Duration::from_secs;
        let mut read = |tick: u64, backend: &str, count: u64, visible: Option<u64>| {
            let raw = format!(r#"{{"app_id":"9","launch_revision":2,"fg_active":true,"multiplier":2,"native_fps":39,"output_fps":71,"actual_gen_frames":{count}{backend}}}"#);
            let stamp = origin + sec(tick);
            let report = parse_layer_report(raw.as_bytes(), key).unwrap()
                .seal_sample(stamp, stamp, now + sec(tick)).unwrap();
            assert_eq!((report.native_mfps, report.output_mfps), (Some(39_000), Some(71_000)));
            let advancing = window.observe(Some((stamp, report)));
            assert_eq!(report.generated_count.filter(|&n| n == 0 || advancing), visible);
        };
        // Established legacy support remains, without bridging to a typed backend.
        read(1, "", 20, None);
        read(2, "", 21, Some(21));
        read(3, r#","fg_backend":"lsfg""#, 22, None);
        read(4, r#","fg_backend":"lsfg""#, 23, Some(23));
        read(5, r#","fg_backend":"unknown""#, 24, None);
        read(6, r#","fg_backend":"unknown""#, 25, None);
        read(7, r#","fg_backend":false"#, 0, Some(0));
        read(8, r#","fg_backend":"odin""#, 26, None);
        read(9, r#","fg_backend":"odin""#, 27, Some(27));
    }

    #[test]
    fn w52_m25j_qam_counter_conflict_cannot_seed_a_new_increment() {
        use std::time::{Duration, Instant, UNIX_EPOCH};

        let launch = (42, 5);
        let wall = UNIX_EPOCH + Duration::from_secs(100);
        let now = Instant::now();
        let base = LayerReport {
            launch, native_mfps: Some(41_300), output_mfps: Some(81_700), ..Default::default()
        };
        // Count withdrawal (pass-through or an unreadable counter), a fresh
        // replay of the same stamp, and a false same-stamp zero cannot
        // authorize generation. The next valid timestamp is a new baseline.
        for conflicting in [None, Some(0), Some(402)] {
            let mut life = ReportLifetime::default();
            let mut window = QamCounterWindow::default();
            let mut read = |tick, stamp, generated_count, expected_count, expected_active| {
                let at = now + Duration::from_secs(tick);
                let stamp = wall + Duration::from_secs(stamp);
                let r = LayerReport { generated_count, ..base };
                let (_, current, _) = life.read_qam(
                    Some((stamp, r)), launch, at, wall + Duration::from_secs(tick)
                ).unwrap();
                assert_eq!((current.native_mfps, current.output_mfps),
                    (base.native_mfps, base.output_mfps));
                assert_eq!(current.generated_count, expected_count);
                assert_eq!(window.observe(Some((stamp, current))), expected_active);
            };
            read(1, 1, Some(400), Some(400), false);
            read(2, 2, Some(401), Some(401), true);
            read(3, 2, conflicting, None, false);
            read(3, 2, Some(401), None, false);
            read(3, 2, Some(0), None, false);
            read(4, 4, Some(403), Some(403), false);
            read(5, 5, Some(404), Some(404), true);
            read(6, 6, Some(0), Some(0), false);
        }
    }

    #[test]
    fn w53_m42l_producer_multiplier_boundary_preserves_only_measured_rates() {
        use std::time::{Duration, Instant, UNIX_EPOCH};

        let launch = (42, 5);
        let origin = UNIX_EPOCH + Duration::from_secs(100);
        let now = Instant::now();
        let mut qam = ReportLifetime::default();
        let mut counter = QamCounterWindow::default();
        let mut hud = StandaloneHudSampler::default();
        hud.select_scope(Some(launch), Some(4), StandaloneRead::ReportOnly, origin, now);
        let mut read = |tick, sequence, multiplier: &str, total, expected| {
            let stamp = origin + Duration::from_secs(sequence);
            let at = now + Duration::from_secs(tick);
            let wall = origin + Duration::from_secs(tick);
            let bytes = format!(
                r#"{{"app_id":"42","launch_revision":5,"fg_active":true,"native_fps":61.25,"output_fps":120,"multiplier":{multiplier},"actual_gen_frames":{total}}}"#,
            );
            let report = parse_layer_report(bytes.as_bytes(), launch).unwrap();
            let (_, current, _) = qam.read_qam(Some((stamp, report)), launch, at, wall).unwrap();
            let advancing = counter.observe(Some((stamp, current)));
            let count = current.generated_count.filter(|&n| n == 0 || advancing);
            assert_eq!(count, expected, "QAM at tick {tick}");
            assert_eq!((current.native_mfps, current.output_mfps), (Some(61_250), Some(120_000)));

            hud.observed = Some(Observed {
                launch, output_generation: Some(4), at, layer: Some((stamp, report)), direct: None,
            });
            let (metrics, staged, _) = hud.readout_at(launch, at, wall);
            let staged = staged.unwrap();
            assert_eq!(metrics.generated, expected, "HUD at tick {tick}");
            assert_eq!(metrics.output_fps, Some(120.0));
            assert_eq!((staged.native_mfps, staged.output_mfps), (Some(61_250), Some(120_000)));
        };

        read(1, 1, "2", 40, None);
        read(2, 2, "2", 41, Some(41));
        read(3, 3, "3", 42, None); // The first 3x receipt has no 3x counter predecessor.
        read(4, 4, "3", 43, Some(43));
        read(5, 5, "3", 43, None); // New receipt, same count: real output, no live generation.
        read(6, 6, "3", 44, Some(44));
        read(7, 6, "2", 44, None); // Same stamp, same rates/count, contradictory mode.
        read(7, 6, "3", 44, None); // Replaying either version cannot re-arm this receipt.
        read(8, 8, "3", 45, None); // The contradiction cannot seed a new increment.
        read(9, 9, "3", 46, Some(46));
        read(10, 10, "null", 47, None); // Legacy metadata is not a bridge between modes.
        read(11, 11, "null", 48, Some(48));
    }

    #[test]
    fn w52_same_stamp_changed_rate_is_not_a_new_current_receipt() {
        use std::time::{Duration,Instant,UNIX_EPOCH};
        let launch=(42,5);
        let stamp=UNIX_EPOCH+Duration::from_secs(100);
        let wall=stamp+Duration::from_secs(1);
        let now=Instant::now();
        let mut life=ReportLifetime::default();
        let first=parse_layer_report(br#"{"app_id":"42","launch_revision":5,"fg_active":true,"native_fps":41.3,"output_fps":81.7}"#,launch).unwrap();
        let changed=parse_layer_report(br#"{"app_id":"42","launch_revision":5,"fg_active":true,"native_fps":54.5,"output_fps":110.1}"#,launch).unwrap();
        assert!(life.read_qam(Some((stamp,first)),launch,now,wall).is_some());
        assert!(life.read_qam(Some((stamp,changed)),launch,now,wall).is_none());
        assert!(life.read_qam(Some((stamp,first)),launch,now,wall).is_none());
        let next=stamp+Duration::from_secs(1);
        assert_eq!(life.read_qam(Some((next,changed)),launch,now,wall).unwrap().1.output_mfps,Some(110100));
    }

    #[test]
    fn w52_same_stamp_counter_dispute_withdraws_zero_in_both_readers() {
        use std::time::{Duration, Instant, UNIX_EPOCH};
        let launch = (42, 5);
        let origin = UNIX_EPOCH + Duration::from_secs(100);
        let now = Instant::now();
        let base = LayerReport {
            launch,
            native_mfps: Some(41_300),
            output_mfps: Some(81_700),
            generated_count: Some(30),
            ..Default::default()
        };
        let mut qam = ReportLifetime::default();
        let mut qam_counter = QamCounterWindow::default();
        let mut hud = StandaloneHudSampler::default();
        hud.select_scope(Some(launch), Some(4), StandaloneRead::ReportOnly, origin, now);
        let mut read = |tick, stamp, count, expected| {
            let at = now + Duration::from_millis(tick);
            let wall = origin + Duration::from_millis(tick);
            let stamp = origin + Duration::from_millis(stamp);
            let report = LayerReport { generated_count: count, ..base };
            let (stamp, qam, _) = qam.read_qam(Some((stamp, report)), launch, at, wall).unwrap();
            let advancing = qam_counter.observe(Some((stamp, qam)));
            let count = qam.generated_count.filter(|&value| value == 0 || advancing);
            assert_eq!(count, expected, "QAM at tick {tick}");
            assert_eq!((qam.native_mfps, qam.output_mfps), (Some(41_300), Some(81_700)));

            hud.observed = Some(Observed {
                launch, output_generation: Some(4), at, layer: Some((stamp, report)), direct: None,
            });
            let (hud, staged, _) = hud.readout_at(launch, at, wall);
            assert_eq!(hud.generated, expected, "HUD at tick {tick}");
            let staged = staged.unwrap();
            assert_eq!((staged.native_mfps, staged.output_mfps), (Some(41_300), Some(81_700)));
        };
        read(1, 1, Some(30), None);
        read(2, 2, Some(31), Some(31));
        read(3, 2, Some(0), None); // replaced mtime is not a measured zero
        read(4, 2, Some(31), None); // not resurrected by replacing the original content
        read(5, 5, Some(99), None); // first new receipt is a fresh baseline
        read(6, 6, Some(100), Some(100));
        read(7, 7, Some(0), Some(0)); // genuine zero on a distinct receipt
        read(8, 7, None, None);
        read(9, 7, Some(0), None); // missing count and zero are different receipts
        read(10, 10, Some(0), Some(0));
    }

    #[test]
    fn w52_pipeline_preference_is_scoped_saved_summary_not_live_evidence() {
        let ctx = egui::Context::default();
        let now = std::time::Instant::now();
        let scope = PipelinePreferenceScope::new(7,8,42,9,ctx.viewport_id(),10).unwrap();
        let intent = game_pipeline_intent_with_strict("ENABLE_LSFG_VK=1 LSFG_MULTIPLIER=3 %command%", true);
        publish_pipeline_preference(&ctx,Some(scope),Some(intent),now);
        assert_eq!(current_pipeline_preference(&ctx,scope,now).unwrap().intent,Some(intent));
        assert!(intent.saved_label().contains("3x"));
        assert!(intent.saved_label().contains(t!("Saved for the next launch")));
        assert!(!observed_framegen(None));
        for replaced in [
            PipelinePreferenceScope { owner: 10, ..scope },
            PipelinePreferenceScope { login_epoch: 9, ..scope },
            PipelinePreferenceScope { launch_revision: 10, ..scope },
            PipelinePreferenceScope { app: 43, ..scope },
            PipelinePreferenceScope { configure: 11, ..scope },
            PipelinePreferenceScope { viewport: egui::ViewportId::from_hash_of("different"), ..scope },
        ] { assert!(current_pipeline_preference(&ctx,replaced,now).is_none()); }
        assert!(current_pipeline_preference(&ctx,scope,now+PIPELINE_PREFERENCE_AGE).is_none());
        publish_pipeline_preference(&ctx,Some(scope),None,now);
        assert!(current_pipeline_preference(&ctx,scope,now).unwrap().intent.is_none());
        publish_pipeline_preference(&ctx,None,None,now);
        assert!(current_pipeline_preference(&ctx,scope,now).is_none());
    }

    #[test]
    fn configuration_and_installation_do_not_create_frame_or_scanout_evidence() {
        let off = detect_framegen_from(false, false, &FrameGenEnv::default());
        assert_eq!(off.state, FrameGenState::NotRequested);
        assert!(off.direct_scanout_preserved);
        assert_eq!(format_scanout_hint(&off, false, false), t!("Direct scanout eligible; not confirmed"));
        assert_eq!(format_scanout_hint(&off, true, true), t!("Virtual output; no physical scanout"));
        let config = FrameGenEnv { enable_lsfg_vk: Some("1".into()), multiplier: Some("12".into()),
            present_mode: Some(" FIFO ".into()), ..Default::default() };
        let missing = detect_framegen_from(true, false, &config);
        assert_eq!(missing.state, FrameGenState::Unavailable);
        let configured = detect_framegen_from(false, true, &config);
        assert_eq!(configured.state, FrameGenState::Requested { multiplier: 4, present_mode: Some("fifo".into()) });
        assert!(format_framegen_summary(&configured).contains("4x"));
        assert_eq!(configured.report, None);
        assert!(!configured.direct_scanout_preserved);
        for invalid in ["0", "1", "no", "-1"] { assert_eq!(parse_lsfg_multiplier(Some(invalid)), None); }
        assert_eq!(parse_lsfg_multiplier(None), Some(2));
        assert_eq!(sanitize_present_mode(Some("bad\\nmode")), None);
    }

    #[test]
    fn inventory_checks_exact_six_user_layers_without_treating_other_layers_as_lsfg() {
        let home = std::path::Path::new("synthetic-home");
        let mut visited = Vec::new();
        let (other, lsfg) = probe_user_layers(Some(home), |path| {
            visited.push(path.clone());
            (!path.file_name().unwrap().to_string_lossy().contains("LSFG")).then_some(path)
        });
        assert_eq!(visited.len(), 6);
        assert!(visited.iter().all(|path| path.parent() == Some(home.join(USER_LAYER_DIR).as_path())));
        assert_eq!(other, ["MAKO", "Vela NPU", "Vela SR", "Aurora overlay"]);
        assert!(lsfg.is_none());
        let (all, lsfg) = probe_user_layers(Some(home), Some);
        assert_eq!(all.len(), 6);
        assert!(lsfg.unwrap().ends_with("VkLayer_LSFGVK_ARM64_frame_generation.json"));
    }

    #[test]
    fn w35_report_scopes_legacy_and_revisioned_files_to_this_game_and_window() {
        use std::time::{Duration, UNIX_EPOCH};
        let since = UNIX_EPOCH + Duration::from_millis(10_100);
        let when = since + Duration::from_secs(1);
        let legacy = br#"{"app_id":"7","native_fps":41,"fg_active":true,"output_fps":76,"actual_gen_frames":0}"#;
        let parse = |bytes: &[u8], key, time, now| parse_current_file(bytes, key, since, time, now);
        let key = (7, 11);
        let r = parse(legacy, key, when, when + HUD_MAX_AGE).unwrap();
        assert!(r.legacy);
        assert_eq!((r.native_mfps, r.output_mfps, r.generated_count), (Some(41000), Some(76000), Some(0)));
        assert_eq!(parse(legacy, (8, 11), when, when), None);
        assert_eq!(parse(legacy, key, since - Duration::from_millis(1), since), None);
        assert_eq!(parse(legacy, key, since + Duration::from_millis(3), when), None);
        assert_eq!(parse(legacy, key, when, when + HUD_MAX_AGE + Duration::from_millis(1)), None);
        assert_eq!(parse(legacy, key, when, since), None);
        let explicit = br#"{"app_id":"7","launch_revision":11,"native_fps":41}"#;
        assert!(!parse(explicit, key, since, since).unwrap().legacy);
        assert_eq!(parse(explicit, (7, 12), when, when), None);
        assert_eq!(parse(explicit, key, when, when + HUD_MAX_AGE + Duration::from_secs(1)), None);
        for raw in ["null", "false", "10", r#""11""#] {
            let payload = format!(r#"{{"app_id":"7","launch_revision":{raw},"sgsr_active":false}}"#);
            assert_eq!(parse(payload.as_bytes(), key, when, when), None);
        }
    }

    #[test]
    fn w35_sgsr_dimensions_are_optional_and_never_imply_generated_frames() {
        let r = parse_layer_report(br#"{"app_id":"7","sgsr_active":true,"render_width":1280,"render_height":720,"output_width":1920,"output_height":1080,"multiplier":4}"#, (7, 11)).unwrap();
        assert_eq!((r.sgsr_active, r.render_size, r.output_size), (Some(true), Some((1280,720)), Some((1920,1080))));
        assert_eq!((r.native_mfps,r.output_mfps,r.generated_count), (None,None,None));
        assert!(!observed_framegen(Some(r)));
        let off = parse_layer_report(br#"{"app_id":"7","sgsr_active":false,"render_width":1280,"output_width":0,"output_height":65536}"#, (7,11)).unwrap();
        assert_eq!((off.sgsr_active,off.render_size,off.output_size), (Some(false),None,None));
        assert!(parse_layer_report(br#"{"app_id":"7","sgsr_active":"true","multiplier":2}"#, (7,11)).is_none());
    }

    #[test]
    fn w35_umask_same_private_group_only_and_never_world_or_foreign_owner() {
        let local = "passwd: files\ngroup: files\n";
        let users = "root:x:0:0::/:/bin/sh\nodin:x:1001:1002::/:/bin/sh";
        let groups = "root:x:0:\nodin:x:1002:odin";
        let private = |nss: &str, passwd: &str, group: &str| local_user_private_group(nss, passwd, group, 1001, 1002);
        assert!(private(local, users, groups));
        assert!(private(local, users, "odin:x:1002:"));
        assert!(!private(local, users, "odin:x:1002:odin,other"));
        assert!(!private(local, &format!("{users}\nother:x:1010:1002::/:/bin/sh"), groups));
        assert!(!private(local, users, "users:x:1002:"));
        assert!(!private("passwd: files sss\ngroup: files", users, groups));
        assert!(!private("passwd: files\ngroup: files\ninitgroups: ldap", users, groups));
        let mode = |owner, group, bits, verified| trusted_mode(owner, group, bits, 1001, 1002, || verified);
        for bits in [0o775,0o664] {
            assert!(mode(1001, 1002, bits, true));
            assert!(!mode(1001, 1002, bits, false)); // unproven group, or an ACL
            assert!(!mode(1001, 2000, bits, true));
            assert!(!mode(1002, 1002, bits, true));
            assert!(!mode(1001, 1002, bits | 0o002, true));
        }
        assert!(mode(1001, 2000, 0o644, false));
    }

    #[test]
    fn s05_09_stale_layer_report_clears_on_game_switch_or_exit() {
        use std::time::{Duration, SystemTime};
        let key = (7, 3);
        let bytes = br#"{"app_id":"7","launch_revision":3,"fg_active":true,"native_fps":41,"output_fps":81}"#;
        let r = parse_layer_report(bytes, key).unwrap();
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(10);
        let sample = || FrameGenSnapshot { launch: Some(key), report: Some((at, r)), ..Default::default() };
        let mut live = sample();
        assert_eq!(live.take_current_readout(Some(key), at + HUD_MAX_AGE), Some(r));
        for (next, now) in [(Some((8, 3)), at), (Some((7, 4)), at), (None, at),
            (Some(key), at - Duration::from_millis(1)), (Some(key), at + HUD_MAX_AGE + Duration::from_millis(1))] {
            let mut snap = sample();
            assert_eq!(snap.take_current_readout(next, now), None);
            assert!(snap.report.is_none());
            assert_eq!(snap.take_current_readout(Some(key), at), None);
        }
        assert_eq!(parse_layer_report(bytes, (8, 3)), None);
        assert_eq!(parse_layer_report(bytes, (7, 4)), None);
    }

    #[test]
    fn w37_readout_clock_correction_does_not_extend_a_sample() {
        use std::time::{Duration, Instant, SystemTime};
        let key = (7, 11);
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(90);
        let mono = Instant::now();
        let raw = br#"{"app_id":"7","launch_revision":11,"fg_active":true,"output_fps":119.3,"actual_gen_frames":19}"#;
        let r = parse_layer_report(raw, key).unwrap()
            .seal_sample(wall, wall + Duration::from_secs(4), mono).unwrap();
        let cache = FrameGenSnapshot { launch: Some(key), report: Some((wall, r)), ..Default::default() };
        let after_step = wall + Duration::from_secs(2);
        assert_eq!(cache.measured_at(Some(key), after_step, mono + Duration::from_secs(1)), Some(r));
        assert_eq!(cache.measured_at(Some(key), after_step, mono + Duration::from_millis(1001)), None);
        assert_eq!(cache.measured_at(Some((8, 11)), after_step, mono), None);
        assert_eq!(cache.measured_at(Some((7, 12)), after_step, mono), None);
        assert_eq!(cache.measured_at(None, after_step, mono), None);
        assert!(parse_layer_report(raw, (7, 0)).is_none());
        assert!(parse_layer_report(br#"{"app_id":"7","native_fps":60}"#, (7, 0)).is_none());
    }

    #[test]
    fn w37_passthrough_or_untyped_status_never_reuses_generated_counter() {
        let key = (7, 11);
        for (extra, expected) in [("", Some(19)), (",\"passthrough_active\":false", Some(19)),
            (",\"passthrough_active\":true", None), (",\"passthrough_active\":\"false\"", None)] {
            let raw = format!(r#"{{"app_id":"7","launch_revision":11,"fg_active":true,"native_fps":59.2,"output_fps":119.3,"actual_gen_frames":19,"multiplier":4{extra}}}"#);
            let r = parse_layer_report(raw.as_bytes(), key).unwrap();
            assert_eq!((r.native_mfps, r.output_mfps, r.generated_count), (Some(59200), Some(119300), expected));
            assert_eq!(observed_framegen(Some(r)), expected.is_some());
        }
    }

    #[test]
    fn measured_native_output_and_generated_counts_are_separate_and_scoped() {
        let bytes = br#"{"app_id":"7","launch_revision":3,"fg_active":true,"native_fps":41.5,"output_fps":79.8,"actual_gen_frames":109}"#;
        let r = parse_layer_report(bytes, (7, 3)).unwrap();
        assert_eq!((r.native_mfps, r.output_mfps, r.generated_count), (Some(41500), Some(79800), Some(109)));
        let now = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(50);
        let snap = FrameGenSnapshot { launch: Some((7, 3)), report: Some((now, r)), ..Default::default() };
        assert_eq!(snap.measured_for(Some((7, 3)), now), Some(r));
        assert_eq!(snap.measured_for(None, now), None);
        assert_eq!(snap.measured_for(Some((7, 4)), now), None);
        assert_eq!(parse_layer_report(bytes, (7, 4)), None);
        assert!(parse_layer_report(br#"{"app_id":"7","native_fps":42}"#, (7, 3)).unwrap().legacy);
        for output in ["null", "-9", "10000", r#""inf""#] {
            let raw = format!(r#"{{"app_id":"7","launch_revision":3,"fg_active":true,"native_fps":50,"output_fps":{output},"multiplier":2}}"#);
            let partial = parse_layer_report(raw.as_bytes(), (7, 3)).unwrap();
            assert_eq!((partial.native_mfps, partial.output_mfps, partial.generated_count), (Some(50000), None, None));
        }
        assert_eq!(snap.measured_for(Some((7, 3)), now + std::time::Duration::from_secs(6)), None);
        assert_eq!(snap.measured_for(Some((7, 3)), now - std::time::Duration::from_secs(1)), None);
        assert_eq!(layer_readouts(Some(r)), ["41.5", "79.8", "109"]);
        assert!(observed_framegen(Some(r)));
        assert_eq!(parse_layer_report(bytes, (8, 3)), None);
        let no_fg = br#"{"app_id":"7","launch_revision":3,"fg_active":false,"native_fps":60,"output_fps":120,"actual_gen_frames":100}"#;
        assert_eq!(parse_layer_report(no_fg, (7, 3)), Some(LayerReport { launch: (7, 3), native_mfps: Some(60000), ..Default::default() }));
        assert_eq!(parse_layer_report(br#"{"app_id":"7","launch_revision":3,"multiplier":4,"refresh_hz":120}"#, (7, 3)), None);
        assert_eq!(layer_readouts(None), [t!("Not measured"); 3]);
        let only_output = parse_layer_report(br#"{"app_id":"7","launch_revision":3,"fg_active":true,"output_fps":0}"#, (7, 3));
        assert_eq!(layer_readouts(only_output), [t!("Not measured"), "0.0", t!("Not measured")]);
        assert!(!observed_framegen(parse_layer_report(no_fg, (7, 3))));
        assert!(!observed_framegen(None));
        assert_eq!(USER_LAYERS.len(), 6);
    }
}

#[cfg(test)]
mod m45x_vrr_osd_tests {
    use super::*;
    use std::time::{Duration, Instant, UNIX_EPOCH};

    #[test]
    fn w53_qam_card_checks_a_b_a_and_reopen_before_reusing_any_readout_field() {
        let wall = UNIX_EPOCH + Duration::from_secs(900);
        let mono = Instant::now();
        let ms = Duration::from_millis(1);
        let a = (41, 7);
        let b = (42, 7); // An AppID change alone retires the old report.
        let a_next = (41, 8);
        let sample = |owner: Launch, tick: u32, detail: &str| {
            let stamp = wall + tick * ms;
            let json = format!(r#"{{"app_id":"{}","launch_revision":{},"fg_active":true,{detail}}}"#,
                owner.0, owner.1);
            let report = parse_layer_report(json.as_bytes(), owner).unwrap()
                .seal_sample(stamp, stamp, mono + tick * ms).unwrap();
            Some((stamp, report))
        };
        let mut visit = (QamReportEpoch::default(), ReportLifetime::default(), QamCounterWindow::default());
        let rows = |visit: &mut (QamReportEpoch, ReportLifetime, QamCounterWindow),
                    launch, opened: u32, tick: u32, report, accepted: bool| {
            let mut local = FrameGenSnapshot { launch: Some(launch), report, ..Default::default() };
            let now = mono + tick * ms;
            let wall_now = wall + tick * ms;
            assert!(!visit.0.observe_clock(now, wall_now));
            let ready = local.take_qam_readout_at(launch, wall + opened * ms, wall_now, now)
                .filter(|&(stamp, r)| visit.0.allows(stamp, r));
            let current = visit.1.read_qam(ready, launch, now, wall_now);
            assert_eq!(current.is_some(), accepted, "report authorization at {tick}");
            if !accepted { assert!(local.report.is_none(), "stale cache at {tick}"); }
            let advancing = visit.2.observe(current.map(|(stamp, r, _)| (stamp, r)));
            assert!(visit.0.confirm(current.map(|(stamp, _, until)| (stamp, until)), now));
            let projected = current.map(|(_, mut r, _)| {
                if !advancing && r.generated_count != Some(0) { r.generated_count = None; }
                r
            });
            (layer_readouts(projected), projected.map(LayerReport::upscale).unwrap_or_default(),
                observed_framegen(projected))
        };
        let missing = t!("Not measured");
        let empty = || ([missing.to_owned(), missing.to_owned(), missing.to_owned()],
            Default::default(), false);
        let richly_measured = r#""native_fps":40,"output_fps":95,
            "actual_gen_frames":201,"sgsr_active":true,"render_width":1280,
            "render_height":720,"output_width":1920,"output_height":1080"#;
        let first = rows(&mut visit, a, 0, 1, sample(a, 1, richly_measured), true);
        assert_eq!(first.0, ["40.0", "95.0", missing]);
        assert_eq!((first.1.active, first.1.render, first.1.output, first.2),
            (Some(true), Some((1280, 720)), Some((1920, 1080)), false));
        let live = rows(&mut visit, a, 0, 2,
            sample(a, 2, &richly_measured.replace("201", "202")), true);
        assert_eq!(live.0, ["40.0", "95.0", "202"]);
        assert!(live.2);

        visit = Default::default();
        let late_a = sample(a, 4, richly_measured);
        assert_eq!(rows(&mut visit, b, 3, 4, late_a, false), empty());
        assert_eq!(rows(&mut visit, b, 3, 5, None, false), empty());
        let b_native = rows(&mut visit, b, 3, 6, sample(b, 6, r#""native_fps":53.2"#), true);
        assert_eq!(b_native, (["53.2".into(), missing.to_owned(), missing.to_owned()],
            Default::default(), false));

        visit = Default::default();
        assert_eq!(rows(&mut visit, a_next, 7, 8, sample(a, 8, richly_measured), false), empty());
        let current_a = sample(a_next, 9, richly_measured);
        assert_eq!(rows(&mut visit, a_next, 7, 9, current_a, true).0, ["40.0", "95.0", missing]);
        // Same game and revision, but a distinct visit. A report exactly at the
        // new open boundary is not a fresh measurement for that visit.
        visit = Default::default();
        assert_eq!(rows(&mut visit, a_next, 9, 10, current_a, false), empty());
        let sparse = sample(a_next, 11, r#""output_fps":61.9,"sgsr_active":false"#);
        let next = rows(&mut visit, a_next, 9, 11, sparse, true);
        assert_eq!(next.0, [missing, "61.9", missing]);
        assert_eq!((next.1.active, next.1.render, next.1.output, next.2),
            (Some(false), None, None, false));
        assert_eq!(rows(&mut visit, a_next, 9, 5012, sparse, false), empty());
    }

    #[test]
    fn m47f_late_other_game_packet_and_expired_stamp_never_become_live_fg() {
        use std::time::{Duration, Instant, UNIX_EPOCH};
        let wall = UNIX_EPOCH + Duration::from_secs(1000);
        let mono = Instant::now();
        let ms = Duration::from_millis(1);
        let a = (42, 6);
        let b = (43, 6); // Do not rely on differing launch revisions.
        let sample = |owner: Launch, tick: u32, rate: f64, count: u64| {
            let stamp = wall + tick * ms;
            let raw = format!(r#"{{"app_id":"{}","launch_revision":{},"fg_active":true,"multiplier":2,"native_fps":40.0,"output_fps":{rate},"actual_gen_frames":{count}}}"#,
                owner.0, owner.1);
            let decoded = parse_current_file(raw.as_bytes(), owner, wall, stamp, stamp).unwrap();
            (stamp, decoded.seal_sample(stamp, stamp, mono + tick * ms).unwrap())
        };
        let mut hud = StandaloneHudSampler::default();
        hud.select_scope(Some(a), Some(7), StandaloneRead::ReportOnly, wall, mono);
        hud.select_scope(Some(b), Some(7), StandaloneRead::ReportOnly, wall, mono);
        let mut life = ReportLifetime::default();
        let mut counter = QamCounterWindow::default();
        let mut project = |packet: (std::time::SystemTime, LayerReport), tick, wall_tick| {
            let now = mono + tick * ms;
            let wall_now = wall + wall_tick * ms;
            // Even when the outer observation belongs to B, the decoded payload
            // must carry B's exact producer ownership and a live monotonic seal.
            let mut snap = FrameGenSnapshot { launch: Some(b), report: Some(packet), ..Default::default() };
            let qam = life.read_qam(snap.take_qam_readout_at(b, wall, wall_now, now), b, now, wall_now);
            let advancing = counter.observe(qam.map(|(stamp, r, _)| (stamp, r)));
            let qam = qam.map(|(_, mut r, _)| {
                if !advancing && r.generated_count != Some(0) { r.generated_count = None; }
                r
            });
            hud.observed = Some(Observed {
                launch: b, output_generation: Some(7), at: now, layer: Some(packet), direct: None,
            });
            let (metrics, standalone, _) = hud.readout_at(b, now, wall_now);
            let rows = |r: Option<LayerReport>| r.map(|r| (r.native_mfps, r.output_mfps, r.generated_count));
            (rows(qam), rows(standalone), metrics.output_fps)
        };

        let first = sample(b, 1, 69.0, 10);
        let baseline = Some((Some(40_000), Some(69_000), None));
        assert_eq!(project(first, 1, 1), (baseline, baseline, Some(69.0)));
        let late = sample(a, 2, 80.0, 990);
        assert_eq!(project(late, 2, 2), (None, None, None), "old game cannot publish 2x");
        let next = sample(b, 2, 69.0, 11);
        assert_eq!(project(next, 2, 2), (baseline, baseline, Some(69.0)),
            "unrelated packet cannot poison the current game's same timestamp or seed an increment");
        let advancing = sample(b, 3, 70.0, 12);
        let live = Some((Some(40_000), Some(70_000), Some(12)));
        assert_eq!(project(advancing, 3, 3), (live, live, Some(70.0)),
            "fresh current packets keep the measured non-2x rate and a genuine increment");
        assert_eq!(project(advancing, 5004, 3), (None, None, None),
            "wall clock still says fresh; after the monotonic deadline both projections must clear");
        let resealed = (advancing.0, advancing.1.seal_sample(advancing.0, wall + 3 * ms, mono + 5004 * ms).unwrap());
        assert_eq!(project(resealed, 5004, 3), (None, None, None),
            "a reread of the same producer timestamp must not reanimate expired rates");
    }

    #[test]
    fn m45x_qam_and_standalone_rates_stay_independent_through_reconnect_pause_and_scope_loss() {
        let wall = UNIX_EPOCH + Duration::from_secs(600);
        let mono = Instant::now();
        let ms = Duration::from_millis(1);
        let key = (42, 5);
        let mut life = ReportLifetime::default();
        let mut epoch = QamReportEpoch::default();
        let mut counter = QamCounterWindow::default();
        let mut hud = StandaloneHudSampler::default();
        hud.select_scope(Some(key), Some(7), StandaloneRead::ReportOnly, wall, mono);
        let report = |stamp: u32, tick: u32, raw: &str| {
            let when = wall + stamp * ms;
            let raw = format!(r#"{{"app_id":"42","launch_revision":5,"fg_active":true,"multiplier":4,{raw}}}"#);
            let parsed = parse_current_file(raw.as_bytes(), key, wall, when, wall + tick * ms)?;
            Some((when, parsed.seal_sample(when, wall + tick * ms, mono + tick * ms)?))
        };
        let project = |life: &mut ReportLifetime, epoch: &mut QamReportEpoch,
                       counter: &mut QamCounterWindow, hud: &mut StandaloneHudSampler,
                       since: u32, tick: u32, sample, expected: [Option<u32>; 2],
                       count: Option<u64>, labels: [&str; 3]| {
            let now = mono + tick * ms;
            let wall_now = wall + tick * ms;
            let mut snap = FrameGenSnapshot { launch: Some(key), report: sample, ..Default::default() };
            let sample_for_qam = snap.take_qam_readout_at(key, wall + since * ms, wall_now, now)
                .filter(|&(stamp, r)| epoch.allows(stamp, r));
            let qam = life.read_qam(sample_for_qam, key, now, wall_now);
            let advancing = counter.observe(qam.map(|(stamp, r, _)| (stamp, r)));
            assert!(epoch.confirm(qam.map(|(stamp, _, until)| (stamp, until)), now));
            let qam = qam.map(|(_, mut r, _)| {
                if !advancing && r.generated_count != Some(0) { r.generated_count = None; }
                r
            });
            hud.observed = Some(Observed {
                launch: key, output_generation: hud.output_generation, at: now, layer: sample, direct: None,
            });
            let (metrics, standalone, _) = hud.readout_at(key, now, wall_now);
            let rates = |r: Option<LayerReport>| [r.and_then(|r| r.native_mfps), r.and_then(|r| r.output_mfps)];
            assert_eq!(rates(qam), expected, "QAM tick {tick}");
            assert_eq!(rates(standalone), expected, "HUD tick {tick}");
            assert_eq!(metrics.output_fps, expected[1].map(|rate| rate as f32 / 1000.0));
            assert_eq!(metrics.generated, count, "HUD counter at tick {tick}");
            assert_eq!(qam.and_then(|r| r.generated_count), count, "QAM counter at tick {tick}");
            assert_eq!(layer_readouts(qam), labels, "formatted QAM at tick {tick}");
        };
        let missing = t!("Not measured");
        let first = report(1, 1, r#""native_fps":40.24,"output_fps":80.5,"actual_gen_frames":30"#);
        let transient = report(2, 2, r#""native_fps":24.0,"output_fps":70.0,"actual_gen_frames":31"#);
        project(&mut life, &mut epoch, &mut counter, &mut hud, 0, 1, first,
            [Some(40_240), Some(80_500)], None, ["40.2", "80.5", missing]);
        project(&mut life, &mut epoch, &mut counter, &mut hud, 0, 2, transient,
            [Some(24_000), Some(70_000)], Some(31), ["24.0", "70.0", "31"]);
        // Same output measurement is never refreshed by repaint or receipt retries.
        project(&mut life, &mut epoch, &mut counter, &mut hud, 0, 5002, transient,
            [None, None], None, [missing; 3]);

        hud.hide();
        hud.select_scope(Some(key), Some(8), StandaloneRead::ReportOnly, wall + 5003 * ms, mono + 5003 * ms);
        epoch.output_boundary(mono + 5003 * ms);
        life = ReportLifetime::default();
        counter = QamCounterWindow::default();
        let boundary = report(5003, 5004, r#""native_fps":40,"output_fps":160,"actual_gen_frames":32"#);
        project(&mut life, &mut epoch, &mut counter, &mut hud, 5003, 5004, boundary,
            [None, None], None, [missing; 3]);
        assert!(report(5006, 5005, r#""native_fps":0,"output_fps":0"#).is_none());
        assert!(parse_layer_report(
            br#"{"app_id":"42","launch_revision":4,"fg_active":true,"native_fps":60,"output_fps":240}"#,
            key).is_none());
        let pause = report(5006, 5006, r#""native_fps":0,"output_fps":-1,"actual_gen_frames":33"#);
        project(&mut life, &mut epoch, &mut counter, &mut hud, 5003, 5006, pause,
            [Some(0), None], None, ["0.0", missing, missing]);
        let recovered = report(5007, 5007, r#""native_fps":59.0,"output_fps":107.0,"actual_gen_frames":34"#);
        project(&mut life, &mut epoch, &mut counter, &mut hud, 5003, 5007, recovered,
            [Some(59_000), Some(107_000)], None, ["59.0", "107.0", missing]);
        let advanced = report(5008, 5008, r#""native_fps":59.0,"output_fps":109.0,"actual_gen_frames":35"#);
        project(&mut life, &mut epoch, &mut counter, &mut hud, 5003, 5008, advanced,
            [Some(59_000), Some(109_000)], Some(35), ["59.0", "109.0", "35"]);
    }
}

#[cfg(test)]
mod w21_launch_scope_tests {
    use super::*;
    #[test]
    fn pairing_is_launch_intent_not_inventory_or_effective_state() {
        let rejected = game_pipeline_intent("ENABLE_LSFG_VK=1 VELA_ENABLED=1 %command%");
        assert!(rejected.rejected_conflict);
        assert!(!rejected.overlap());
        assert_eq!(rejected.label(), t!("Conflicting flags"));
        // Legacy strict-mode behavior (AURORA_DECKY_STRICT_CONSENT=1).
        let invalid = game_pipeline_intent_with_strict("not-an-allowed-wrapper %command%", true);
        assert!(invalid.invalid && !invalid.rejected_conflict);
        let accepted = game_pipeline_intent_with_strict("not-an-allowed-wrapper %command%", false);
        assert!(!accepted.invalid);
        let rejected_true = game_pipeline_intent("ENABLE_LSFG_VK=true VELA_ENABLED=true %command%");
        assert!(rejected_true.rejected_conflict);
        assert!(!rejected_true.overlap());
        assert_eq!(rejected_true.label(), t!("Conflicting flags"));
        let rejected_npufg = game_pipeline_intent("VELA_NPUFG=1 lsfg-vk %command%");
        assert!(rejected_npufg.rejected_conflict);
        assert!(!rejected_npufg.overlap());
        let both = game_pipeline_intent("ENABLE_LSFG_VK=1 VELA_NPUSR=1 %command%");
        assert!(both.overlap());
        assert_eq!(both.label(), "LSFG-VK + Vela");
        let sr_and_lsfg = game_pipeline_intent("VELA_NPUSR=1 VELA_NPUFG=0 lsfg-vk %command%");
        assert!(sr_and_lsfg.overlap());
        assert_eq!(sr_and_lsfg.label(), "LSFG-VK + Vela");
        for raw in ["VELA_ENABLED=1 %command%", "ENABLE_LSFG_VK=1 %command% VELA_ENABLED=1",
                    "ENABLE_LSFG_VK=1 VELA_ENABLED=OFF %command%",
                    "DISABLE_VELA=1 ENABLE_LSFG_VK=1 VELA_ENABLED=1 %command%"] {
            assert!(!game_pipeline_intent(raw).overlap(), "{raw}");
        }
    }

    #[test]
    fn installed_layers_and_command_arguments_are_not_game_configuration() {
        assert_eq!(configured_pipeline("%command% lsfg ENABLE_LSFG_VK=1"), ConfiguredPipeline::None);
        assert_eq!(configured_pipeline(""), ConfiguredPipeline::None);
        assert_eq!(configured_pipeline("ENABLE_LSFG_VK=0 ENABLE_VELA=1 LSFG_MULTIPLIER=3 %command%"),
                   ConfiguredPipeline::Upscale);
        assert_eq!(configured_pipeline("DISABLE_LSFG_SGSR=1 DISABLE_VELA=1 %command%"),
                   ConfiguredPipeline::None);
        assert_eq!(configured_pipeline("DISABLE_LSFG_SGSR=0 %command%"), ConfiguredPipeline::Upscale);
        assert_eq!(configured_pipeline("ENABLE_LSFG_VK=1 LSFG_MULTIPLIER=3 %command%"),
                   ConfiguredPipeline::FrameGeneration(Some(3)));
    }

    #[test]
    fn m29yz_per_game_pipeline_clamps_multiplier_and_honors_boolean_disable_flags() {
        use crate::bigpicture::frame_pacer::projected_output_excess;
        for raw in ["6", "8", "300"] {
            let intent = game_pipeline_intent_with_strict(
                &format!("LSFG_MULTIPLIER={raw} %command%"), false);
            assert_eq!(intent.configured(), ConfiguredPipeline::FrameGeneration(Some(4)));
            assert!(intent.saved_label().contains("LSFG 4x"));
            assert_eq!(projected_output_excess(Some(60), intent.multiplier,
                Some(120_000), None), Some((60, 4, 120)));
        }
        for raw in ["abc", "-2", "0", "1"] {
            let intent = game_pipeline_intent_with_strict(
                &format!("LSFG_MULTIPLIER={raw} %command%"), false);
            assert_eq!(intent.configured(), ConfiguredPipeline::None);
            assert_eq!(intent.multiplier, None);
        }
        let unspecified = game_pipeline_intent_with_strict("ENABLE_LSFG_VK=1 %command%", false);
        assert_eq!(unspecified.configured(), ConfiguredPipeline::FrameGeneration(None));
        for val in ["1", "TRUE", "yes", "On"] {
            for (enable, disable) in [("ENABLE_LSFG_VK", "DISABLE_LSFG_VK"),
                ("ENABLE_LSFG_SGSR", "DISABLE_LSFG_SGSR"), ("ENABLE_VELA", "DISABLE_VELA")] {
                let intent = game_pipeline_intent_with_strict(
                    &format!("{enable}=1 {disable}={val} %command%"), false);
                assert_eq!(intent.configured(), ConfiguredPipeline::None, "{disable}={val}");
            }
        }
        for val in ["0", "FALSE", "no", "Off"] {
            assert_eq!(game_pipeline_intent_with_strict(
                &format!("DISABLE_LSFG_VK={val} %command%"), false).configured(),
                ConfiguredPipeline::FrameGeneration(None));
            for key in ["DISABLE_LSFG_SGSR", "DISABLE_VELA"] {
                assert_eq!(game_pipeline_intent_with_strict(
                    &format!("{key}={val} %command%"), false).configured(),
                    ConfiguredPipeline::Upscale);
            }
        }
        let coexist = game_pipeline_intent_with_strict(
            "LSFG_MULTIPLIER=8 VELA_NPUSR=1 VELA_NPUFG=0 %command%", false);
        assert!(coexist.lsfg && coexist.vela);
        assert_eq!(coexist.configured(), ConfiguredPipeline::FrameGeneration(Some(4)));
    }

    #[test]
    fn w53_m28w_framegen_lifecycle_multiplier_and_exit_reset_prevent_stale_2x_leak() {
        use std::time::{Duration, Instant, UNIX_EPOCH};

        // 1. Missing layer with session request stays Unavailable (never active).
        let req_2x = FrameGenEnv {
            enable_lsfg_vk: Some("1".into()),
            multiplier: Some("2".into()),
            present_mode: None,
        };
        let missing = detect_framegen_from(false, false, &req_2x);
        assert_eq!(missing.state, FrameGenState::Unavailable);
        assert_eq!(missing.backend, FrameGenBackend::None);

        // 2. Multiplier-only opt-in vs explicit 0x/1x disable and cleared multiplier.
        assert_eq!(
            configured_pipeline("LSFG_MULTIPLIER=3 %command%"),
            ConfiguredPipeline::FrameGeneration(Some(3))
        );
        let disabled_1x = game_pipeline_intent("ENABLE_LSFG_VK=1 LSFG_MULTIPLIER=1 %command%");
        assert!(!disabled_1x.lsfg);
        assert_eq!(disabled_1x.configured(), ConfiguredPipeline::None);
        assert_eq!(disabled_1x.multiplier, None);
        let disabled_0 = game_pipeline_intent("ENABLE_LSFG_VK=0 LSFG_MULTIPLIER=2 %command%");
        assert!(!disabled_0.lsfg);
        assert_eq!(disabled_0.multiplier, None);
        let sgsr_only = game_pipeline_intent("ENABLE_SGSR=1 %command%");
        assert!(sgsr_only.sgsr && !sgsr_only.lsfg);
        assert_eq!(sgsr_only.configured(), ConfiguredPipeline::Upscale);

        // 3. Starting/launching (count=0 or single receipt) is not confirmed active;
        //    exiting clears scoped 2x preference so the next game cannot inherit it.
        let ctx = egui::Context::default();
        let now = Instant::now();
        let scope_a = PipelinePreferenceScope::new(7, 1, 100, 1, ctx.viewport_id(), 1).unwrap();
        let scope_b = PipelinePreferenceScope::new(7, 1, 200, 2, ctx.viewport_id(), 1).unwrap();
        let intent_2x = game_pipeline_intent("ENABLE_LSFG_VK=1 LSFG_MULTIPLIER=2 %command%");
        assert_eq!(intent_2x.configured(), ConfiguredPipeline::FrameGeneration(Some(2)));
        publish_pipeline_preference(&ctx, Some(scope_a), Some(intent_2x), now);
        assert_eq!(current_pipeline_preference(&ctx, scope_a, now).unwrap().intent, Some(intent_2x));
        assert!(current_pipeline_preference(&ctx, scope_b, now).is_none());

        // Mismatched viewport publication clears rather than storing stale state.
        let foreign = PipelinePreferenceScope::new(
            7, 1, 100, 1, egui::ViewportId::from_hash_of("foreign-viewport"), 1,
        ).unwrap();
        publish_pipeline_preference(&ctx, Some(foreign), Some(intent_2x), now);
        assert!(current_pipeline_preference(&ctx, scope_a, now).is_none());
        // A foreign publication must evict the slot, not merely hide it from this viewport.
        let key = egui::Id::unique(PIPELINE_PREFERENCE_KEY);
        assert!(ctx.data(|d| d.get_temp::<PipelinePreference>(key)).is_none());

        // Explicit exit reset clears preference before game B starts.
        publish_pipeline_preference(&ctx, Some(scope_a), Some(intent_2x), now);
        publish_pipeline_preference(&ctx, None, None, now);
        assert!(current_pipeline_preference(&ctx, scope_a, now).is_none());
        assert!(current_pipeline_preference(&ctx, scope_b, now).is_none());
        let next = game_pipeline_intent_with_strict("LSFG_MULTIPLIER=300 %command%", false);
        publish_pipeline_preference(&ctx, Some(scope_b), Some(next), now);
        assert_eq!(current_pipeline_preference(&ctx, scope_b, now).unwrap().intent.unwrap().multiplier, Some(4));
        let next_disabled = game_pipeline_intent_with_strict(
            "ENABLE_LSFG_VK=1 DISABLE_LSFG_VK=TRUE %command%", false);
        publish_pipeline_preference(&ctx, Some(scope_b), Some(next_disabled), now);
        assert_eq!(current_pipeline_preference(&ctx, scope_b, now).unwrap().intent.unwrap().configured(),
            ConfiguredPipeline::None);

        // 4. Producer receipts across launching -> running -> exit -> next game.
        let wall = UNIX_EPOCH + Duration::from_secs(500);
        let launch_a = (100, 1);
        let launch_b = (200, 2);
        let starting = parse_layer_report(
            br#"{"app_id":"100","launch_revision":1,"fg_active":true,"native_fps":40.0,"output_fps":40.0,"actual_gen_frames":0}"#,
            launch_a,
        ).unwrap();
        assert!(!observed_framegen(Some(starting)));
        let running = parse_layer_report(
            br#"{"app_id":"100","launch_revision":1,"fg_active":true,"native_fps":40.0,"output_fps":120.0,"actual_gen_frames":12}"#,
            launch_a,
        ).unwrap();
        assert!(observed_framegen(Some(running)));
        let mut snap = FrameGenSnapshot {
            launch: Some(launch_a),
            report: Some((wall + Duration::from_secs(1), running)),
            ..Default::default()
        };
        // Next game B must reject and destructively clear game A's report.
        assert!(snap.take_qam_readout_at(launch_b, wall, wall + Duration::from_secs(2), now).is_none());
        assert!(snap.report.is_none());
    }
}

#[cfg(test)]
mod m56n_framegen_request_transition_tests {
    use super::*;
    use std::time::{Duration, Instant, UNIX_EPOCH};

    #[test]
    fn saved_manual_request_is_independent_of_the_producer_then_relaunch_rebases() {
        let ctx = egui::Context::default();
        let now = Instant::now();
        let wall = UNIX_EPOCH + Duration::from_secs(800);
        let ms = Duration::from_millis(1);
        let current = (500, 17);
        let restarted = (current.0, 18);
        let scope =
            |(id, rev)| PipelinePreferenceScope::new(7, 11, id, rev, ctx.viewport_id(), 4).unwrap();
        let without_multiplier =
            game_pipeline_intent_with_strict("ENABLE_LSFG_VK=1 %command%", true);
        let manual =
            game_pipeline_intent_with_strict("ENABLE_LSFG_VK=1 LSFG_MULTIPLIER=3 %command%", true);
        let preference = |launch, tick: u32| {
            current_pipeline_preference(&ctx, scope(launch), now + tick * ms)
                .and_then(|value| value.intent)
        };
        let save = |launch, tick: u32, intent| {
            publish_pipeline_preference(&ctx, Some(scope(launch)), Some(intent), now + tick * ms);
        };
        let packet = |owner: Launch, accepted_for: Launch, tick: u32, fields: &str| {
            let stamp = wall + tick * ms;
            let bytes = format!(
                r#"{{"app_id":"{}","launch_revision":{},"fg_active":true,{fields}}}"#,
                owner.0, owner.1
            );
            parse_layer_report(bytes.as_bytes(), accepted_for)
                .and_then(|report| report.seal_sample(stamp, stamp, now + tick * ms))
                .map(|report| (stamp, report))
        };
        let mut epoch = QamReportEpoch::default();
        let mut lifetime = ReportLifetime::default();
        let mut counter = QamCounterWindow::default();
        let mut visit = |launch, opened: u32, tick: u32, report| {
            let mut snapshot = FrameGenSnapshot {
                launch: Some(launch),
                report,
                ..Default::default()
            };
            let mono = now + tick * ms;
            let wall_now = wall + tick * ms;
            assert!(!epoch.observe_clock(mono, wall_now));
            let sample = snapshot
                .take_qam_readout_at(launch, wall + opened * ms, wall_now, mono)
                .filter(|&(stamp, value)| epoch.allows(stamp, value));
            if sample.is_none() {
                assert!(snapshot.report.is_none());
            }
            let current = lifetime.read_qam(sample, launch, mono, wall_now);
            let received = current.map(|(stamp, value, _)| (stamp, value));
            let advancing = counter.observe(received);
            assert!(epoch.confirm(current.map(|(stamp, _, until)| (stamp, until)), mono));
            let projected = received.map(|(_, mut value)| {
                if !advancing && value.generated_count != Some(0) {
                    value.generated_count = None;
                }
                value
            });
            (layer_readouts(projected), observed_framegen(projected))
        };
        let missing = t!("Not measured");
        let expect = |fields: [&str; 3], active| (fields.map(str::to_owned), active);

        save(current, 0, without_multiplier);
        assert_eq!(
            preference(current, 0).unwrap().configured(),
            ConfiguredPipeline::FrameGeneration(None)
        );
        assert_eq!(visit(current, 0, 1, None), expect([missing; 3], false));

        let running = |count: u64| {
            format!(
                r#""fg_backend":"lsfg","multiplier":2,"native_fps":43.0,"output_fps":79.4,"actual_gen_frames":{count}"#
            )
        };
        assert_eq!(
            visit(current, 0, 2, packet(current, current, 2, &running(39))),
            expect(["43.0", "79.4", missing], false)
        );

        // Saving a concrete multiplier between samples neither clears the
        // current producer's continuity nor changes its measured output FPS.
        save(current, 3, manual);
        let saved = preference(current, 3).unwrap();
        assert_eq!(
            saved.configured(),
            ConfiguredPipeline::FrameGeneration(Some(3))
        );
        assert!(
            saved
                .saved_label()
                .contains(t!("Saved for the next launch"))
        );
        assert_eq!(
            visit(current, 0, 3, packet(current, current, 3, &running(40))),
            expect(["43.0", "79.4", "40"], true)
        );

        let bypass = r#""passthrough_active":true,"fg_backend":"lsfg","multiplier":2,"native_fps":43.0,"output_fps":43.0,"actual_gen_frames":41"#;
        assert_eq!(
            visit(current, 0, 4, packet(current, current, 4, bypass)),
            expect(["43.0", "43.0", missing], false)
        );
        assert_eq!(preference(current, 4), Some(manual));

        // Same AppID, new launch generation. A late old-process packet has a
        // recent timestamp but cannot become the new launch's sample.
        assert!(preference(restarted, 5).is_none());
        save(restarted, 5, manual);
        let late = packet(current, restarted, 6, &running(42));
        assert!(
            late.is_none(),
            "the producer revision must match before sealing"
        );
        assert_eq!(
            visit(restarted, 5, 6, packet(current, current, 6, &running(42))),
            expect([missing; 3], false)
        );
        let resumed = |count: u64| {
            format!(
                r#""fg_backend":"lsfg","multiplier":3,"native_fps":38.0,"output_fps":103.5,"actual_gen_frames":{count}"#
            )
        };
        assert_eq!(
            visit(
                restarted,
                5,
                7,
                packet(restarted, restarted, 7, &resumed(71))
            ),
            expect(["38.0", "103.5", missing], false)
        );
        assert_eq!(
            visit(
                restarted,
                5,
                8,
                packet(restarted, restarted, 8, &resumed(72))
            ),
            expect(["38.0", "103.5", "72"], true)
        );
        assert_eq!(
            visit(
                restarted,
                5,
                5009,
                packet(restarted, restarted, 8, &resumed(72))
            ),
            expect([missing; 3], false)
        );
    }
}
