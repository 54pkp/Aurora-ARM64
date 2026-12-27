//! Pick a native presentation path once, before starting the compositor.
//! Never change another display session, global driver or desktop configuration.
use super::{Result, Settings};
use std::{ffi::OsStr, fs, io, os::unix::fs::PermissionsExt, path::Path};

fn dsi_panel_present(drm: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(drm)?.flatten() {
        let name=entry.file_name();
        let Some(card)=name.to_str().and_then(super::drm_probe::dsi1_card) else { continue; };
        let path=entry.path();
        if fs::read_to_string(path.join("status")).is_ok_and(|v|v.trim()=="connected")
            && fs::read_to_string(path.join("modes")).is_ok_and(|v|v.lines().any(|m|m.trim()=="1080x1920"))
            && fs::read_link(drm.join(card).join("device/driver"))
                .is_ok_and(|d|d.file_name()==Some(OsStr::new("msm_dpu"))) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn supported(board: &Path, drm: &Path, package: &Path) -> io::Result<bool> {
    let compatible = fs::read(board.join("compatible"))?;
    if !compatible.split(|v| *v == 0).any(|v| v == b"ayn,odin3") || !dsi_panel_present(drm)? {
        return Ok(false);
    }
    let lab = package.join("libexec/sway-rotation");
    let binary = fs::symlink_metadata(lab.join("sway"))?;
    let library = fs::symlink_metadata(lab.join("libwlroots-0.20.so"))?;
    Ok(binary.is_file() && binary.permissions().mode() & 0o111 != 0 && library.is_file() && library.len() > 0)
}

pub(super) fn select(request: Settings, package: &Path) -> Settings {
    select_if(request, || {
        supported(Path::new("/proc/device-tree"), Path::new("/sys/class/drm"), package).unwrap_or(false)
    })
}

fn select_if(mut request: Settings, eligible: impl FnOnce() -> bool) -> Settings {
    // Explicit --stock or --lab-on/--lab-off flags keep their original meaning.
    // Otherwise auto-activate per-output DSI-1 inline rotation across 60Hz/120Hz,
    // 90/270 degree quarter-turns, and --vulkan without requiring --lab-on.
    if !request.headless
        && !request.stock
        && request.lab.is_none()
        && matches!(request.transform, 90 | 270)
        && matches!(request.hz, 60 | 120)
        && eligible()
    {
        request.vulkan = true;
        request.lab = Some(true);
    }
    request
}

pub(super) fn report(args: &[impl AsRef<OsStr>]) -> Result<()> {
    let request = Settings::parse(args)?;
    let exe = std::env::current_exe()?;
    let selected = select(request, exe.parent().ok_or("missing package directory")?);
    println!("{}", planned_display_receipt(request, selected));
    Ok(())
}

// This flag is handled before creating a compositor. An accepted command-line
// plan can describe what its next session would request, not a live refresh,
// game buffer, applied mode, or restoration of a per-title surface.
fn planned_display_receipt(request: Settings, selected: Settings) -> serde_json::Value {
    serde_json::json!({
        "scope":"plan",
        "renderer":if selected.vulkan {"vulkan"} else {"gles2"},
        "auto":selected!=request,
        "private":selected.lab.is_some(),
        "rotation_candidate":selected.lab==Some(true),
        "hz":selected.hz, "transform":selected.transform, "physical":null,
        "planned_for":"compositor_start",
        "requested_hz":request.hz,
        "requested_transform":request.transform,
        "game_buffer":null,
        "exit_restore":null
    })
}

/// Remaining top-level window descriptor inspected when a foreground child
/// window exits in the dedicated Sway session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SessionWindow {
    pub con_id: u64,
    pub is_launcher: bool,
    pub visible: bool,
    pub focused: bool,
    pub is_placeholder: bool,
}

/// Focus target selected after a game or companion window exits so foreground
/// launcher focus is never dropped to an empty workspace or 1x1 placeholder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MultiWindowExitFocus {
    /// Another real non-launcher game window remains visible.
    KeepRemainingGame { con_id: u64 },
    /// Refocus the Aurora launcher window explicitly (never leave focus dropped).
    RefocusLauncher { con_id: u64 },
    /// No launcher window is registered in the session tree.
    NoLauncherPresent,
}

