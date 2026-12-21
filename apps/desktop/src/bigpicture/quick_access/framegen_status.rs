//! Strictly read-only LSFG-VK / frame-generation status & direct-scanout guard (W16).
//!
//! Inspects whether the ARM64 LSFG-VK CLI / Vulkan implicit layer is installed and
//! whether `ENABLE_LSFG_VK=1` is explicitly enabled in the current environment, without
//! ever modifying user configuration files, writing to sysfs, or forcing frame-gen on.
//!
//! Guard invariant:
//! - When frame-gen is disabled, installed-but-inactive, or unavailable,
//!   `direct_scanout_preserved == true`.
//! - Only when `ENABLE_LSFG_VK` is explicitly active with a valid multiplier and the
//!   Vulkan implicit layer is present does `direct_scanout_preserved` become `false`,
//!   reporting honestly that turning off frame generation restores hardware direct scanout.

use i18n::t;
use std::path::PathBuf;

/// Default LSFG-VK frame multiplier when `ENABLE_LSFG_VK=1` is set without `LSFG_MULTIPLIER`.
#[allow(dead_code)]
pub(crate) const DEFAULT_LSFG_MULTIPLIER: u8 = 2;
/// Minimum valid frame-generation multiplier (`1` means no multiplication).
#[allow(dead_code)]
pub(crate) const MIN_LSFG_MULTIPLIER: u8 = 2;
/// Upper bound to which oversized `LSFG_MULTIPLIER` values are safely clamped.
#[allow(dead_code)]
pub(crate) const MAX_LSFG_MULTIPLIER: u8 = 4;

#[allow(dead_code)]
const REL_CLI_PATH: &str = ".local/bin/lsfg-vk-arm64-cli";
#[allow(dead_code)]
const REL_USER_LAYER_PATHS: &[&str] = &[
    ".local/share/vulkan/implicit_layer.d/VkLayer_LSFGVK_ARM64_frame_generation.json",
    ".local/share/vulkan/implicit_layer.d/VkLayer_LSFG_SGSR.json",
    ".local/share/vulkan/implicit_layer.d/VkLayer_LS_frame_generation.json",
];
#[allow(dead_code)]
const SYSTEM_LAYER_PATH: &str = "/usr/share/vulkan/implicit_layer.d/VkLayer_LS_frame_generation.json";

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FrameGenBackend {
    #[default]
    None,
    LsfgVk,
}

#[allow(dead_code)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum FrameGenState {
    #[default]
    DisabledDirectScanoutSafe,
    InstalledInactive,
    Active {
        multiplier: u8,
        present_mode: Option<String>,
    },
    Unavailable,
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FrameGenSnapshot {
    pub backend: FrameGenBackend,
    pub state: FrameGenState,
    pub cli_path: Option<PathBuf>,
    pub layer_manifest: Option<PathBuf>,
    pub direct_scanout_preserved: bool,
}

impl Default for FrameGenSnapshot {
    fn default() -> Self {
        Self {
            backend: FrameGenBackend::None,
            state: FrameGenState::DisabledDirectScanoutSafe,
            cli_path: None,
            layer_manifest: None,
            direct_scanout_preserved: true,
        }
    }
}

/// Pure, owned environment snapshot for deterministic read-only LSFG-VK detection.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FrameGenEnv {
    pub enable_lsfg_vk: Option<String>,
    pub multiplier: Option<String>,
    pub process: Option<String>,
    pub flow_scale: Option<String>,
    pub present_mode: Option<String>,
}

impl FrameGenEnv {
    /// Capture LSFG-VK environment variables strictly read-only from the current process.
    #[allow(dead_code)]
    pub(crate) fn from_process_env() -> Self {
        let get = |key: &str| std::env::var(key).ok();
        Self {
            enable_lsfg_vk: get("ENABLE_LSFG_VK"),
            multiplier: get("LSFG_MULTIPLIER"),
            process: get("LSFG_PROCESS"),
            flow_scale: get("LSFG_FLOW_SCALE"),
            present_mode: get("LSFG_PRESENT_MODE").or_else(|| get("LSFG_VK_PRESENT_MODE")),
        }
    }
}

