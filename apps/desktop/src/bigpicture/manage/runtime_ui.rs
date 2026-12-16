//! Per-game "Compatibility & Runtime" properties section in Big Picture Manage.
//!
//! Displays:
//! 1. Detected binary type (Native ARM64 / Linux x86-64 via FEX / Windows x64 via Proton + FEX).
//! 2. Per-game Compatibility Tool selector (Automatic / discovered Proton / Wine Cellar versions).
//! 3. Per-game opt-in toggle for Aurora's offline-verified 32/64-bit Steamworks
//!    compatibility layer (`AURORA_ARM_GUEST_STEAMCLIENT`, default OFF, never
//!    bypasses DRM or anti-cheat, with clear explanation).
//!
//! Persists strictly under Aurora's local per-app config without mutating Steam's global config.

use client::runtime_config::{
    BinaryKind, CompatToolOrigin, DiscoveredTool, EffectiveRuntime, GameRuntimeSnapshot,
    GuestSteamclientState,
};
use i18n::t;

#[cfg(target_os = "linux")]
use super::{BigPicture, Frame, Page, compact_row, heading, paint};
#[cfg(target_os = "linux")]
use client::runtime_config;
#[cfg(target_os = "linux")]
use egui::{Align2, Id, Rect, Ui, pos2, vec2};
#[cfg(target_os = "linux")]
use model::{AppId, InstalledGame, OwnedApp};
#[cfg(target_os = "linux")]
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};
#[cfg(target_os = "linux")]
use ui::{icons, widgets as w};

#[cfg(target_os = "linux")]
const PROBE_TTL: Duration = Duration::from_secs(10);

#[cfg(target_os = "linux")]
#[derive(Clone, PartialEq, Eq)]
struct ProbeKey {
    app_id: AppId,
    install_dir: PathBuf,
    global_proton: Option<String>,
}

/// Cached per-game runtime inspection state inside `ManageState` (no per-frame disk I/O).
#[derive(Default)]
pub(super) struct Panel {
    #[cfg(target_os = "linux")]
    key: Option<ProbeKey>,
    #[cfg(target_os = "linux")]
    probed_at: Option<Instant>,
    #[cfg(target_os = "linux")]
    snapshot: Option<GameRuntimeSnapshot>,
    #[cfg(target_os = "linux")]
    tools_open: bool,
}

impl Panel {
    /// Reset both cached probe and expanded UI when switching games or accounts.
    pub(super) fn clear(&mut self) {
        #[cfg(target_os = "linux")]
        {
            self.key = None;
            self.probed_at = None;
            self.snapshot = None;
            self.tools_open = false;
        }
    }

    /// Force a fresh read-only probe on next draw without collapsing the tool list.
    pub(super) fn invalidate(&mut self) {
        #[cfg(target_os = "linux")]
        {
            self.probed_at = None;
            self.snapshot = None;
        }
    }

    #[cfg(target_os = "linux")]
    fn ensure_snapshot(
        &mut self,
        app_id: AppId,
        installed: &InstalledGame,
        owned: Option<&OwnedApp>,
    ) -> &GameRuntimeSnapshot {
        let key = ProbeKey {
            app_id,
            install_dir: installed.install_dir.clone(),
            global_proton: client::proton_override(),
        };
        let fresh = self.key.as_ref() == Some(&key)
            && self.probed_at.is_some_and(|at| at.elapsed() < PROBE_TTL)
            && self.snapshot.is_some();
        if !fresh {
            self.snapshot = Some(runtime_config::inspect_game(owned, app_id, &installed.install_dir));
            self.key = Some(key);
            self.probed_at = Some(Instant::now());
        }
        self.snapshot.as_ref().unwrap()
    }
}

/// Human-readable label for the detected executable architecture / translation target.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn binary_label(kind: BinaryKind) -> &'static str {
    match kind {
        BinaryKind::NativeArm64 => t!("Native ARM64"),
        BinaryKind::LinuxX86_64ViaFex => t!("Linux x86-64 via FEX"),
        BinaryKind::LinuxX86ViaFex => t!("Linux x86 via FEX"),
        BinaryKind::WindowsX64ViaProtonFex => t!("Windows x64 via Proton + FEX"),
        BinaryKind::WindowsX86ViaProtonFex => t!("Windows x86 via Proton + FEX"),
        BinaryKind::WindowsArm64ViaProton => t!("Windows ARM64 via Proton"),
        BinaryKind::LinuxScript => t!("Linux script launcher"),
        BinaryKind::Unknown => t!("Not detected"),
    }
}

