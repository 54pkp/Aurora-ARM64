//! Read-only frame-generation inventory, launch intent and layer-reported metrics.
//! A configured multiplier or installed manifest is never proof of presented frames.
//! Scanout eligibility is not compositor/DRM feedback.

use i18n::t;
use std::path::PathBuf;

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
        Self {
            enable_lsfg_vk: get("ENABLE_LSFG_VK"),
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

/// LSFG's per-game status protocol (tools/odin3-layer-test.py). Output FPS
/// includes native frames; it is not the FPS of generated frames alone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct LayerReport {
    // The producer, not a reader-side mtime heuristic, identifies the launch.
    launch: (model::AppId, u64),
    pub native_mfps: Option<u32>,
    pub output_mfps: Option<u32>,
    pub generated_count: Option<u64>,
}

#[cfg(any(test, target_os = "linux"))]
fn parse_layer_report(raw: &[u8], launch: (model::AppId, u64)) -> Option<LayerReport> {
    let (app, revision) = launch;
    if app == 0 || raw.len() > 128 * 1024 { return None; }
    let report: serde_json::Value = serde_json::from_slice(raw).ok()?;
    let expected = app.to_string();
    if report.get("app_id")?.as_str()? != expected.as_str() { return None; }
    if report.get("launch_revision")?.as_u64()? != revision { return None; }
    let rate = |key: &str| {
        let fps = report.get(key)?.as_f64()?;
        (fps.is_finite() && (0.0..=9999.0).contains(&fps))
            .then(|| (fps * 1000.0).round() as u32)
    };
    let fg = report.get("fg_active").and_then(|v| v.as_bool()) == Some(true);
    let values = LayerReport {
        launch,
        native_mfps: rate("native_fps"),
        output_mfps: if fg { rate("output_fps") } else { None },
        generated_count: if fg { report.get("actual_gen_frames").and_then(|v| v.as_u64()) } else { None },
    };
    (values.native_mfps.is_some() || values.output_mfps.is_some() || values.generated_count.is_some()).then_some(values)
}

impl FrameGenSnapshot {
    /// Check at consumption as well as collection. An mtime and app alone cannot
    /// distinguish a delayed write from the preceding launch of the same game.
    pub(super) fn measured_for(
        &self, launch: Option<(model::AppId, u64)>, now: std::time::SystemTime,
    ) -> Option<LayerReport> {
        let required = launch?;
        let (recorded, report) = self.report?;
        (self.launch == Some(required) && report.launch == required
            && now.duration_since(recorded).ok()? <= std::time::Duration::from_secs(5))
            .then_some(report)
    }
}

#[cfg(target_os = "linux")]
pub(super) fn read_layer_report(
    launch: (model::AppId, u64), since: std::time::SystemTime,
) -> Option<(std::time::SystemTime, LayerReport)> {
    use std::fs::OpenOptions;
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::time::{Duration, SystemTime};

    // Anchor both opens on file descriptors, do not follow links, and never
    // read pipes/devices or a sample written by another user or launch.
    let dir = OpenOptions::new().read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open("/tmp/lsfg-sgsr-live").ok()?;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let dm = dir.metadata().ok()?;
    if dm.uid() != uid || dm.mode() & 0o022 != 0 { return None; }
    let app = launch.0;
    let path = format!("/proc/self/fd/{}/status-{app}.json", dir.as_raw_fd());
    let file = OpenOptions::new().read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path).ok()?;
    let m = file.metadata().ok()?;
    let when = m.modified().ok()?;
    if !m.is_file() || m.uid() != uid || m.mode() & 0o022 != 0 || m.len() > 128 * 1024
        || when < since || SystemTime::now().duration_since(when).ok()? > Duration::from_secs(5)
    { return None; }
    let mut raw = Vec::new();
    file.take(128 * 1024 + 1).read_to_end(&mut raw).ok()?;
    Some((when, parse_layer_report(&raw, launch)?))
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