#[allow(dead_code)]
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
#[allow(dead_code)]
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

#[allow(dead_code)]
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

#[allow(dead_code)]
fn detect_framegen_with_paths(
    cli_path: Option<PathBuf>,
    layer_manifest: Option<PathBuf>,
    env: &FrameGenEnv,
) -> FrameGenSnapshot {
    let cli_exists = cli_path.is_some();
    let layer_exists = layer_manifest.is_some();
    let requested = is_env_flag_enabled(env.enable_lsfg_vk.as_deref());

    if !cli_exists && !layer_exists {
        let state = if requested {
            FrameGenState::Unavailable
        } else {
            FrameGenState::DisabledDirectScanoutSafe
        };
        return FrameGenSnapshot {
            backend: FrameGenBackend::None,
            state,
            cli_path: None,
            layer_manifest: None,
            direct_scanout_preserved: true,
        };
    }

    if !requested {
        return FrameGenSnapshot {
            backend: FrameGenBackend::LsfgVk,
            state: FrameGenState::InstalledInactive,
            cli_path,
            layer_manifest,
            direct_scanout_preserved: true,
        };
    }

    if !layer_exists {
        return FrameGenSnapshot {
            backend: FrameGenBackend::LsfgVk,
            state: FrameGenState::Unavailable,
            cli_path,
            layer_manifest: None,
            direct_scanout_preserved: true,
        };
    }

    match parse_lsfg_multiplier(env.multiplier.as_deref()) {
        Some(multiplier) => FrameGenSnapshot {
            backend: FrameGenBackend::LsfgVk,
            state: FrameGenState::Active {
                multiplier,
                present_mode: sanitize_present_mode(env.present_mode.as_deref()),
            },
            cli_path,
            layer_manifest,
            direct_scanout_preserved: false,
        },
        None => FrameGenSnapshot {
            backend: FrameGenBackend::LsfgVk,
            state: FrameGenState::InstalledInactive,
            cli_path,
            layer_manifest,
            direct_scanout_preserved: true,
        },
    }
}

/// Pure, testable probe classifying frame-generation & direct-scanout safety from
/// installation booleans and environment values.
#[allow(dead_code)]
pub(crate) fn detect_framegen_from(
    cli_exists: bool,
    layer_exists: bool,
    env: &FrameGenEnv,
) -> FrameGenSnapshot {
    let cli_path = cli_exists.then(|| PathBuf::from(format!("~/{REL_CLI_PATH}")));
    let layer_manifest = layer_exists.then(|| PathBuf::from(SYSTEM_LAYER_PATH));
    detect_framegen_with_paths(cli_path, layer_manifest, env)
}

#[allow(dead_code)]
fn home_dir_readonly() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        return Some(PathBuf::from(home));
    }
    directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf())
}

#[allow(dead_code)]
fn existing_file(path: PathBuf) -> Option<PathBuf> {
    std::fs::metadata(&path)
        .ok()
        .filter(|meta| meta.is_file())
        .map(|_| path)
}

/// Live read-only probe for LSFG-VK binaries, Vulkan implicit layer manifests, and
/// active process environment variables. Never writes config files or activates frame-gen.
#[allow(dead_code)]
pub(crate) fn detect_framegen_live() -> FrameGenSnapshot {
    let home = home_dir_readonly();
    let cli_path = home
        .as_deref()
        .map(|h| h.join(REL_CLI_PATH))
        .and_then(existing_file);
    let user_layer = home.as_deref().and_then(|h| {
        REL_USER_LAYER_PATHS
            .iter()
            .find_map(|rel| existing_file(h.join(rel)))
    });
    let system_layer = existing_file(PathBuf::from(SYSTEM_LAYER_PATH));
    let layer_manifest = user_layer.or(system_layer);

    let env = FrameGenEnv::from_process_env();
    detect_framegen_with_paths(cli_path, layer_manifest, &env)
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

#[allow(dead_code)]
pub(crate) fn framegen_row_label() -> &'static str {
    t!("Frame generation")
}

