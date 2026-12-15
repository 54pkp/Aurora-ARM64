//! Per-title selection for the standalone Odin Wayland login.
//! Never change Proton, WINEPREFIX, the desktop or a user's FEX profile.
//! Xwayland remains available for tools without a native display driver.
use super::{UserOptions, linux};
use model::{AppId, OwnedApp};
use std::{
    collections::BTreeMap,
    env,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
};

#[derive(Clone, Copy, Default, Debug, Eq, PartialEq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    #[default]
    PreferWayland,
    Xwayland,
    #[serde(other)]
    Unchanged,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Support {
    ProtonWayland,
    ProtonLegacy,
    InputRequested,
    TranslatedSdl,
    Custom,
    Other,
}

static PREFERENCES: Mutex<BTreeMap<AppId, Choice>> = Mutex::new(BTreeMap::new());

pub fn load(values: BTreeMap<AppId, Choice>) {
    *PREFERENCES.lock().unwrap() = values
        .into_iter()
        .filter(|&(id, c)| id != 0 && c != Choice::default())
        .collect();
}

pub fn save() -> BTreeMap<AppId, Choice> {
    PREFERENCES.lock().unwrap().clone()
}

pub fn choice(id: AppId) -> Choice {
    PREFERENCES.lock().unwrap().get(&id).copied().unwrap_or_default()
}

pub fn set(id: AppId, value: Choice) {
    if id == 0 {
        return;
    }
    let mut values = PREFERENCES.lock().unwrap();
    let prev = if value == Choice::default() {
        values.remove(&id)
    } else {
        values.insert(id, value)
    };
    drop(values);
    if prev.unwrap_or_default() != value {
        crate::preferences_changed()
    }
}

// Forget only this installation. The next mode_peek uses the existing
// bounded worker pool. It may already be looking up this very copy.
pub fn forget_launch_preview(app: AppId, dir: &Path) {
    if let Some(cache) = super::MODE_CACHE.lock().unwrap().as_mut() {
        forget_copy(cache, app, dir);
    }
}

fn forget_copy<T>(cache: &mut std::collections::HashMap<(AppId, PathBuf), T>, app: AppId, dir: &Path) {
    cache.remove(&(app, dir.to_path_buf()));
}

#[test]
fn recheck_only_forgets_the_selected_installation() {
    use std::collections::HashMap;
    let card = Path::new("/外置 游戏库/游戏");
    let internal = Path::new("/internal/game");
    let mut cache = HashMap::from([
        ((7, card.to_path_buf()), "missing tool"),
        ((7, internal.to_path_buf()), "ready"),
        ((8, card.to_path_buf()), "other app"),
    ]);
    forget_copy(&mut cache, 7, card);
    assert_eq!(cache.len(), 2);
    assert_eq!(cache[&(7, internal.to_path_buf())], "ready");
    assert_eq!(cache[&(8, card.to_path_buf())], "other app");
    assert_eq!(cache.insert((7, card.to_path_buf()), "reconnected"), None);
}

const FEX_PROFILE: &str = "libexec/odin3-fex-wayland.json";
const FEX_BYTES: &[u8] = include_bytes!("../../../../packaging/odin3/libexec/odin3-fex-wayland.json");

fn file_bytes(path: &Path, limit: u64) -> Option<Vec<u8>> {
    // Never block on special files. A non-standard layout is not a reason
    // to change a title's launch variables.
    let file = super::odin_native::open_regular(path).ok()??;
    if file.metadata().ok()?.len() > limit {
        return None;
    }
    let mut v = Vec::new();
    file.take(limit + 1).read_to_end(&mut v).ok()?;
    (v.len() <= limit as usize).then_some(v)
}

fn contains(v: &[u8], marker: &[u8]) -> bool {
    // Most probes are a few kilobytes. This happens only on page open or
    // launch, never inside a continuously rendered frame.
    v.windows(marker.len()).any(|w| w == marker)
}

fn proton_support(dir: &Path, bits: Option<bool>) -> Support {
    let pe = match bits {
        Some(true) => "x86_64-windows",
        Some(false) => "i386-windows",
        None => return Support::ProtonLegacy,
    };
    let wine = dir.join("files/lib/wine");
    // A partial install may already have the final filenames. Empty files
    // cannot provide a driver; leave Proton's own display path untouched.
    let present = |path: PathBuf| path.metadata().is_ok_and(|m| m.is_file() && m.len() != 0);
    if present(dir.join("files/bin-arm64/wine"))
        && present(wine.join("aarch64-unix/winewayland.so"))
        && present(wine.join(pe).join("winewayland.drv"))
        && file_bytes(&dir.join("proton"), 2 * 1024 * 1024).is_some_and(|v| {
            contains(&v, b"PROTON_ENABLE_WAYLAND")
                && (contains(&v, b"WINE_GRAPHICS_DRIVER")
                    || (contains(&v, b"winewayland.drv") && contains(&v, b"winex11.drv") && contains(&v, b"WAYLAND_DISPLAY")))
        })
    {
        Support::ProtonWayland
    } else {
        Support::ProtonLegacy
    }
}

