//! Read-only preflight for standalone Odin launches. A missing mount or a
//! missing selected tool must stop before Workshop, cloud and prefix setup.
use model::LaunchOption;
use std::path::Path;

pub(super) const LIBRARY: &str = "The game folder is unavailable. Check the library drive or SD card.";
pub(super) const GAME_FILE: &str = "The game executable is missing. Verify the game files.";
pub(super) const CHOICE: &str = "The installed game files do not match the saved platform. Open Compatibility and choose an installed version.";
pub(super) const MISSING_TOOL: &str = "The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility.";
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const PROTON_PERMISSION: &str = "The selected Proton launcher is not executable. Check its permissions or select another version in Compatibility.";
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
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
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(selected.script())
            .map(|m| m.is_file().then(|| m.permissions().mode()));
        direct_script(mode)?;
    }
    Ok(selected)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn direct_script(mode: std::io::Result<Option<u32>>) -> Result<(), &'static str> {
    match mode {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Err(PROTON_ACCESS),
        Err(_) | Ok(None) => Err(MISSING_TOOL),
        Ok(Some(bits)) if bits & 0o111 == 0 => Err(PROTON_PERMISSION),
        Ok(Some(_)) => Ok(()),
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
}
