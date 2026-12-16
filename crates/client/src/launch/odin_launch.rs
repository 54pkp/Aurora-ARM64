//! Read-only preflight for standalone Odin launches. A missing mount or a
//! missing selected tool must stop before Workshop, cloud and prefix setup.
use model::LaunchOption;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

pub(super) const LIBRARY: &str = "The game folder is unavailable. Check the library drive or SD card.";
pub(super) const GAME_FILE: &str = "The game executable is missing. Verify the game files.";
pub(super) const CHOICE: &str = "The installed game files do not match the saved platform. Open Compatibility and choose an installed version.";
pub(super) const MISSING_TOOL: &str = "The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility.";
const PROTON_PERMISSION: &str = "The selected Proton launcher is not executable. Check its permissions or select another version in Compatibility.";
const PROTON_ACCESS: &str = "Cannot access the selected Proton launcher. Check library drive permissions or select another version in Compatibility.";
pub(super) const MISSING_GLOBAL: &str =
    "The Proton version selected in Settings is unavailable. Check Settings or choose a version for this game.";
pub(super) const ROOT: &str = "The Steam library used for Proton is unavailable. Check the library folder.";
pub(super) const RUNTIME_PERMISSION: &str =
    "The Steam Linux Runtime entry point is not executable. Check its permissions or choose another Proton version.";
pub(super) const RUNTIME: &str =
    "The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools.";
pub(super) const PREFIX: &str = "The Proton prefix is unavailable. Check free space and write access to the game library.";
pub(super) const NO_PROTON: &str = "No compatible Proton installation was found. Check the library drive and installed tools.";
const NO_BUILD: &str = "No installed game executable matches the available launch options. Check the library drive and verify the game files.";
pub(super) const NO_OPTION: &str = "no launch option for this system";
const WORKING_DIR: &str = "The game working folder is unavailable. Verify the game files.";

pub(super) fn library(app_id: u32, dir: &Path) -> Result<(), String> {
    // App 0 is not a game. In particular, never prepare compatdata/0 for it.
    if app_id == 0 {
        return Err(NO_OPTION.into());
    }
    std::fs::read_dir(dir).map_err(|_| LIBRARY)?;
    Ok(())
}

fn executable_path(install_dir: &Path, option: &LaunchOption) -> Option<std::path::PathBuf> {
    // safe_install_rel also handles directories and strips trailing "./".
    // Plan::command preserves directory suffixes, which cannot name a file.
    if matches!(option.executable.rsplit(['/', '\\']).next(), Some("" | ".")) {
        return None;
    }
    super::safe_install_rel(install_dir, &option.executable)
}

pub(super) fn installed(install_dir: &Path, option: &LaunchOption) -> bool {
    executable_path(install_dir, option).is_some_and(|p| p.is_file())
}

const GAME_ACCESS: &str = "Cannot access the game files. Check the library drive and folder permissions before trying again.";

// The library may have disappeared since plan selection. A failed stat
// alone says nothing about whether the game needs repair.
fn check_path(
    status: std::io::Result<bool>,
    missing: &'static str,
    library_present: impl FnOnce() -> bool,
) -> Result<(), &'static str> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    match status {
        Ok(true) => Ok(()),
        Ok(false) => Err(missing),
        Err(_) if !library_present() => Err(LIBRARY),
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => Err(missing),
        Err(_) => Err(GAME_ACCESS),
    }
}

pub(super) fn validate(option: &LaunchOption, dir: &Path) -> Result<(), String> {
    let exe = executable_path(dir, option).ok_or(GAME_FILE)?;
    check_path(exe.metadata().map(|m| m.is_file()), GAME_FILE, || dir.is_dir())?;
    let cwd = &option.working_dir;
    // Steam also uses "." or ".\\" to designate the install directory.
    if cwd.starts_with(['/', '\\']) {
        return Err(WORKING_DIR.into());
    }
    if !cwd.split(['/', '\\']).all(|component| component == "." || component.is_empty()) {
        let path = super::safe_install_rel(dir, cwd).ok_or(WORKING_DIR)?;
        check_path(path.metadata().map(|m| m.is_dir()), WORKING_DIR, || dir.is_dir())?;
    }
    Ok(())
}

pub(super) fn validate_choice(choice: Option<&str>, native: bool, windows: bool) -> Result<(), String> {
    // Changing the saved platform cannot help when neither build exists.
    if !native && !windows && choice.is_some_and(|name| !name.is_empty()) {
        return Err(NO_BUILD.into());
    }
    match choice {
        // A deliberate choice in Aurora is different from an inherited Steam
        // mapping. Only the automatic choice may follow the installed build.
        Some(super::NATIVE) if !native => Err(CHOICE.into()),
        Some(tool) if !tool.is_empty() && tool != super::NATIVE && !windows => Err(CHOICE.into()),
        _ => Ok(()),
    }
}