#[allow(dead_code)]
pub(crate) fn format_framegen_summary(snapshot: &FrameGenSnapshot) -> String {
    match &snapshot.state {
        FrameGenState::DisabledDirectScanoutSafe => {
            t!("Off · Direct scanout preserved").to_owned()
        }
        FrameGenState::InstalledInactive => {
            t!("LSFG-VK ready (off) · Direct scanout preserved").to_owned()
        }
        FrameGenState::Active {
            multiplier,
            present_mode: Some(mode),
        } => t!("LSFG-VK active ({multiplier}x · {mode})", multiplier = multiplier, mode = mode),
        FrameGenState::Active {
            multiplier,
            present_mode: None,
        } => t!("LSFG-VK active ({multiplier}x)", multiplier = multiplier),
        FrameGenState::Unavailable => {
            t!("LSFG-VK unavailable · Direct scanout preserved").to_owned()
        }
    }
}

#[allow(dead_code)]
pub(crate) fn format_framegen_summary_for_output(
    snapshot: &FrameGenSnapshot,
    virtual_output: bool,
    feedback_missing: bool,
    lang: i18n::Lang,
) -> String {
    let zh = lang == i18n::Lang::SimplifiedChinese;
    if virtual_output {
        return match &snapshot.state {
            FrameGenState::DisabledDirectScanoutSafe => {
                if zh {
                    "已关闭 · 虚拟输出（非硬件直出）".to_owned()
                } else {
                    "Off · Virtual output".to_owned()
                }
            }
            FrameGenState::InstalledInactive => {
                if zh {
                    "LSFG-VK 已就绪（未启用）· 虚拟输出（非硬件直出）".to_owned()
                } else {
                    "LSFG-VK ready (off) · Virtual output".to_owned()
                }
            }
            FrameGenState::Active { multiplier, .. } => {
                if zh {
                    format!("LSFG-VK 已启用（{multiplier}x · 虚拟输出）")
                } else {
                    format!("LSFG-VK active ({multiplier}x · Virtual output)")
                }
            }
            FrameGenState::Unavailable => {
                if zh {
                    "LSFG-VK 不可用 · 虚拟输出（非硬件直出）".to_owned()
                } else {
                    "LSFG-VK unavailable · Virtual output".to_owned()
                }
            }
        };
    }
    if feedback_missing {
        return match &snapshot.state {
            FrameGenState::DisabledDirectScanoutSafe => {
                if zh {
                    "已关闭 · 状态未知/无反馈".to_owned()
                } else {
                    "Off · Status unknown / no feedback".to_owned()
                }
            }
            FrameGenState::InstalledInactive => {
                if zh {
                    "LSFG-VK 已就绪（未启用）· 状态未知/无反馈".to_owned()
                } else {
                    "LSFG-VK ready (off) · Status unknown / no feedback".to_owned()
                }
            }
            FrameGenState::Active { .. } => format_framegen_summary(snapshot),
            FrameGenState::Unavailable => {
                if zh {
                    "LSFG-VK 不可用 · 状态未知/无反馈".to_owned()
                } else {
                    "LSFG-VK unavailable · Status unknown / no feedback".to_owned()
                }
            }
        };
    }
    format_framegen_summary(snapshot)
}

/// Clear Chinese fallback notice when frame generation is requested/unavailable
/// in the current mode, explicitly guaranteeing existing Auto-HDR settings are
/// never silently overwritten or cleared.
#[allow(dead_code)]
pub(crate) fn format_framegen_fallback_notice(
    snapshot: &FrameGenSnapshot,
    auto_hdr_enabled: bool,
) -> Option<String> {
    if !matches!(snapshot.state, FrameGenState::Unavailable) {
        return None;
    }
    if auto_hdr_enabled {
        Some("当前显示模式/环境不支持帧生成（LSFG-VK 不可用），已自动回退；现有 Auto-HDR 设置已保留，未被覆盖。".to_owned())
    } else {
        Some("当前显示模式/环境不支持帧生成（LSFG-VK 不可用），已自动回退，未修改现有显示与 Auto-HDR 设置。".to_owned())
    }
}