pub(super) fn configured_pipeline(raw: &str) -> ConfiguredPipeline {
    if raw.is_empty() || raw.len() > 4096 { return ConfiguredPipeline::None; }
    let Ok(parsed) = client::runtime_config::validate_per_game_launch_options(raw) else {
        return ConfiguredPipeline::None;
    };
    let mut fg = false;
    let mut sgsr = false;
    let mut vela = false;
    let mut lsfg_disabled = false;
    let mut sgsr_disabled = false;
    let mut vela_disabled = false;
    let mut multiplier = None;
    // Game arguments after %command% are not part of the wrapper environment.
    for word in &parsed.wrapper {
        let name = word.rsplit('/').next().unwrap_or(word);
        fg |= name == "lsfg-vk";
        vela |= matches!(name, "vela" | "vela-run");
    }
    for (key, value) in parsed.env.iter().map(|(k, v)| (k.as_str(), v.as_str()))
        .chain(parsed.wrapper.iter().filter_map(|s| s.split_once('=')))
    {
        let v = value.trim();
        match key {
            "ENABLE_LSFG" | "ENABLE_LSFG_VK" => {
                fg |= is_env_flag_enabled(Some(v));
                lsfg_disabled |= matches!(v, "0" | "false" | "off");
            }
            "DISABLE_LSFG_VK" => {
                fg |= v == "0";
                lsfg_disabled |= v == "1";
            }
            "DISABLE_LSFG_SGSR" => {
                sgsr |= v == "0";
                sgsr_disabled |= v == "1";
            }
            "LSFG_MULTIPLIER" => {
                multiplier = v.parse::<u8>().ok().filter(|m| (2..=4).contains(m));
            }
            "ENABLE_VELA" | "VELA_ENABLED" | "VELA_FRAMEGEN" => {
                vela |= is_env_flag_enabled(Some(v));
                vela_disabled |= matches!(v, "0" | "false" | "off");
            }
            "DISABLE_VELA" => {
                vela |= v == "0";
                vela_disabled |= v == "1";
            }
            _ => {}
        }
    }
    if fg && !lsfg_disabled {
        ConfiguredPipeline::FrameGeneration(multiplier)
    } else if (sgsr && !sgsr_disabled) || (vela && !vela_disabled) {
        // Do not attribute an unrelated LSFG multiplier to SGSR or Vela.
        ConfiguredPipeline::Upscale
    } else {
        ConfiguredPipeline::None
    }
}

/// Shared only between the two QAM panels; never persisted or used to write
/// a game profile. The revision separates two launches of the same AppId.
pub(super) const TIMING_SAMPLE_KEY: &str = "aurora_w21_scanout_sample";
#[derive(Clone, Copy)]
pub(super) struct TimingSample {
    pub app: Option<model::AppId>,
    pub revision: u64,
    pub direct: bool,
    pub refresh_mhz: Option<u32>,
}

// ---- Localized summary & status detail formatters ----

pub(crate) fn framegen_row_label() -> &'static str {
    t!("Frame generation")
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

pub(super) fn format_layer_rates(report: Option<LayerReport>) -> String {
    let r = report.unwrap_or_default();
    let missing = t!("Not measured");
    let rate = |n: Option<u32>| n.map_or_else(|| missing.to_owned(), |v| format!("{:.1}", f64::from(v) / 1000.0));
    t!("Native FPS: {native} · Output FPS: {output} · Generated frames: {count}",
        native = rate(r.native_mfps), output = rate(r.output_mfps),
        count = r.generated_count.map_or_else(|| missing.to_owned(), |v| v.to_string()))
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
    use super::*;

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
        assert_eq!(parse_layer_report(br#"{"app_id":"7","native_fps":42}"#, (7, 3)), None);
        for output in ["null", "-9", "10000", r#""inf""#] {
            let raw = format!(r#"{{"app_id":"7","launch_revision":3,"fg_active":true,"native_fps":50,"output_fps":{output},"multiplier":2}}"#);
            let partial = parse_layer_report(raw.as_bytes(), (7, 3)).unwrap();
            assert_eq!((partial.native_mfps, partial.output_mfps, partial.generated_count), (Some(50000), None, None));
        }
        assert_eq!(snap.measured_for(Some((7, 3)), now + std::time::Duration::from_secs(6)), None);
        assert_eq!(snap.measured_for(Some((7, 3)), now - std::time::Duration::from_secs(1)), None);
        let line = format_layer_rates(Some(r));
        assert!(line.contains("41.5") && line.contains("79.8") && line.contains("109"));
        assert_eq!(parse_layer_report(bytes, (8, 3)), None);
        let no_fg = br#"{"app_id":"7","launch_revision":3,"fg_active":false,"native_fps":60,"output_fps":120,"actual_gen_frames":100}"#;
        assert_eq!(parse_layer_report(no_fg, (7, 3)), Some(LayerReport { launch: (7, 3), native_mfps: Some(60000), ..Default::default() }));
        assert_eq!(parse_layer_report(br#"{"app_id":"7","launch_revision":3,"multiplier":4,"refresh_hz":120}"#, (7, 3)), None);
        assert!(format_layer_rates(None).contains(t!("Not measured")));
        assert_eq!(USER_LAYERS.len(), 6);
    }
}

#[cfg(test)]
mod w21_launch_scope_tests {
    use super::*;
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
}