/// Decide foreground focus after one window in a multi-window session exits.
///
/// Guarantees:
/// - If a real non-launcher, non-placeholder window is still visible, keep focus
///   on it (preferring an already-focused game window).
/// - Once no real non-launcher windows remain visible (even if a 1x1 placeholder
///   or unfocused workspace remains), unconditionally return `RefocusLauncher`
///   so foreground launcher focus is never dropped on multi-window exit.
pub(crate) fn resolve_multi_window_exit_focus(
    remaining: &[SessionWindow],
) -> MultiWindowExitFocus {
    if let Some(focused_game) = remaining
        .iter()
        .find(|w| !w.is_launcher && w.visible && w.focused && !w.is_placeholder)
    {
        return MultiWindowExitFocus::KeepRemainingGame {
            con_id: focused_game.con_id,
        };
    }
    if let Some(visible_game) = remaining
        .iter()
        .find(|w| !w.is_launcher && w.visible && !w.is_placeholder)
    {
        return MultiWindowExitFocus::KeepRemainingGame {
            con_id: visible_game.con_id,
        };
    }
    if let Some(launcher) = remaining.iter().find(|w| w.is_launcher) {
        return MultiWindowExitFocus::RefocusLauncher {
            con_id: launcher.con_id,
        };
    }
    MultiWindowExitFocus::NoLauncherPresent
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w11_planned_display_does_not_claim_live_physical_or_game_receipt() {
        let requested = Settings::parse(&["--drm", "--60hz"]).unwrap();
        let selected = select_if(requested, || true);
        let receipt = planned_display_receipt(requested, selected);
        assert_eq!(receipt["scope"], "plan");
        assert_eq!(receipt["planned_for"], "compositor_start");
        assert_eq!(receipt["requested_hz"], 60);
        assert_eq!(receipt["hz"], 60);
        for key in ["physical", "game_buffer", "exit_restore"] {
            assert!(receipt[key].is_null(), "{key}: should never claim a live observation");
        }
    }

    #[test]
    fn no_implicit_rotation_in_other_modes_or_explicit_controls() {
        for args in [
            vec!["--virtual"],
            vec!["--drm", "--stock"],
            vec!["--drm", "--lab-off"],
            vec!["--drm", "--lab-on"],
            vec!["--drm", "--stock", "--vulkan"],
        ] {
            let s = Settings::parse(&args).unwrap();
            assert_eq!(select_if(s, || panic!("unneeded hardware read")), s);
        }
        for args in [
            vec!["--drm"],
            vec!["--drm", "--vulkan"],
            vec!["--drm", "--60hz"],
            vec!["--drm", "--reverse"],
            vec!["--drm", "--vulkan", "--60hz", "--reverse"],
        ] {
            let s = Settings::parse(&args).unwrap();
            assert_eq!(select_if(s, || false), s, "{args:?}");
            let picked = select_if(s, || true);
            assert_eq!(picked.lab, Some(true), "{args:?}");
            assert!(picked.vulkan, "{args:?}");
            assert_eq!(picked.hz, s.hz, "{args:?}");
            assert_eq!(picked.transform, s.transform, "{args:?}");
        }
    }
    #[test]
    fn matching_odin_dsi_panel_qualifies_even_with_external_outputs() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for dir in [
            "card1/device",
            "card1-DSI-1",
            "card1-DP-1",
            "card1-Writeback-1",
            "libexec/sway-rotation",
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let write = |name: &str, x: &str| fs::write(root.join(name), x.as_bytes()).unwrap();
        let check = || supported(root, root, root).unwrap_or(false);
        write("compatible", "ayn,odin3\0qcom,sm8750\0");
        write("card1-DSI-1/status", "connected\n");
        write("card1-DSI-1/modes", "1080x1920\n1080x1920\n");
        write("card1-Writeback-1/status", "unknown\n");
        write("card1-DP-1/status", "disconnected\n");
        symlink("/sys/bus/platform/drivers/msm_dpu", root.join("card1/device/driver")).unwrap();
        write("libexec/sway-rotation/sway", "fixture");
        fs::set_permissions(root.join("libexec/sway-rotation/sway"), fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!check());
        write("libexec/sway-rotation/libwlroots-0.20.so", "fixture");
        assert!(check());
        // External DP output state must not disable per-output DSI-1 inline rotation.
        for dp_state in ["connected", "unknown"] {
            write("card1-DP-1/status", dp_state);
            assert!(check(), "DP-1={dp_state}");
        }
        write("card1-DP-1/status", "disconnected\n");
        for (path, value) in [
            ("compatible", "ayn,odin30\0"),
            ("card1-DSI-1/status", "disconnected"),
            ("card1-DSI-1/modes", "1920x1080"),
        ] {
            let prev = fs::read(root.join(path)).unwrap();
            write(path, value);
            assert!(!check(), "{path}");
            fs::write(root.join(path), prev).unwrap();
        }
        assert!(check());
        // GPU card numbering can change after dock re-enumeration.
        fs::rename(root.join("card1"),root.join("card7")).unwrap();
        fs::rename(root.join("card1-DSI-1"),root.join("card7-DSI-1")).unwrap();
        assert!(check());
    }

    #[test]
    fn multi_window_exit_never_drops_foreground_launcher_focus() {
        let launcher_unfocused = SessionWindow {
            con_id: 1,
            is_launcher: true,
            visible: true,
            focused: false,
            is_placeholder: false,
        };
        let placeholder_focused = SessionWindow {
            con_id: 2,
            is_launcher: false,
            visible: true,
            focused: true,
            is_placeholder: true,
        };
        let companion_game = SessionWindow {
            con_id: 3,
            is_launcher: false,
            visible: true,
            focused: false,
            is_placeholder: false,
        };

        // 1. Companion game window still visible -> keep focus on remaining game.
        assert_eq!(
            resolve_multi_window_exit_focus(&[
                launcher_unfocused,
                placeholder_focused,
                companion_game,
            ]),
            MultiWindowExitFocus::KeepRemainingGame { con_id: 3 }
        );

        // 2. Last real game window exits leaving only launcher + 1x1 placeholder ->
        //    unconditionally refocus launcher (never drop focus to placeholder).
        assert_eq!(
            resolve_multi_window_exit_focus(&[launcher_unfocused, placeholder_focused]),
            MultiWindowExitFocus::RefocusLauncher { con_id: 1 }
        );

        // 3. Only unfocused launcher remains -> still explicitly refocus launcher.
        assert_eq!(
            resolve_multi_window_exit_focus(&[launcher_unfocused]),
            MultiWindowExitFocus::RefocusLauncher { con_id: 1 }
        );

        // 4. Empty tree without launcher -> NoLauncherPresent.
        assert_eq!(
            resolve_multi_window_exit_focus(&[placeholder_focused]),
            MultiWindowExitFocus::NoLauncherPresent
        );
    }
}