#[allow(dead_code)]
pub(crate) fn format_framegen_detail(snapshot: &FrameGenSnapshot) -> String {
    match &snapshot.state {
        FrameGenState::DisabledDirectScanoutSafe => {
            t!("Frame generation is off. Hardware direct scanout stays active with zero Vulkan layer overhead.").to_owned()
        }
        FrameGenState::InstalledInactive => {
            t!("LSFG-VK is installed but inactive. Direct scanout remains preserved unless enabled per game.").to_owned()
        }
        FrameGenState::Active { multiplier, .. } => {
            t!("Vulkan frame-generation layer is active ({multiplier}x). Turn off ENABLE_LSFG_VK to restore hardware direct scanout.", multiplier = multiplier)
        }
        FrameGenState::Unavailable => {
            t!("ENABLE_LSFG_VK is set, but the LSFG-VK Vulkan layer manifest was not found. Direct scanout remains preserved.").to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_not_installed_preserves_direct_scanout() {
        let snap = detect_framegen_from(false, false, &FrameGenEnv::default());
        assert_eq!(snap.backend, FrameGenBackend::None);
        assert_eq!(snap.state, FrameGenState::DisabledDirectScanoutSafe);
        assert!(snap.direct_scanout_preserved);
        assert!(snap.cli_path.is_none());
        assert!(snap.layer_manifest.is_none());

        assert_eq!(
            format_framegen_summary(&snap),
            t!("Off · Direct scanout preserved")
        );
        assert_eq!(
            format_framegen_detail(&snap),
            t!("Frame generation is off. Hardware direct scanout stays active with zero Vulkan layer overhead.")
        );
        assert_eq!(framegen_row_label(), t!("Frame generation"));
    }

    #[test]
    fn installed_but_inactive_preserves_direct_scanout() {
        let env = FrameGenEnv {
            enable_lsfg_vk: Some("0".into()),
            multiplier: Some("2".into()),
            process: Some("game.exe".into()),
            flow_scale: Some("0.85".into()),
            present_mode: Some("fifo".into()),
        };
        let snap = detect_framegen_from(true, true, &env);
        assert_eq!(snap.backend, FrameGenBackend::LsfgVk);
        assert_eq!(snap.state, FrameGenState::InstalledInactive);
        assert!(snap.direct_scanout_preserved);
        assert!(snap.cli_path.is_some());
        assert!(snap.layer_manifest.is_some());

        assert_eq!(
            format_framegen_summary(&snap),
            t!("LSFG-VK ready (off) · Direct scanout preserved")
        );
        assert_eq!(
            format_framegen_detail(&snap),
            t!("LSFG-VK is installed but inactive. Direct scanout remains preserved unless enabled per game.")
        );
    }

    #[test]
    fn active_2x_and_3x_multipliers_report_direct_scanout_bypass_honestly() {
        let env_2x = FrameGenEnv {
            enable_lsfg_vk: Some("1".into()),
            multiplier: None,
            present_mode: None,
            ..Default::default()
        };
        let snap_2x = detect_framegen_from(true, true, &env_2x);
        assert_eq!(snap_2x.backend, FrameGenBackend::LsfgVk);
        assert_eq!(
            snap_2x.state,
            FrameGenState::Active {
                multiplier: 2,
                present_mode: None,
            }
        );
        assert!(!snap_2x.direct_scanout_preserved);
        let sum_2x = format_framegen_summary(&snap_2x);
        assert!(sum_2x.contains("2x"), "{sum_2x}");
        let det_2x = format_framegen_detail(&snap_2x);
        assert!(det_2x.contains("2x"), "{det_2x}");
        assert!(det_2x.contains("ENABLE_LSFG_VK"), "{det_2x}");

        let env_3x = FrameGenEnv {
            enable_lsfg_vk: Some("true".into()),
            multiplier: Some("3".into()),
            present_mode: Some(" FIFO ".into()),
            ..Default::default()
        };
        let snap_3x = detect_framegen_from(false, true, &env_3x);
        assert_eq!(snap_3x.backend, FrameGenBackend::LsfgVk);
        assert_eq!(
            snap_3x.state,
            FrameGenState::Active {
                multiplier: 3,
                present_mode: Some("fifo".into()),
            }
        );
        assert!(!snap_3x.direct_scanout_preserved);
        let sum_3x = format_framegen_summary(&snap_3x);
        assert!(sum_3x.contains("3x"), "{sum_3x}");
        assert!(sum_3x.contains("fifo"), "{sum_3x}");
    }

    #[test]
    fn invalid_multiplier_clamping_and_rejection() {
        // Clamping oversized multipliers to MAX_LSFG_MULTIPLIER (4).
        assert_eq!(parse_lsfg_multiplier(Some("4")), Some(4));
        assert_eq!(parse_lsfg_multiplier(Some("8")), Some(MAX_LSFG_MULTIPLIER));
        assert_eq!(parse_lsfg_multiplier(Some("99")), Some(MAX_LSFG_MULTIPLIER));

        let clamped_env = FrameGenEnv {
            enable_lsfg_vk: Some("1".into()),
            multiplier: Some("12".into()),
            present_mode: Some("bad\nmode".into()),
            ..Default::default()
        };
        let clamped = detect_framegen_from(true, true, &clamped_env);
        assert_eq!(
            clamped.state,
            FrameGenState::Active {
                multiplier: MAX_LSFG_MULTIPLIER,
                present_mode: None,
            }
        );
        assert!(!clamped.direct_scanout_preserved);

        // Rejecting 0, 1, negative, and non-numeric multipliers keeps direct scanout preserved.
        for bad in ["0", "1", "-2", "abc", "2.5"] {
            assert_eq!(parse_lsfg_multiplier(Some(bad)), None, "expected {bad:?} to be rejected");
            let env = FrameGenEnv {
                enable_lsfg_vk: Some("1".into()),
                multiplier: Some(bad.into()),
                ..Default::default()
            };
            let snap = detect_framegen_from(true, true, &env);
            assert_eq!(snap.backend, FrameGenBackend::LsfgVk);
            assert_eq!(snap.state, FrameGenState::InstalledInactive);
            assert!(snap.direct_scanout_preserved);
        }
    }

    #[test]
    fn unavailable_when_enabled_without_vulkan_layer_preserves_direct_scanout() {
        let env = FrameGenEnv {
            enable_lsfg_vk: Some("1".into()),
            multiplier: Some("2".into()),
            ..Default::default()
        };

        let missing_both = detect_framegen_from(false, false, &env);
        assert_eq!(missing_both.backend, FrameGenBackend::None);
        assert_eq!(missing_both.state, FrameGenState::Unavailable);
        assert!(missing_both.direct_scanout_preserved);

        let cli_only = detect_framegen_from(true, false, &env);
        assert_eq!(cli_only.backend, FrameGenBackend::LsfgVk);
        assert_eq!(cli_only.state, FrameGenState::Unavailable);
        assert!(cli_only.direct_scanout_preserved);

        assert_eq!(
            format_framegen_summary(&cli_only),
            t!("LSFG-VK unavailable · Direct scanout preserved")
        );
        assert_eq!(
            format_framegen_detail(&cli_only),
            t!("ENABLE_LSFG_VK is set, but the LSFG-VK Vulkan layer manifest was not found. Direct scanout remains preserved.")
        );
    }

    #[test]
    fn localized_formatting_preserves_placeholders_and_default_guard() {
        let def = FrameGenSnapshot::default();
        assert_eq!(def.backend, FrameGenBackend::None);
        assert_eq!(def.state, FrameGenState::DisabledDirectScanoutSafe);
        assert!(def.direct_scanout_preserved);

        let active_plain = FrameGenSnapshot {
            backend: FrameGenBackend::LsfgVk,
            state: FrameGenState::Active {
                multiplier: 3,
                present_mode: None,
            },
            cli_path: None,
            layer_manifest: Some(PathBuf::from(SYSTEM_LAYER_PATH)),
            direct_scanout_preserved: false,
        };
        assert_eq!(
            format_framegen_summary(&active_plain),
            t!("LSFG-VK active ({multiplier}x)", multiplier = 3)
        );
        assert_eq!(
            format_framegen_detail(&active_plain),
            t!("Vulkan frame-generation layer is active ({multiplier}x). Turn off ENABLE_LSFG_VK to restore hardware direct scanout.", multiplier = 3)
        );

        let active_mode = FrameGenSnapshot {
            state: FrameGenState::Active {
                multiplier: 2,
                present_mode: Some("mailbox".into()),
            },
            ..active_plain
        };
        assert_eq!(
            format_framegen_summary(&active_mode),
            t!("LSFG-VK active ({multiplier}x · {mode})", multiplier = 2, mode = "mailbox")
        );
    }

    #[test]
    fn virtual_output_and_missing_feedback_never_falsely_claim_direct_scanout() {
        let off = FrameGenSnapshot::default();
        let unavail = detect_framegen_from(
            false,
            false,
            &FrameGenEnv {
                enable_lsfg_vk: Some("1".into()),
                ..Default::default()
            },
        );

        let virt_zh = format_framegen_summary_for_output(&off, true, false, i18n::Lang::SimplifiedChinese);
        assert!(virt_zh.contains("虚拟输出"), "{virt_zh}");
        assert!(!virt_zh.contains("保持硬件直接扫描输出"), "{virt_zh}");

        let virt_en = format_framegen_summary_for_output(&unavail, true, false, i18n::Lang::English);
        assert!(virt_en.contains("Virtual output"), "{virt_en}");
        assert!(!virt_en.contains("Direct scanout preserved"), "{virt_en}");

        let no_fb_zh = format_framegen_summary_for_output(&off, false, true, i18n::Lang::SimplifiedChinese);
        assert!(no_fb_zh.contains("状态未知/无反馈"), "{no_fb_zh}");
        assert!(!no_fb_zh.contains("保持硬件直接扫描输出"), "{no_fb_zh}");

        let unavail_no_fb_zh =
            format_framegen_summary_for_output(&unavail, false, true, i18n::Lang::SimplifiedChinese);
        assert!(unavail_no_fb_zh.contains("状态未知/无反馈"), "{unavail_no_fb_zh}");
    }

    #[test]
    fn unavailable_framegen_emits_chinese_fallback_notice_and_preserves_auto_hdr() {
        let off = FrameGenSnapshot::default();
        assert_eq!(format_framegen_fallback_notice(&off, true), None);

        let unavail = detect_framegen_from(
            true,
            false,
            &FrameGenEnv {
                enable_lsfg_vk: Some("1".into()),
                multiplier: Some("2".into()),
                ..Default::default()
            },
        );
        assert_eq!(unavail.state, FrameGenState::Unavailable);

        let with_hdr = format_framegen_fallback_notice(&unavail, true).unwrap();
        assert!(with_hdr.contains("不支持帧生成"), "{with_hdr}");
        assert!(with_hdr.contains("Auto-HDR"), "{with_hdr}");
        assert!(with_hdr.contains("保留"), "{with_hdr}");

        let without_hdr = format_framegen_fallback_notice(&unavail, false).unwrap();
        assert!(without_hdr.contains("不支持帧生成"), "{without_hdr}");
        assert!(without_hdr.contains("未修改"), "{without_hdr}");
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