fn x64_elf(path: &Path) -> bool {
    let mut header = [0; 20];
    super::odin_native::open_regular(path)
        .is_ok_and(|file| file.is_some_and(|mut f| f.read_exact(&mut header).is_ok()))
        && &header[..7] == b"\x7fELF\x02\x01\x01"
        && header[18..20] == [62, 0]
}

fn bundled_sdl(exe: &Path) -> bool {
    let Some(base) = exe.parent() else { return false };
    if !x64_elf(exe) {
        return false;
    }
    let Ok(base) = base.canonicalize() else { return false };
    // Require the actual bundled library to advertise both display paths.
    // Do not infer a driver from a game name or the presence of FEX alone.
    ["lib64", "lib", ""].iter().any(|dir| {
        let Ok(p) = base.join(dir).join("libSDL2-2.0.so.0").canonicalize() else {
            return false;
        };
        p.starts_with(&base)
            && x64_elf(&p)
            && file_bytes(&p, 16 * 1024 * 1024).is_some_and(|bytes| {
                contains(&bytes, b"libwayland-client.so.0")
                    && contains(&bytes, b"SDL_VIDEODRIVER")
                    && contains(&bytes, b"libX11.so.6")
            })
    })
}

fn fex_profile() -> Option<PathBuf> {
    let path = env::current_exe().ok()?.parent()?.join(FEX_PROFILE);
    (!path.is_symlink() && file_bytes(&path, 256).as_deref() == Some(FEX_BYTES)).then_some(path)
}