/// Read-only. A disconnected SD card must not create a second prefix
/// under the game directory or write over an unavailable linked prefix.
pub(super) fn prefix(install_dir: &Path, app_id: u32) -> Result<std::path::PathBuf, String> {
    let data = local::compat::compat_data(install_dir, app_id).ok_or(PREFIX)?;
    // The outer app directory may be healthy while its actual Wine prefix
    // is a file or a dangling link to a disconnected second library.
    let pfx = data.join("pfx");
    for path in [data.parent().ok_or(PREFIX)?, data.as_path(), pfx.as_path()] {
        match std::fs::metadata(path) {
            Ok(meta) if meta.is_dir() => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !path.is_symlink() => {}
            _ => return Err(PREFIX.into()),
        }
    }
    Ok(data)
}

pub(super) fn tool(
    local: Option<&str>,
    global: Option<&str>,
    lookup: impl FnOnce(&str) -> Option<local::compat::CompatTool>,
    automatic: impl FnOnce() -> Option<local::compat::CompatTool>,
) -> Result<local::compat::CompatTool, String> {
    let selected = if let Some(name) = local {
        lookup(name).ok_or(MISSING_TOOL)?
    } else if let Some(name) = global {
        lookup(name).ok_or(MISSING_GLOBAL)?
    } else {
        automatic().ok_or(NO_PROTON)?
    };
    // Only a direct tool is exec'd by the launcher. A runtime has its
    // own entry point and is checked by runtime_for instead.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if selected.runtime_app.unwrap_or(0) == 0 {
        check_tool_script(&selected.script(), true)?;
    }
    Ok(selected)
}

pub(super) fn check_tool_script(script: &Path, direct: bool) -> Result<(), &'static str> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(script)
        .map(|m| m.is_file().then(|| m.permissions().mode()));
    if direct {
        direct_script(mode)
    } else {
        match mode {
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Err(PROTON_ACCESS),
            Err(_) | Ok(None) => Err(MISSING_TOOL),
            Ok(Some(_)) => Ok(()),
        }
    }
}

fn direct_script(mode: std::io::Result<Option<u32>>) -> Result<(), &'static str> {
    match mode {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Err(PROTON_ACCESS),
        Err(_) | Ok(None) => Err(MISSING_TOOL),
        Ok(Some(bits)) if bits & 0o111 == 0 => Err(PROTON_PERMISSION),
        Ok(Some(_)) => Ok(()),
    }
}

/// Host Wine redirection variables that must not leak from a parent shell into
/// a Proton launch (they can corrupt the prefix or spawn a mismatched host
/// `wineserver`). Explicit player Launch Options are applied later via
/// `UserOptions::wrap` and continue to win.
const STALE_WINE_ENV: &[&str] = &[
    "WINEPREFIX",
    "WINESERVER",
    "WINELOADER",
    "WINEDLLPATH",
    "WINEARCH",
];

fn push_unique_path(out: &mut Vec<PathBuf>, path: PathBuf) {
    if !path.as_os_str().is_empty() && !out.iter().any(|existing| existing == &path) {
        out.push(path);
    }
}

fn library_root_of(dir: &Path) -> Option<PathBuf> {
    if dir.parent().and_then(|p| p.file_name()) == Some(OsStr::new("common")) {
        dir.parent().and_then(Path::parent).map(Path::to_path_buf)
    } else {
        None
    }
}

/// Colon-separated `STEAM_COMPAT_TOOL_PATHS` exposing the compatibility tool
/// folder and Steam Linux Runtime folder (e.g. `SteamLinuxRuntime_4-arm64`) to
/// pressure-vessel, preserving any inherited entries.
pub(super) fn compat_tool_paths(
    tool_dir: &Path,
    runtime_entry: Option<&Path>,
    inherited: Option<&OsStr>,
) -> Option<OsString> {
    let mut paths = Vec::new();
    push_unique_path(&mut paths, tool_dir.to_path_buf());
    if let Some(runtime_dir) = runtime_entry.and_then(Path::parent) {
        push_unique_path(&mut paths, runtime_dir.to_path_buf());
    }
    if let Some(existing) = inherited {
        for path in std::env::split_paths(existing) {
            push_unique_path(&mut paths, path);
        }
    }
    if paths.is_empty() {
        None
    } else {
        std::env::join_paths(&paths).ok()
    }
}