/// One-line summary of the active runtime and whether it needs user attention.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn runtime_summary(effective: &EffectiveRuntime) -> (String, bool) {
    match effective {
        EffectiveRuntime::NativeArm64 => (t!("Native ARM64").to_owned(), false),
        EffectiveRuntime::LinuxViaFex { is_64bit: true } => (t!("Linux x86-64 via FEX").to_owned(), false),
        EffectiveRuntime::LinuxViaFex { is_64bit: false } => (t!("Linux x86 via FEX").to_owned(), false),
        EffectiveRuntime::LinuxScript => (t!("Linux script launcher").to_owned(), false),
        EffectiveRuntime::WindowsViaProton { tool_display, .. } => (clean_label(tool_display), false),
        EffectiveRuntime::Unavailable { reason } => (i18n::tr_dyn(reason), true),
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn clean_label(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(96).collect()
}

/// One selectable option in the per-game Compatibility Tool picker.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ToolOption {
    pub(super) value: Option<String>,
    pub(super) label: String,
    pub(super) badge: &'static str,
}

/// Build the ordered list of per-game compatibility tool choices:
/// Automatic, optional Native / Default Proton, then discovered Proton and Wine Cellar versions.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn tool_choices(
    has_native_build: bool,
    has_windows_build: bool,
    default_tool_display: Option<&str>,
    tools: &[DiscoveredTool],
) -> Vec<ToolOption> {
    let mut out = vec![ToolOption {
        value: None,
        label: t!("Automatic").to_owned(),
        badge: "",
    }];
    if has_native_build {
        out.push(ToolOption {
            value: Some(client::NATIVE.to_owned()),
            label: t!("Native (Linux)").to_owned(),
            badge: "",
        });
        if !has_windows_build {
            return out;
        }
        if let Some(tool) = default_tool_display {
            out.push(ToolOption {
                value: Some(client::DEFAULT_PROTON.to_owned()),
                label: t!("Default Proton ({tool})", tool = clean_label(tool)),
                badge: "",
            });
        }
    }
    for tool in tools {
        let badge = match tool.origin {
            CompatToolOrigin::WineCellar => t!("Wine Cellar"),
            CompatToolOrigin::ValveProton | CompatToolOrigin::CustomCompatTool => "",
        };
        out.push(ToolOption {
            value: Some(tool.name.clone()),
            label: clean_label(&tool.display),
            badge,
        });
    }
    out
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn current_tool_summary(snap: &GameRuntimeSnapshot) -> String {
    match snap.config.compat_tool.as_deref() {
        None => t!("Automatic").to_owned(),
        Some(client::NATIVE) => t!("Native (Linux)").to_owned(),
        Some(client::DEFAULT_PROTON) => match snap.default_tool_display.as_deref() {
            Some(tool) => t!("Default Proton ({tool})", tool = clean_label(tool)),
            None => t!("Default Proton").to_owned(),
        },
        Some(saved) => snap
            .tools
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(saved))
            .map(|t| clean_label(&t.display))
            .unwrap_or_else(|| clean_label(saved)),
    }
}

/// Whether the user can toggle the per-game `AURORA_ARM_GUEST_STEAMCLIENT` option.
/// Turning OFF is always allowed; turning ON is refused when DRM or anti-cheat is detected.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn can_toggle_guest_layer(opted_in: bool, state: &GuestSteamclientState) -> bool {
    opted_in || (!state.is_blocked() && !matches!(state, GuestSteamclientState::NotApplicable))
}

/// Status text shown on the right of the `AURORA_ARM_GUEST_STEAMCLIENT` opt-in row.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn guest_toggle_status(opted_in: bool, state: &GuestSteamclientState) -> &'static str {
    match state {
        GuestSteamclientState::BlockedDrm => t!("Blocked (Steam DRM)"),
        GuestSteamclientState::BlockedAntiCheat(_) => t!("Blocked (Anti-Cheat)"),
        GuestSteamclientState::NotApplicable => t!("Windows games only"),
        GuestSteamclientState::Active => t!("On"),
        GuestSteamclientState::MissingVerifiedPair => t!("On (DLL pair not found)"),
        GuestSteamclientState::Off => {
            if opted_in {
                t!("On")
            } else {
                t!("Off")
            }
        }
    }
}