// A disconnected link or unreadable configuration is not permission to
// substitute our bundled profile. Only a missing entry permits a new one.
fn profile_present(result: std::io::Result<()>) -> Option<bool> {
    match result {
        Ok(()) => Some(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

fn customized(id: AppId, exe: &Path) -> Option<bool> {
    for key in ["FEX_APP_CONFIG", "FEX_APP_CONFIG_LOCATION"] {
        if let Some(value) = env::var_os(key) {
            return (!value.is_empty()).then_some(true);
        }
    }
    let name = exe.file_name()?.to_str()?;
    let home = PathBuf::from(env::var_os("HOME")?);
    let xdg = env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    if !home.is_absolute() || !xdg.is_absolute() {
        return None;
    }
    let files = [format!("{name}.json"), format!("Steam_{id}_{name}.json")];
    for root in [home.join(".fex-emu"), xdg.join("fex-emu"), PathBuf::from("/usr/share/fex-emu")] {
        let dir = root.join("AppConfig");
        for file in &files {
            if profile_present(dir.join(file).symlink_metadata().map(|_| ()))? {
                return Some(true);
            }
        }
    }
    Some(false)
}

fn inspect(id: AppId, plan: &linux::Plan, install_dir: &Path, controller: u8) -> Support {
    let exe = plan.exe(install_dir);
    if let Some(dir) = plan.proton_dir() {
        let driver = proton_support(dir, super::pe_is_64bit(&exe));
        // Both GE and CachyOS can disable their own Steam Input integration
        // when enabling the native driver. Keep the player's input route.
        if driver == Support::ProtonWayland && super::needs_aurora_input_route(id, controller) {
            return Support::InputRequested;
        }
        return driver;
    }
    if !Path::new("/usr/bin/FEX").is_file() || fex_profile().is_none() || !bundled_sdl(&exe) {
        return Support::Other;
    }
    match customized(id, &exe) {
        Some(true) => Support::Custom,
        Some(false) => Support::TranslatedSdl,
        None => Support::Other,
    }
}

pub fn support(app: &OwnedApp, dir: &Path) -> Support {
    linux::plan(app, dir)
        .map(|p| inspect(app.app_id, &p, dir, 0))
        .unwrap_or(Support::Other)
}

fn configure(cmd: &mut Command, route: Choice, what: Support, profile: Option<&Path>, reserved: impl Fn(&str) -> bool) {
    if route == Choice::Unchanged {
        return;
    }
    let native = route == Choice::PreferWayland;
    match what {
        Support::TranslatedSdl => {
            if [
                "SDL_VIDEODRIVER",
                "SDL_VIDEO_DRIVER",
                "FEX_APP_CONFIG",
                "FEX_APP_CONFIG_LOCATION",
            ]
            .iter()
            .any(|k| reserved(k))
            {
                return;
            }
            if native {
                let Some(profile) = profile else { return };
                cmd.env("FEX_APP_CONFIG", profile);
            }
            let video = if native { "wayland" } else { "x11" };
            cmd.env("SDL_VIDEODRIVER", video).env("SDL_VIDEO_DRIVER", video);
        }
        Support::ProtonWayland => {
            if [
                "PROTON_ENABLE_WAYLAND",
                "PROTON_USE_WAYLAND",
                "PROTON_NO_STEAMINPUT",
                "WINE_GRAPHICS_DRIVER",
                "WAYLANDDRV_PRIMARY_MONITOR",
            ]
            .iter()
            .any(|k| reserved(k))
            {
                return;
            }
            if native {
                cmd.env("PROTON_ENABLE_WAYLAND", "1");
                if !reserved("DISABLE_WINE_WAYLAND_STEAM_OVERLAY_LAYER") {
                    cmd.env("DISABLE_WINE_WAYLAND_STEAM_OVERLAY_LAYER", "1");
                }
            } else {
                cmd.env("PROTON_ENABLE_WAYLAND", "0")
                    .env("PROTON_USE_WAYLAND", "0")
                    .env("WINE_GRAPHICS_DRIVER", "x11");
            }
        }
        _ => {}
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplaySession {
    OdinWayland,
    GamescopeDisplay,
    Other,
}

// Both dedicated launchers accept empty display names. Match that policy
// only in an active Odin login, preserving other desktops and probes.
fn classify_session(odin: bool, wayland: Option<&std::ffi::OsStr>, gamescope: Option<&std::ffi::OsStr>, probe: bool) -> DisplaySession {
    let dedicated = odin && !probe && wayland.is_some_and(|name| !name.is_empty());
    match gamescope {
        Some(name) if !dedicated || !name.is_empty() => DisplaySession::GamescopeDisplay,
        _ if dedicated => DisplaySession::OdinWayland,
        _ => DisplaySession::Other,
    }
}

fn current_session() -> DisplaySession {
    classify_session(
        env::var("AURORA_ODIN_SESSION").as_deref() == Ok("1"),
        env::var_os("WAYLAND_DISPLAY").as_deref(),
        env::var_os("GAMESCOPE_WAYLAND_DISPLAY").as_deref(),
        env::var_os("AURORA_WAYLAND_PROBE").is_some(),
    )
}

pub fn gamescope_display_present() -> bool {
    current_session() == DisplaySession::GamescopeDisplay
}

// The parent login can be healthy while this game's Launch Options
// deliberately hide its display. env operands run after UserOptions::wrap.
fn child_display_disabled(cmd: &Command, opts: &UserOptions, route: Choice) -> bool {
    let key = match route {
        Choice::PreferWayland => "WAYLAND_DISPLAY",
        Choice::Xwayland => "DISPLAY",
        Choice::Unchanged => return false,
    };
    opts.wrapper
        .iter()
        .rev()
        .filter_map(|arg| arg.split_once('='))
        .find_map(|(name, value)| (name == key).then_some(value.is_empty()))
        .or_else(|| opts.env.iter().rev().find_map(|(name, value)| (name == key).then_some(value.is_empty())))
        .or_else(|| cmd.get_envs().find_map(|(name, value)| (name == key).then_some(value.is_none_or(|v| v.is_empty()))))
        .unwrap_or(false)
}

pub(super) fn apply(cmd: &mut Command, app: &OwnedApp, dir: &Path, plan: &linux::Plan, opts: &UserOptions, controller: u8) {
    let route = choice(app.app_id);
    if app.app_id == 0
        || route == Choice::Unchanged
        || child_display_disabled(cmd, opts, route)
        || current_session() != DisplaySession::OdinWayland
        || (route == Choice::Xwayland && env::var_os("DISPLAY").is_none_or(|s| s.is_empty()))
    {
        return;
    }
    let what = inspect(app.app_id, plan, dir, controller);
    let profile = (what == Support::TranslatedSdl).then(fex_profile).flatten();
    let set: Vec<_> = cmd.get_envs().map(|(k, _)| k.to_owned()).collect();
    configure(cmd, route, what, profile.as_deref(), |key| {
        set.iter().any(|k| k == key)
            || env::var_os(key).is_some()
            || opts.env.iter().any(|(k, _)| k == key)
            || opts
                .wrapper
                .iter()
                .any(|arg| arg.split_once('=').is_some_and(|(k, _)| k == key))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn explicit_child_display_removal_wins_for_this_launch_only() {
        let mut cmd = Command::new("/not-run");
        let wayland = Choice::PreferWayland;
        let x11 = Choice::Xwayland;
        let user = UserOptions::parse("WAYLAND_DISPLAY= %command%");
        assert!(child_display_disabled(&cmd, &user, wayland));
        assert!(!child_display_disabled(&cmd, &user, x11));
        let nested = UserOptions::parse("DISPLAY=:1 env -- DISPLAY= %command%");
        assert!(child_display_disabled(&cmd, &nested, x11));
        let next = UserOptions::parse("%command% WAYLAND_DISPLAY=");
        assert!(!child_display_disabled(&cmd, &next, wayland));
        cmd.env_remove("WAYLAND_DISPLAY");
        assert!(child_display_disabled(&cmd, &next, wayland));
        let explicit = UserOptions::parse("WAYLAND_DISPLAY= env WAYLAND_DISPLAY=wayland-2 %command%");
        assert!(!child_display_disabled(&cmd, &explicit, wayland));
    }

    #[test]
    fn empty_gamescope_marker_in_dedicated_wayland_login_keeps_display_policy() {
        use std::ffi::OsStr;
        use DisplaySession::*;
        let none = None;
        let empty = Some(OsStr::new(""));
        let gs = Some(OsStr::new("gamescope-0"));
        for name in ["wayland-1", "aurora-odin-0"] {
            let wl = Some(OsStr::new(name));
            assert_eq!(classify_session(true, wl, none, false), OdinWayland);
            assert_eq!(classify_session(true, wl, empty, false), OdinWayland);
            assert_eq!(classify_session(true, wl, gs, false), GamescopeDisplay);
            assert_eq!(classify_session(false, wl, empty, false), GamescopeDisplay);
            assert_eq!(classify_session(false, wl, none, false), Other);
            assert_ne!(classify_session(true, wl, empty, true), OdinWayland);
            assert_eq!(classify_session(true, wl, none, true), Other);
        }
        for missing in [none, empty] {
            assert_ne!(classify_session(true, missing, empty, false), OdinWayland);
            assert_eq!(classify_session(true, missing, none, false), Other);
        }
    }

    fn config(choice: Choice, support: Support, profile: Option<&Path>, reserved: &[&str]) -> BTreeMap<String, String> {
        let mut c = Command::new("/not-run");
        configure(&mut c, choice, support, profile, |k| reserved.contains(&k));
        c.get_envs()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.unwrap().to_string_lossy().into_owned()))
            .collect()
    }

    #[test]
    fn inaccessible_fex_profile_is_not_a_missing_profile() {
        use std::io::ErrorKind;
        assert_eq!(profile_present(Ok(())), Some(true));
        assert_eq!(profile_present(Err(ErrorKind::NotFound.into())), Some(false));
        assert_eq!(profile_present(Err(ErrorKind::PermissionDenied.into())), None);
    }

    #[test]
    fn sdl_profile_only_reaches_the_matching_wayland_process() {
        let profile = Path::new("/example with spaces/图形.json");
        let s = Support::TranslatedSdl;
        let values = config(Choice::PreferWayland, s, Some(profile), &[]);
        assert_eq!(values.len(), 3);
        assert_eq!(values["SDL_VIDEODRIVER"], "wayland");
        assert_eq!(values["SDL_VIDEO_DRIVER"], "wayland");
        assert_eq!(values["FEX_APP_CONFIG"], profile.to_str().unwrap());
        let json: serde_json::Value = serde_json::from_slice(FEX_BYTES).unwrap();
        assert_eq!(json, serde_json::json!({"ThunksDB":{"drm":0,"GL":0}}));
        assert!(config(Choice::PreferWayland, s, None, &[]).is_empty());
        for flag in [
            "FEX_APP_CONFIG",
            "FEX_APP_CONFIG_LOCATION",
            "SDL_VIDEODRIVER",
            "SDL_VIDEO_DRIVER",
        ] {
            assert!(config(Choice::PreferWayland, s, Some(profile), &[flag]).is_empty());
        }
        let x = config(Choice::Xwayland, s, Some(profile), &[]);
        assert_eq!(x.len(), 2);
        assert_eq!(x["SDL_VIDEODRIVER"], "x11");
        assert!(!x.contains_key("FEX_APP_CONFIG"));
    }

    #[test]
    fn explicit_options_have_priority_and_tools_do_not_change() {
        let s = Support::ProtonWayland;
        let auto = Choice::PreferWayland;
        let values = config(auto, s, None, &[]);
        assert_eq!(values.len(), 2);
        assert_eq!(values["PROTON_ENABLE_WAYLAND"], "1");
        assert_eq!(values["DISABLE_WINE_WAYLAND_STEAM_OVERLAY_LAYER"], "1");
        assert_eq!(config(auto, s, None, &["DISABLE_WINE_WAYLAND_STEAM_OVERLAY_LAYER"]).len(), 1);
        for flag in [
            "WINE_GRAPHICS_DRIVER",
            "PROTON_USE_WAYLAND",
            "PROTON_ENABLE_WAYLAND",
            "WAYLANDDRV_PRIMARY_MONITOR",
        ] {
            assert!(config(auto, s, None, &[flag]).is_empty());
            assert!(config(Choice::Xwayland, s, None, &[flag]).is_empty());
        }
        let x = config(Choice::Xwayland, s, None, &[]);
        assert_eq!(x["WINE_GRAPHICS_DRIVER"], "x11");
        assert_eq!(x["PROTON_ENABLE_WAYLAND"], "0");
        for route in [Choice::PreferWayland, Choice::Xwayland, Choice::Unchanged] {
            for support in [
                Support::Custom,
                Support::ProtonLegacy,
                Support::InputRequested,
                Support::Other,
            ] {
                assert!(config(route, support, Some(Path::new("/test")), &[]).is_empty());
            }
        }
        assert!(config(Choice::Unchanged, s, None, &[]).is_empty());
    }

    #[test]
    fn future_or_obsolete_preferences_keep_the_game_defaults() {
        let map: BTreeMap<u32, Choice> =
            serde_json::from_str(r#"{"700":"xwayland","701":"future","702":"prefer_wayland","703":"unchanged"}"#).unwrap();
        assert_eq!(map[&700], Choice::Xwayland);
        assert_eq!(map[&701], Choice::Unchanged);
        assert_eq!(map[&702], Choice::default());
        assert_eq!(map[&703], Choice::Unchanged);
        assert_eq!(map, serde_json::from_slice(&serde_json::to_vec(&map).unwrap()).unwrap());
    }

    #[test]
    fn incomplete_or_wrong_architecture_proton_driver_keeps_its_original_route() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let write = |name: &str, bytes: &[u8]| {
            let p = dir.join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, bytes).unwrap();
        };
        write("files/bin-arm64/wine", b"wine");
        write("proton", b"PROTON_ENABLE_WAYLAND WINE_GRAPHICS_DRIVER");
        write("files/lib/wine/aarch64-unix/winewayland.so", b"driver");
        assert_eq!(proton_support(dir, Some(true)), Support::ProtonLegacy);
        write("files/lib/wine/x86_64-windows/winewayland.drv", b"");
        assert_eq!(proton_support(dir, Some(true)), Support::ProtonLegacy);
        write("files/lib/wine/x86_64-windows/winewayland.drv", b"driver");
        assert_eq!(proton_support(dir, Some(false)), Support::ProtonLegacy);
        assert_eq!(proton_support(dir, None), Support::ProtonLegacy);
        assert_eq!(proton_support(dir, Some(true)), Support::ProtonWayland);
        write("proton", b"PROTON_ENABLE_WAYLAND WAYLAND_DISPLAY winex11.drv winewayland.drv");
        assert_eq!(proton_support(dir, Some(true)), Support::ProtonWayland);
        write("proton", b"only x11");
        assert_eq!(proton_support(dir, Some(true)), Support::ProtonLegacy);
    }

    #[test]
    fn require_a_matching_bundled_x86_sdl_with_both_backends() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("Example 测试");
        let exe = dir.join("sample");
        let sdl = dir.join("lib64/libSDL2-2.0.so.0");
        fs::create_dir_all(sdl.parent().unwrap()).unwrap();
        let mut sample = vec![0; 20];
        sample[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        sample[18] = 62;
        fs::write(&exe, &sample).unwrap();
        fs::write(&sdl, &sample).unwrap();
        assert!(!bundled_sdl(&exe));
        sample.extend_from_slice(b"libwayland-client.so.0\0SDL_VIDEODRIVER\0libX11.so.6\0");
        fs::write(&sdl, &sample).unwrap();
        assert!(bundled_sdl(&exe));
        let other = tmp.path().join("outside");
        fs::rename(&sdl, &other).unwrap();
        symlink(&other, &sdl).unwrap();
        assert!(!bundled_sdl(&exe));
        sample[18] = 183;
        fs::write(&exe, &sample).unwrap();
        assert!(!x64_elf(&exe));
    }
}