/// Colon-separated `STEAM_COMPAT_LIBRARY_PATHS` covering both the game's
/// library (e.g. SD card) and the Steam/tool/runtime library (e.g. internal
/// storage), preserving any inherited entries without duplicates.
pub(super) fn compat_library_paths(
    game_library: Option<&Path>,
    steam_root: &Path,
    tool_dir: &Path,
    runtime_entry: Option<&Path>,
    inherited: Option<&OsStr>,
) -> Option<OsString> {
    let mut paths = Vec::new();
    if let Some(lib) = game_library {
        push_unique_path(&mut paths, lib.to_path_buf());
    }
    if !steam_root.as_os_str().is_empty() {
        push_unique_path(&mut paths, steam_root.join("steamapps"));
    }
    if let Some(lib) = library_root_of(tool_dir) {
        push_unique_path(&mut paths, lib);
    }
    if let Some(lib) = runtime_entry.and_then(Path::parent).and_then(library_root_of) {
        push_unique_path(&mut paths, lib);
    }
    if let Some(existing) = inherited {
        for path in std::env::split_paths(existing) {
            push_unique_path(&mut paths, path);
        }
    }
    if paths.is_empty() {
        None
    } else {
        std::env::join_paths(&paths).ok()
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn configure_proton_env_with(
    cmd: &mut Command,
    tool: &local::compat::CompatTool,
    runtime_entry: Option<&Path>,
    steam_root: &Path,
    data: &Path,
    install_dir: &Path,
    game_library: Option<&Path>,
    app_id: model::AppId,
    inherited_tool_paths: Option<&OsStr>,
    inherited_library_paths: Option<&OsStr>,
    inherited_proton_arm64: Option<&OsStr>,
) {
    // Clear stale host Wine redirections while preserving FEX_*, PROTON_*,
    // WINEDLLOVERRIDES, DXVK_*, VKD3D_*, TU_DEBUG, and any Launch Options.
    for &key in STALE_WINE_ENV {
        cmd.env_remove(key);
    }
    cmd.env("STEAM_COMPAT_DATA_PATH", data)
        .env("STEAM_COMPAT_CLIENT_INSTALL_PATH", steam_root)
        .env("STEAM_COMPAT_INSTALL_PATH", install_dir)
        .env("STEAM_COMPAT_APP_ID", app_id.to_string());
    if let Some(libs) = compat_library_paths(
        game_library,
        steam_root,
        &tool.dir,
        runtime_entry,
        inherited_library_paths,
    ) {
        cmd.env("STEAM_COMPAT_LIBRARY_PATHS", libs);
    } else if let Some(lib) = game_library {
        cmd.env("STEAM_COMPAT_LIBRARY_PATHS", lib);
    }
    if let Some(tools) = compat_tool_paths(&tool.dir, runtime_entry, inherited_tool_paths) {
        cmd.env("STEAM_COMPAT_TOOL_PATHS", tools);
    }
    // Proton ARM64 (FEX / ARM64EC) honors PROTON_USE_ARM64=1. Set it only when
    // unset in the inherited environment so explicit session/user settings win.
    if tool.is_arm64() && inherited_proton_arm64.is_none() {
        cmd.env("PROTON_USE_ARM64", "1");
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn configure_proton_env(
    cmd: &mut Command,
    tool: &local::compat::CompatTool,
    runtime_entry: Option<&Path>,
    steam_root: &Path,
    data: &Path,
    install_dir: &Path,
    game_library: Option<&Path>,
    app_id: model::AppId,
) {
    let inherited_tools = std::env::var_os("STEAM_COMPAT_TOOL_PATHS");
    let inherited_libs = std::env::var_os("STEAM_COMPAT_LIBRARY_PATHS");
    let inherited_arm64 = std::env::var_os("PROTON_USE_ARM64");
    configure_proton_env_with(
        cmd,
        tool,
        runtime_entry,
        steam_root,
        data,
        install_dir,
        game_library,
        app_id,
        inherited_tools.as_deref(),
        inherited_libs.as_deref(),
        inherited_arm64.as_deref(),
    );
}

/// On Odin standalone Wayland (outside Gamescope), an inherited
/// `ENABLE_GAMESCOPE_WSI=1` breaks Proton Vulkan swapchains (e.g. TUNIC).
/// Scrub it and default `DISABLE_GAMESCOPE_WSI=1` unless already set explicitly.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn scrub_non_gamescope_wsi(
    cmd: &mut Command,
    wayland_display: Option<&OsStr>,
    gamescope_display: Option<&OsStr>,
    inherited_disable_wsi: Option<&OsStr>,
) {
    let wayland = wayland_display.is_some_and(|v| !v.is_empty());
    let gamescope = gamescope_display.is_some_and(|v| !v.is_empty());
    if !wayland || gamescope {
        return;
    }
    let explicit = cmd.get_envs().any(|(name, _)| {
        name == OsStr::new("ENABLE_GAMESCOPE_WSI") || name == OsStr::new("DISABLE_GAMESCOPE_WSI")
    });
    if explicit {
        return;
    }
    cmd.env_remove("ENABLE_GAMESCOPE_WSI");
    if inherited_disable_wsi.is_none() {
        cmd.env("DISABLE_GAMESCOPE_WSI", "1");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn native(executable: &str, working_dir: &str) -> LaunchOption {
        LaunchOption {
            executable: executable.into(),
            os_list: "linux".into(),
            working_dir: working_dir.into(),
            ..Default::default()
        }
    }

    #[test]
    fn launch_host_policy_missing_sd_folder_file_or_workdir_stops_before_launch() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("steamapps/common/Arcade");
        assert_eq!(library(7, &dir).unwrap_err(), LIBRARY);
        assert!(!dir.exists());
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(library(0, &dir).unwrap_err(), NO_OPTION);
        assert_eq!(validate(&native("Arcade", ""), &dir).unwrap_err(), GAME_FILE);
        fs::create_dir_all(dir.join("assets")).unwrap();
        fs::write(dir.join("Arcade"), []).unwrap();
        for cwd in ["", ".", ".\\", "./", "assets", ".\\assets"] {
            validate(&native("Arcade", cwd), &dir).unwrap();
        }
        for cwd in ["missing", "../Arcade", "/", "\\", "Arcade"] {
            assert_eq!(validate(&native("Arcade", cwd), &dir).unwrap_err(), WORKING_DIR);
        }
        for exe in ["Arcade/", "Arcade/.", "Arcade\\.", "assets", "../Arcade/Arcade", "/usr/bin/true", "\\Arcade"] {
            assert_eq!(validate(&native(exe, ""), &dir).unwrap_err(), GAME_FILE);
        }
        assert!(!base.path().join("steamapps/compatdata").exists());
    }

    #[test]
    fn check_path_distinguishes_detached_storage_from_local_failure() {
        use std::io::ErrorKind::{NotFound, PermissionDenied};
        for missing in [GAME_FILE, WORKING_DIR] {
            assert_eq!(check_path(Err(NotFound.into()), missing, || false), Err(LIBRARY));
            assert_eq!(check_path(Err(NotFound.into()), missing, || true), Err(missing));
            assert_eq!(check_path(Err(PermissionDenied.into()), missing, || true), Err(GAME_ACCESS));
            assert_eq!(check_path(Ok(false), missing, || true), Err(missing));
            assert_eq!(check_path(Ok(true), missing, || panic!("no redundant library check")), Ok(()));
        }
    }

    #[test]
    fn proton_prefix_checks_the_inner_directory_without_creating_it() {
        let library = tempfile::tempdir().unwrap();
        let game = library.path().join("外置 游戏库/steamapps/common/测试 游戏");
        fs::create_dir_all(&game).unwrap();
        let data = prefix(&game, 42).unwrap();
        let pfx = data.join("pfx");
        assert!(!data.exists());
        fs::create_dir_all(&data).unwrap();
        assert_eq!(prefix(&game, 42).unwrap(), data);
        assert!(!pfx.exists());
        fs::write(&pfx, b"keep").unwrap();
        assert_eq!(prefix(&game, 42).unwrap_err(), PREFIX);
        assert_eq!(fs::read(&pfx).unwrap(), b"keep");
    }

    #[test]
    fn direct_proton_distinguishes_missing_and_non_executable() {
        assert_eq!(direct_script(Ok(None)), Err(MISSING_TOOL));
        assert_eq!(direct_script(Ok(Some(0o644))), Err(PROTON_PERMISSION));
        assert_eq!(direct_script(Ok(Some(0o755))), Ok(()));
    }

    #[test]
    fn inaccessible_proton_is_not_reported_as_removed() {
        use std::io::ErrorKind;
        assert_eq!(direct_script(Err(ErrorKind::PermissionDenied.into())), Err(PROTON_ACCESS));
        assert_eq!(direct_script(Err(ErrorKind::NotFound.into())), Err(MISSING_TOOL));
    }

    #[test]
    fn no_installed_build_is_not_a_bad_platform_preference() {
        for choice in [super::super::NATIVE, super::super::DEFAULT_PROTON, "Custom Proton"] {
            assert_eq!(validate_choice(Some(choice), false, false).unwrap_err(), NO_BUILD);
        }
        assert_eq!(validate_choice(Some("Custom Proton"), true, false).unwrap_err(), CHOICE);
        assert_eq!(validate_choice(Some(super::super::NATIVE), false, true).unwrap_err(), CHOICE);
        assert_eq!(validate_choice(None, false, false), Ok(()));
    }

    #[test]
    fn launch_host_policy_explicit_compatibility_is_not_a_fallback() {
        use super::super::{DEFAULT_PROTON, NATIVE};
        assert_eq!(validate_choice(Some(NATIVE), false, true).unwrap_err(), CHOICE);
        for windows in [DEFAULT_PROTON, "Player-ARM64"] {
            assert_eq!(validate_choice(Some(windows), true, false).unwrap_err(), CHOICE);
            validate_choice(Some(windows), true, true).unwrap();
        }
        validate_choice(None, true, false).unwrap();
        validate_choice(None, false, true).unwrap();

        let tool_lookup = |name: &str| {
            (name == "Installed").then(|| local::compat::CompatTool {
                name: name.to_string(),
                display: name.to_string(),
                app_id: None,
                runtime_app: Some(1), // Selection fixture, no direct host script.
                dir: "custom".into(),
            })
        };
        assert_eq!(
            tool(Some("Removed"), Some("Installed"), tool_lookup, || panic!("fell back")).unwrap_err(),
            MISSING_TOOL
        );
        assert_eq!(
            tool(None, Some("Removed"), tool_lookup, || panic!("fell back")).unwrap_err(),
            MISSING_GLOBAL
        );
        assert_eq!(
            tool(Some("Installed"), Some("Removed"), tool_lookup, || None).unwrap().name,
            "Installed"
        );
        assert_eq!(
            tool(None, None, |_| panic!("looked up a pin"), || tool_lookup("Installed"))
                .unwrap()
                .name,
            "Installed"
        );
        assert_eq!(tool(None, None, |_| None, || None).unwrap_err(), NO_PROTON);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn launch_host_policy_local_errors_never_request_a_steam_handoff() {
        use super::super::{LaunchMode, checked_mode_for_launch, checked_mode_with_host, prefer_official, set_prefer_official};
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("steamapps/common/Arcade");
        let mut app = model::OwnedApp {
            app_id: 4_000_000_227,
            launch: vec![native("Arcade", "")],
            ..Default::default()
        };
        set_prefer_official(true);
        assert!(!prefer_official());
        for online in [false, true] {
            assert_eq!(checked_mode_for_launch(&app, &dir, 0, online).unwrap_err(), LIBRARY);
        }
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(checked_mode_with_host(&app, &dir, 0, true).unwrap_err(), GAME_FILE);
        fs::write(dir.join("Arcade"), b"placeholder").unwrap();
        for online in [false, true] {
            let mode = checked_mode_for_launch(&app, &dir, 0, online).unwrap();
            assert!(matches!(mode, LaunchMode::NoSteam { .. }));
            assert!(mode.uses_aurora_sync());
        }
        // A valid game with an explicit requirement keeps the confirmation.
        app.categories.push(super::super::CATEGORY_VAC);
        assert!(matches!(
            checked_mode_with_host(&app, &dir, 0, true),
            Ok(LaunchMode::OfficialSteam { anti_cheat }) if anti_cheat == "Valve Anti-Cheat"
        ));
        fs::remove_file(dir.join("Arcade")).unwrap();
        assert_eq!(checked_mode_with_host(&app, &dir, 0, true).unwrap_err(), GAME_FILE);
        assert!(!base.path().join("steamapps/compatdata").exists());
    }

    // Two reproductions of the observed Linux+Windows and Windows-only
    // launch-option shapes. Never run a game or read a user's own prefix.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn launch_host_policy_sd_linux_stays_native_with_only_linux_files() {
        use super::super::{DEFAULT_PROTON, linux::plan_at};
        let sd = tempfile::tempdir().unwrap();
        let apps = sd.path().join("steamapps");
        let dir = apps.join("common/街机 游戏");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("ARCADE"), b"placeholder").unwrap();
        let app = model::OwnedApp {
            app_id: 4_000_000_225,
            launch: vec![
                LaunchOption {
                    executable: "arcade.exe".into(),
                    os_list: "windows".into(),
                    ..Default::default()
                },
                native("ARCADE", ""),
            ],
            ..Default::default()
        };
        let plan = plan_at(&app, &dir, None, None, Some("Removed".into())).unwrap();
        assert!(!plan.uses_proton());
        assert_eq!(plan.exe(&dir), dir.join("ARCADE"));
        assert_eq!(
            plan_at(&app, &dir, None, Some(DEFAULT_PROTON.into()), None).err().unwrap(),
            CHOICE
        );
        assert!(!apps.join("compatdata").exists());
        assert!(!apps.join("shadercache").exists());
        fs::remove_file(dir.join("ARCADE")).unwrap();
        assert_eq!(plan_at(&app, &dir, None, None, None).err().unwrap(), GAME_FILE);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn launch_host_policy_windows_resolves_arm_runtime_before_touching_prefix() {
        use super::super::linux::plan_at;
        let root = tempfile::tempdir().unwrap();
        let apps = root.path().join("steamapps");
        let game = apps.join("common").join("冒险 Game");
        let custom = root.path().join("compatibilitytools.d").join("兼容工具 Probe");
        let tool = "Aurora-Test-Fixture-ARM64";
        fs::create_dir_all(&game).unwrap();
        fs::create_dir_all(&custom).unwrap();
        fs::write(game.join("冒险 Adventure.exe"), b"MZ").unwrap();
        fs::write(custom.join("proton"), b"").unwrap();
        fs::write(
            custom.join("compatibilitytool.vdf"),
            format!(r#""compatibilitytools" {{ "compat_tools" {{ "{tool}" {{ "install_path" "." }} }} }}"#),
        )
        .unwrap();
        fs::write(
            custom.join("toolmanifest.vdf"),
            r#""manifest" { "require_tool_appid" "4185400" }"#,
        )
        .unwrap();
        let app = model::OwnedApp {
            app_id: 4_000_000_226,
            launch: vec![LaunchOption {
                executable: "冒险 Adventure.exe".into(),
                os_list: "windows".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let plan = |chosen: &str| plan_at(&app, &game, Some(root.path().to_path_buf()), Some(chosen.into()), None);
        assert_eq!(plan("Missing-Odin-Fixture").err().unwrap(), MISSING_TOOL);
        assert_eq!(plan(tool).err().unwrap(), RUNTIME);
        let runtime = apps.join("common").join("SteamLinuxRuntime_4-arm64");
        fs::create_dir_all(&runtime).unwrap();
        fs::write(
            apps.join("appmanifest_4185400.acf"),
            r#""AppState" { "appid" "4185400" "installdir" "SteamLinuxRuntime_4-arm64" }"#,
        )
        .unwrap();
        assert_eq!(plan(tool).err().unwrap(), RUNTIME);
        use std::os::unix::fs::PermissionsExt;
        let entry = runtime.join("_v2-entry-point");
        fs::create_dir(&entry).unwrap();
        assert_eq!(plan(tool).err().unwrap(), RUNTIME);
        fs::remove_dir(&entry).unwrap();
        fs::write(&entry, []).unwrap();
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(plan(tool).err().unwrap(), RUNTIME_PERMISSION);
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o700)).unwrap();
        let selected = plan(tool).unwrap();
        assert!(selected.uses_proton());
        assert!(!apps.join("compatdata").exists());
        assert!(!apps.join("shadercache").exists());
        // Even a subsequent disconnect must not silently remove the runtime.
        fs::remove_file(&entry).unwrap();
        assert_eq!(plan(tool).err().unwrap(), RUNTIME);
        assert_eq!(selected.command(&app, &game).unwrap_err(), RUNTIME);
        assert!(selected.in_prefix(&app, &game, "unused", &[]).is_none());
        assert!(!apps.join("compatdata").exists());
        fs::write(&entry, []).unwrap();
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(selected.command(&app, &game).unwrap_err(), RUNTIME_PERMISSION);
        assert!(selected.in_prefix(&app, &game, "unused", &[]).is_none());
        assert!(!apps.join("compatdata").exists());
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(apps.join("compatdata"), b"existing file").unwrap();
        assert_eq!(plan(tool).err().unwrap(), PREFIX);
        assert_eq!(selected.command(&app, &game).unwrap_err(), PREFIX);
        assert_eq!(fs::read(apps.join("compatdata")).unwrap(), b"existing file");
        fs::remove_file(apps.join("compatdata")).unwrap();
        let cmd = selected.command(&app, &game).unwrap();
        assert_eq!(cmd.get_program(), entry.as_os_str());
        assert_eq!(cmd.get_current_dir(), Some(game.as_path()));
        assert_eq!(cmd.get_args().last(), Some(game.join("冒险 Adventure.exe").as_os_str()));
        assert!(cmd.get_args().any(|a| a == custom.join("proton").as_os_str()));
        let prefix = apps.join("compatdata").join(app.app_id.to_string());
        assert!(
            cmd.get_envs()
                .any(|(k, v)| k == "STEAM_COMPAT_DATA_PATH" && v == Some(prefix.as_os_str()))
        );
        assert!(!apps.join("compatdata/0").exists());
    }

    #[test]
    fn proton_arm64_env_preserves_fex_and_scrubs_stale_host_wine_vars() {
        use std::collections::HashMap;
        let steam_root = Path::new("/internal/Steam");
        let tool_dir = Path::new("/internal/Steam/steamapps/common/Proton 11.0 (ARM64)");
        let runtime_entry = Path::new("/internal/Steam/steamapps/common/SteamLinuxRuntime_4-arm64/_v2-entry-point");
        let install_dir = Path::new("/sd/SteamLibrary/steamapps/common/TUNIC");
        let game_lib = Path::new("/sd/SteamLibrary/steamapps");
        let data = Path::new("/sd/SteamLibrary/steamapps/compatdata/553420");
        let arm_tool = local::compat::CompatTool {
            app_id: Some(4_628_740),
            name: "proton_11-arm64".into(),
            display: "Proton 11.0 (ARM64)".into(),
            dir: tool_dir.to_path_buf(),
            runtime_app: Some(4_185_400),
        };

        let mut cmd = Command::new(runtime_entry);
        configure_proton_env_with(
            &mut cmd,
            &arm_tool,
            Some(runtime_entry),
            steam_root,
            data,
            install_dir,
            Some(game_lib),
            553420,
            Some(OsStr::new("/extra/tools")),
            Some(OsStr::new("/extra/lib/steamapps")),
            None,
        );
        let envs: HashMap<OsString, Option<OsString>> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
            .collect();
        for &key in STALE_WINE_ENV {
            assert_eq!(envs.get(OsStr::new(key)), Some(&None), "stale {key} must be scrubbed");
        }
        assert_eq!(envs.get(OsStr::new("PROTON_USE_ARM64")), Some(&Some(OsString::from("1"))));
        let tool_paths: Vec<PathBuf> = std::env::split_paths(
            envs.get(OsStr::new("STEAM_COMPAT_TOOL_PATHS")).unwrap().as_ref().unwrap(),
        )
        .collect();
        assert_eq!(
            tool_paths,
            vec![
                tool_dir.to_path_buf(),
                runtime_entry.parent().unwrap().to_path_buf(),
                PathBuf::from("/extra/tools"),
            ]
        );
        let lib_paths: Vec<PathBuf> = std::env::split_paths(
            envs.get(OsStr::new("STEAM_COMPAT_LIBRARY_PATHS")).unwrap().as_ref().unwrap(),
        )
        .collect();
        assert_eq!(
            lib_paths,
            vec![
                game_lib.to_path_buf(),
                steam_root.join("steamapps"),
                PathBuf::from("/extra/lib/steamapps"),
            ]
        );

        // User Launch Options (FEX_*, PROTON_*, WINEDLLOVERRIDES, explicit PROTON_USE_ARM64=0)
        // must be preserved and win over Aurora defaults.
        let opts = super::super::UserOptions::parse(
            r#"FEX_TSOENABLED=1 FEX_MULTIBLOCK=1 PROTON_LOG=1 PROTON_USE_ARM64=0 WINEDLLOVERRIDES="dinput8=n,b" %command% -windowed"#,
        );
        let wrapped = opts.wrap(cmd);
        let wrapped_envs: HashMap<OsString, Option<OsString>> = wrapped
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
            .collect();
        assert_eq!(wrapped_envs.get(OsStr::new("FEX_TSOENABLED")), Some(&Some(OsString::from("1"))));
        assert_eq!(wrapped_envs.get(OsStr::new("FEX_MULTIBLOCK")), Some(&Some(OsString::from("1"))));
        assert_eq!(wrapped_envs.get(OsStr::new("PROTON_LOG")), Some(&Some(OsString::from("1"))));
        assert_eq!(wrapped_envs.get(OsStr::new("PROTON_USE_ARM64")), Some(&Some(OsString::from("0"))));
        assert_eq!(
            wrapped_envs.get(OsStr::new("WINEDLLOVERRIDES")),
            Some(&Some(OsString::from("dinput8=n,b")))
        );

        // Respect an inherited PROTON_USE_ARM64 setting without clobbering it.
        let mut inherited_cmd = Command::new(runtime_entry);
        configure_proton_env_with(
            &mut inherited_cmd,
            &arm_tool,
            Some(runtime_entry),
            steam_root,
            data,
            install_dir,
            Some(game_lib),
            553420,
            None,
            None,
            Some(OsStr::new("0")),
        );
        assert!(inherited_cmd.get_envs().all(|(k, _)| k != OsStr::new("PROTON_USE_ARM64")));

        // An x86 Proton tool must not receive PROTON_USE_ARM64=1.
        let x86_tool = local::compat::CompatTool {
            app_id: Some(4_628_710),
            name: "proton_11".into(),
            display: "Proton 11.0".into(),
            dir: PathBuf::from("/internal/Steam/steamapps/common/Proton 11.0"),
            runtime_app: Some(4_183_110),
        };
        let mut x86_cmd = Command::new(runtime_entry);
        configure_proton_env_with(
            &mut x86_cmd,
            &x86_tool,
            None,
            steam_root,
            data,
            install_dir,
            Some(game_lib),
            553420,
            None,
            None,
            None,
        );
        assert!(x86_cmd.get_envs().all(|(k, _)| k != OsStr::new("PROTON_USE_ARM64")));
    }

    #[test]
    fn non_gamescope_wsi_guard_scrubs_stale_enable_without_overriding_user_or_gamescope() {
        let mut cmd = Command::new("/bin/true");
        scrub_non_gamescope_wsi(&mut cmd, Some(OsStr::new("wayland-0")), None, None);
        assert!(cmd.get_envs().any(|(k, v)| k == "ENABLE_GAMESCOPE_WSI" && v.is_none()));
        assert!(cmd.get_envs().any(|(k, v)| k == "DISABLE_GAMESCOPE_WSI" && v == Some(OsStr::new("1"))));

        // Inherited DISABLE_GAMESCOPE_WSI is preserved while stale ENABLE is still scrubbed.
        let mut inherited = Command::new("/bin/true");
        scrub_non_gamescope_wsi(&mut inherited, Some(OsStr::new("wayland-0")), None, Some(OsStr::new("0")));
        assert!(inherited.get_envs().any(|(k, v)| k == "ENABLE_GAMESCOPE_WSI" && v.is_none()));
        assert!(inherited.get_envs().all(|(k, _)| k != "DISABLE_GAMESCOPE_WSI"));

        // Inside Gamescope, WSI variables stay untouched.
        let mut gs = Command::new("/bin/true");
        scrub_non_gamescope_wsi(&mut gs, Some(OsStr::new("wayland-0")), Some(OsStr::new("gamescope-0")), None);
        assert_eq!(gs.get_envs().count(), 0);

        // Explicit user Launch Option wins over the guard.
        let mut explicit = Command::new("/bin/true");
        explicit.env("ENABLE_GAMESCOPE_WSI", "1");
        scrub_non_gamescope_wsi(&mut explicit, Some(OsStr::new("wayland-0")), None, None);
        assert!(explicit.get_envs().any(|(k, v)| k == "ENABLE_GAMESCOPE_WSI" && v == Some(OsStr::new("1"))));
        assert!(explicit.get_envs().all(|(k, _)| k != "DISABLE_GAMESCOPE_WSI"));
    }

    #[test]
    fn direct_proton_recheck_enforces_execute_bits_and_access() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("proton");
        assert_eq!(check_tool_script(&script, true), Err(MISSING_TOOL));
        assert_eq!(check_tool_script(&script, false), Err(MISSING_TOOL));
        fs::write(&script, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(check_tool_script(&script, true), Err(PROTON_PERMISSION));
        assert_eq!(check_tool_script(&script, false), Ok(()));
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(check_tool_script(&script, true), Ok(()));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn tunic_arm64_reuses_armada_compat_mapping_read_only_and_builds_clean_command() {
        use super::super::linux::plan_at;
        use std::os::unix::fs::PermissionsExt;

        let internal = tempfile::tempdir().unwrap();
        let sd = tempfile::tempdir().unwrap();
        let internal_apps = internal.path().join("steamapps");
        let sd_apps = sd.path().join("steamapps");
        let tunic_dir = sd_apps.join("common").join("TUNIC");
        fs::create_dir_all(&tunic_dir).unwrap();
        fs::write(tunic_dir.join("TUNIC.exe"), b"MZ").unwrap();

        let proton_dir = internal_apps.join("common").join("Proton 11.0 (ARM64)");
        let runtime_dir = internal_apps.join("common").join("SteamLinuxRuntime_4-arm64");
        fs::create_dir_all(&proton_dir).unwrap();
        fs::create_dir_all(&runtime_dir).unwrap();
        fs::write(proton_dir.join("proton"), b"#!/bin/sh\n").unwrap();
        fs::set_permissions(proton_dir.join("proton"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            proton_dir.join("toolmanifest.vdf"),
            r#""manifest" { "require_tool_appid" "4185400" }"#,
        )
        .unwrap();
        fs::write(
            internal_apps.join("appmanifest_4628740.acf"),
            r#""AppState" { "appid" "4628740" "name" "Proton 11.0" "installdir" "Proton 11.0 (ARM64)" }"#,
        )
        .unwrap();
        let entry = runtime_dir.join("_v2-entry-point");
        fs::write(&entry, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            internal_apps.join("appmanifest_4185400.acf"),
            r#""AppState" { "appid" "4185400" "name" "Steam Linux Runtime 4.0 (arm64)" "installdir" "SteamLinuxRuntime_4-arm64" }"#,
        )
        .unwrap();

        // Armada Control compat mapping in config.vdf (with UTF-8 BOM).
        let cfg_dir = internal.path().join("config");
        fs::create_dir_all(&cfg_dir).unwrap();
        let cfg_path = cfg_dir.join("config.vdf");
        let mut cfg_bytes = vec![0xEF, 0xBB, 0xBF];
        cfg_bytes.extend_from_slice(
            br#""InstallConfigStore"
{
	"Software"
	{
		"Valve"
		{
			"Steam"
			{
				"CompatToolMapping"
				{
					"553420"
					{
						"name"		"proton_11_arm64"
						"config"	""
						"priority"	"250"
					}
				}
			}
		}
	}
}
"#,
        );
        fs::write(&cfg_path, &cfg_bytes).unwrap();

        let app = model::OwnedApp {
            app_id: 553_420,
            name: "TUNIC".into(),
            launch: vec![LaunchOption {
                executable: "TUNIC.exe".into(),
                os_list: "windows".into(),
                ..Default::default()
            }],
            ..Default::default()
        };

        let selected = plan_at(&app, &tunic_dir, Some(internal.path().to_path_buf()), None, None).unwrap();
        assert!(selected.uses_proton());
        assert_eq!(fs::read(&cfg_path).unwrap(), cfg_bytes, "config.vdf must remain read-only");
        assert!(!sd_apps.join("compatdata").exists(), "plan_at must stay read-only");

        let cmd = selected.command(&app, &tunic_dir).unwrap();
        assert_eq!(cmd.get_program(), entry.as_os_str());
        assert!(cmd.get_args().any(|a| a == proton_dir.join("proton").as_os_str()));
        assert_eq!(cmd.get_args().last(), Some(tunic_dir.join("TUNIC.exe").as_os_str()));

        let tool_paths: Vec<PathBuf> = cmd
            .get_envs()
            .find_map(|(k, v)| if k == "STEAM_COMPAT_TOOL_PATHS" { v } else { None })
            .map(|v| std::env::split_paths(v).collect())
            .unwrap();
        assert!(tool_paths.contains(&proton_dir));
        assert!(tool_paths.contains(&runtime_dir));

        let lib_paths: Vec<PathBuf> = cmd
            .get_envs()
            .find_map(|(k, v)| if k == "STEAM_COMPAT_LIBRARY_PATHS" { v } else { None })
            .map(|v| std::env::split_paths(v).collect())
            .unwrap();
        assert!(lib_paths.contains(&sd_apps));
        assert!(lib_paths.contains(&internal_apps));

        for &key in STALE_WINE_ENV {
            assert!(cmd.get_envs().any(|(k, v)| k == key && v.is_none()));
        }
        assert_eq!(fs::read(&cfg_path).unwrap(), cfg_bytes);
    }
}