/// Optional contextual notice explaining why the opt-in guest layer is currently inactive.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn guest_status_notice(state: &GuestSteamclientState) -> Option<String> {
    match state {
        GuestSteamclientState::BlockedDrm => {
            Some(t!("Inactive: Steam DRM was detected for this game. Aurora never bypasses DRM.").to_owned())
        }
        GuestSteamclientState::BlockedAntiCheat(system) => Some(t!("Inactive: {system} was detected for this game. Aurora never bypasses anti-cheat.", system = clean_label(system))),
        GuestSteamclientState::MissingVerifiedPair => Some(
            t!("Inactive: offline-verified steamclient32.dll and steamclient64.dll were not found beside Aurora.")
                .to_owned(),
        ),
        _ => None,
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn choice_matches(saved: Option<&str>, option: Option<&str>) -> bool {
    match (saved, option) {
        (None, None) => true,
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    }
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
pub(super) fn show(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    id: AppId,
    installed: &InstalledGame,
    owned: Option<&OwnedApp>,
    busy: bool,
    y: &mut f32,
    left: f32,
    width: f32,
) {
    let s = f.s;
    let row_h = 58.0 * s;
    let row_step = 66.0 * s;
    let snap = bp.manage.runtime.ensure_snapshot(id, installed, owned).clone();

    *y += 14.0 * s;
    heading(ui, f, y, t!("Compatibility & Runtime"));

    // 1. Detected binary type + resolved effective runtime readout card.
    let card_h = 84.0 * s;
    let card = Rect::from_min_size(pos2(left, *y), vec2(width, card_h));
    ui.painter().rect_filled(card, paint::radius(10.0 * s), f.t.surface);
    let inner_x = left + 18.0 * s;
    let right_x = card.right() - 18.0 * s;
    let label_w = (width * 0.36).max(160.0 * s);
    let value_w = (width - label_w - 48.0 * s).max(120.0 * s);
    paint::line(
        ui.painter(),
        pos2(inner_x, *y + 14.0 * s),
        Align2::LEFT_TOP,
        t!("Detected binary"),
        w::font_medium(18.0 * s),
        f.t.text_dim,
        label_w,
    );
    paint::line(
        ui.painter(),
        pos2(right_x, *y + 14.0 * s),
        Align2::RIGHT_TOP,
        binary_label(snap.resolution.binary),
        w::font_semibold(19.0 * s),
        f.t.text,
        value_w,
    );
    let (rt_text, rt_warn) = runtime_summary(&snap.resolution.effective);
    paint::line(
        ui.painter(),
        pos2(inner_x, *y + 48.0 * s),
        Align2::LEFT_TOP,
        t!("Active runtime"),
        w::font_medium(18.0 * s),
        f.t.text_dim,
        label_w,
    );
    paint::line(
        ui.painter(),
        pos2(right_x, *y + 48.0 * s),
        Align2::RIGHT_TOP,
        &rt_text,
        w::font_semibold(18.5 * s),
        if rt_warn { f.t.away } else { f.t.text_dim },
        value_w,
    );
    *y = card.bottom() + 12.0 * s;

    // 2. Per-game Compatibility Tool selector (Automatic / Proton / Wine Cellar).
    let tool_icon = if snap.config.compat_tool.as_deref() == Some(client::NATIVE) {
        icons::LINUX
    } else {
        icons::WINDOWS
    };
    let tool_value = current_tool_summary(&snap);
    if compact_row(
        bp,
        ui,
        f,
        Id::unique(("bp-manage-compat-tool", id)),
        Rect::from_min_size(pos2(left, *y), vec2(width, row_h)),
        tool_icon,
        t!("Compatibility tool"),
        &tool_value,
    )
    .activated
    {
        bp.manage.runtime.tools_open = !bp.manage.runtime.tools_open;
    }
    *y += row_step;

    if bp.manage.runtime.tools_open {
        let indent = 20.0 * s;
        let sub_w = (width - indent).max(200.0 * s);
        let sub_h = 52.0 * s;
        let sub_step = 58.0 * s;
        let choices = tool_choices(
            snap.has_native_build,
            snap.has_windows_build,
            snap.default_tool_display.as_deref(),
            &snap.tools,
        );
        if !snap.resolution.selected_tool_valid {
            *y = paint::wrapped(
                ui.painter(),
                pos2(left + indent, *y),
                t!("The saved compatibility choice is unavailable for this installation."),
                w::font(17.5 * s),
                f.t.away,
                sub_w,
                usize::MAX,
            )
            .bottom()
                + 10.0 * s;
        } else if snap.tools.is_empty() && snap.has_windows_build {
            *y = paint::wrapped(
                ui.painter(),
                pos2(left + indent, *y),
                t!("No installed Proton versions found."),
                w::font(17.5 * s),
                f.t.text_dim,
                sub_w,
                usize::MAX,
            )
            .bottom()
                + 10.0 * s;
        }
        for opt in choices {
            let selected = choice_matches(snap.config.compat_tool.as_deref(), opt.value.as_deref());
            let status = if selected {
                if opt.badge.is_empty() {
                    t!("Selected").to_owned()
                } else {
                    format!("{} · {}", opt.badge, t!("Selected"))
                }
            } else {
                opt.badge.to_owned()
            };
            let icon = if selected {
                if snap.resolution.selected_tool_valid {
                    icons::CHECK
                } else {
                    icons::WARNING
                }
            } else {
                icons::GEAR
            };
            if compact_row(
                bp,
                ui,
                f,
                Id::unique(("bp-manage-compat-choice", id, opt.value.as_deref())),
                Rect::from_min_size(pos2(left + indent, *y), vec2(sub_w, sub_h)),
                icon,
                &opt.label,
                &status,
            )
            .activated
                && !busy
                && !selected
            {
                let _ = runtime_config::set_compat_tool(id, opt.value.clone());
                bp.compat_cache = None;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    bp.odin_display_cache = None;
                    client::odin_display::forget_launch_preview(id, &installed.install_dir);
                }
                bp.manage.runtime.invalidate();
            }
            *y += sub_step;
        }
        if compact_row(
            bp,
            ui,
            f,
            Id::unique(("bp-manage-compat-refresh", id)),
            Rect::from_min_size(pos2(left + indent, *y), vec2(sub_w, sub_h)),
            icons::REFRESH,
            t!("Refresh compatibility tools"),
            "",
        )
        .activated
        {
            bp.compat_cache = None;
            bp.manage.runtime.invalidate();
        }
        *y += sub_step + 6.0 * s;
    }

    // 3. Per-game opt-in toggle for Aurora's offline-verified 32/64-bit Steamworks guest layer.
    let opted_in = snap.config.arm_guest_steamclient;
    let guest_state = &snap.resolution.guest_steamclient;
    let guest_icon = if guest_state.is_blocked() {
        icons::SHIELD
    } else if guest_state.is_active() {
        icons::CHECK
    } else {
        icons::PLUGS
    };
    let guest_status = guest_toggle_status(opted_in, guest_state);
    if compact_row(
        bp,
        ui,
        f,
        Id::unique(("bp-manage-arm-guest-dll", id)),
        Rect::from_min_size(pos2(left, *y), vec2(width, row_h)),
        guest_icon,
        t!("Steamworks guest layer (ARM64 opt-in)"),
        guest_status,
    )
    .activated
        && !busy
        && can_toggle_guest_layer(opted_in, guest_state)
    {
        let _ = runtime_config::set_arm_guest_steamclient(id, !opted_in);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        client::odin_display::forget_launch_preview(id, &installed.install_dir);
        bp.manage.runtime.invalidate();
    }
    *y += row_step;

    // Clear safety and scope explanation for AURORA_ARM_GUEST_STEAMCLIENT.
    if let Some(notice) = guest_status_notice(guest_state) {
        *y = paint::wrapped(
            ui.painter(),
            pos2(left + 4.0 * s, *y),
            &notice,
            w::font_medium(17.5 * s),
            f.t.away,
            width - 8.0 * s,
            usize::MAX,
        )
        .bottom()
            + 8.0 * s;
    }
    *y = paint::wrapped(
        ui.painter(),
        pos2(left + 4.0 * s, *y),
        t!("Opt-in per game (default Off). Uses Aurora's offline-verified 32/64-bit Steamworks compatibility layer (AURORA_ARM_GUEST_STEAMCLIENT) for compatible Windows games. Never bypasses Steam DRM or anti-cheat, and never modifies Steam's global config."),
        w::font(17.0 * s),
        f.t.text_dim,
        width - 8.0 * s,
        usize::MAX,
    )
    .bottom()
        + 10.0 * s;

    // 4. Link to Display & full Compatibility page (Wayland/Xwayland + review flow).
    if compact_row(
        bp,
        ui,
        f,
        Id::unique(("bp-manage-compat", id)),
        Rect::from_min_size(pos2(left, *y), vec2(width, row_h)),
        icons::MONITOR,
        t!("Display & advanced compatibility"),
        "",
    )
    .activated
    {
        bp.open(Page::Compatibility(id), f.now);
    }
    *y += row_step;

    *y = paint::wrapped(
        ui.painter(),
        pos2(left + 4.0 * s, *y),
        t!("Changes are saved locally for this game only and do not modify Steam's global configuration."),
        w::font(16.5 * s),
        f.t.text_faint,
        width - 8.0 * s,
        usize::MAX,
    )
    .bottom()
        + 12.0 * s;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tools() -> Vec<DiscoveredTool> {
        vec![
            DiscoveredTool {
                name: "proton_11-arm64".into(),
                display: "Proton 11.0 (ARM64)".into(),
                origin: CompatToolOrigin::ValveProton,
                arm64: true,
            },
            DiscoveredTool {
                name: "WC-Proton-10".into(),
                display: "Wine Cellar Proton 10".into(),
                origin: CompatToolOrigin::WineCellar,
                arm64: true,
            },
        ]
    }

    #[test]
    fn binary_labels_cover_arm64_fex_and_proton_targets() {
        assert_eq!(binary_label(BinaryKind::NativeArm64), t!("Native ARM64"));
        assert_eq!(binary_label(BinaryKind::LinuxX86_64ViaFex), t!("Linux x86-64 via FEX"));
        assert_eq!(binary_label(BinaryKind::WindowsX64ViaProtonFex), t!("Windows x64 via Proton + FEX"));
        assert_eq!(binary_label(BinaryKind::Unknown), t!("Not detected"));
    }

    #[test]
    fn tool_choices_include_auto_proton_and_wine_cellar_badge() {
        let tools = sample_tools();
        let win_only = tool_choices(false, true, Some("Proton 11.0 (ARM64)"), &tools);
        assert_eq!(win_only.len(), 3);
        assert_eq!(win_only[0].value, None);
        assert_eq!(win_only[1].value.as_deref(), Some("proton_11-arm64"));
        assert_eq!(win_only[1].badge, "");
        assert_eq!(win_only[2].value.as_deref(), Some("WC-Proton-10"));
        assert_eq!(win_only[2].badge, t!("Wine Cellar"));

        // Linux-only install hides Windows tools.
        let linux_only = tool_choices(true, false, Some("Proton 11.0 (ARM64)"), &tools);
        assert_eq!(linux_only.len(), 2);
        assert_eq!(linux_only[1].value.as_deref(), Some(client::NATIVE));
    }

    #[test]
    fn guest_toggle_blocks_opt_in_on_drm_and_anticheat_but_allows_turning_off() {
        assert!(can_toggle_guest_layer(false, &GuestSteamclientState::Off));
        assert!(!can_toggle_guest_layer(false, &GuestSteamclientState::BlockedDrm));
        assert!(!can_toggle_guest_layer(
            false,
            &GuestSteamclientState::BlockedAntiCheat("Easy Anti-Cheat".into()),
        ));
        assert!(!can_toggle_guest_layer(false, &GuestSteamclientState::NotApplicable));

        // Even if a game later gained DRM/anti-cheat, turning the saved flag OFF remains allowed.
        assert!(can_toggle_guest_layer(true, &GuestSteamclientState::BlockedDrm));
        assert!(can_toggle_guest_layer(
            true,
            &GuestSteamclientState::BlockedAntiCheat("BattlEye".into()),
        ));
        assert!(guest_status_notice(&GuestSteamclientState::BlockedDrm).is_some());
        assert!(
            guest_status_notice(&GuestSteamclientState::BlockedAntiCheat("VAC".into()))
                .is_some_and(|msg| msg.contains("VAC"))
        );
        assert!(guest_status_notice(&GuestSteamclientState::MissingVerifiedPair).is_some());
        assert!(guest_status_notice(&GuestSteamclientState::Off).is_none());
    }
}
