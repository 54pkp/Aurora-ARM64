//! Per-title selection for the standalone Odin Wayland login.
//! Never change Proton, WINEPREFIX, the desktop or a user's FEX profile.
//! Xwayland remains available for tools without a native display driver.
use super::{UserOptions, linux};
pub use super::odin_wrapper::{
    ComposedLaunch, FrameGenPlugin, LaunchEnvState, PluginLaunchSpec, WrapperComposeError, WrapperConflict,
    compose_shortcut_launch, compose_steam_launch, format_options,
};
use model::{AppId, OwnedApp};
use std::{
    collections::BTreeMap,
    env,
    ffi::OsStr,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
};

const GAMESCOPE_WSI: &str = "ENABLE_GAMESCOPE_WSI";

pub use super::runtime_config::{PRESERVED_GRAPHICS_VARS, WAYLAND_ONLY_WSI_VARS, XWAYLAND_ONLY_WSI_VARS};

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

fn legacy_choice(id: AppId) -> Choice {
    if crate::store::qa_play_active() {
        return Choice::default();
    }
    PREFERENCES.lock().unwrap_or_else(|e| e.into_inner()).get(&id).copied().unwrap_or_default()
}

fn driver_for(prefs: super::runtime_config::PerGameDisplayPreferences, proton: bool, legacy: Choice) -> Choice {
    let route = if proton { prefs.proton_driver } else { prefs.fex_driver };
    route.map(|r| r.to_odin_choice()).unwrap_or(legacy)
}

pub fn choice(id: AppId) -> Choice {
    driver_for(super::runtime_config::display_preferences(id), true, legacy_choice(id))
}

pub fn set(id: AppId, value: Choice) {
    let driver = super::runtime_config::ProtonWaylandPreference::from_odin_choice(value);
    if super::runtime_config::edit_display_preferences(id, |p| {
        p.proton_driver = Some(driver);
        p.fex_driver = Some(driver);
    }).is_ok() {
        remember_driver(id, value);
    }
}

// Compatibility mirror for old preferences readers. Never publish a failed durable edit.
pub(super) fn remember_driver(id: AppId, value: Choice) {
    // A private choice belongs only to the locked parent snapshot, never
    // to the compatibility mirror included in the persistent preferences.
    if id == 0 || crate::store::qa_play_active() {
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

fn elf_machine(path: &Path) -> Option<[u8; 2]> {
    let mut header = [0; 20];
    super::odin_native::open_regular(path)
        .is_ok_and(|file| file.is_some_and(|mut f| f.read_exact(&mut header).is_ok()))
        .then_some(())?;
    (&header[..7] == b"\x7fELF\x02\x01\x01").then_some([header[18], header[19]])
}

fn x64_elf(path: &Path) -> bool {
    elf_machine(path) == Some([62, 0])
}

fn arm64_elf(path: &Path) -> bool {
    elf_machine(path) == Some([183, 0])
}

fn bundled_sdl(exe: &Path) -> bool {
    let Some(base) = exe.parent() else { return false };
    if !x64_elf(exe) {
        return false;
    }
    let Ok(base) = base.canonicalize() else { return false };
    // Require the actual bundled library (SDL2 or SDL3) to advertise Wayland support.
    // Do not infer a driver from a game name or the presence of FEX alone.
    ["lib64", "lib", ""].iter().any(|dir| {
        let sdl2 = base.join(dir).join("libSDL2-2.0.so.0").canonicalize().ok().is_some_and(|p| {
            p.starts_with(&base)
                && x64_elf(&p)
                && file_bytes(&p, 16 * 1024 * 1024).is_some_and(|bytes| {
                    contains(&bytes, b"libwayland-client.so.0")
                        && contains(&bytes, b"SDL_VIDEODRIVER")
                        && contains(&bytes, b"libX11.so.6")
                })
        });
        let sdl3 = base.join(dir).join("libSDL3.so.0").canonicalize().ok().is_some_and(|p| {
            p.starts_with(&base)
                && x64_elf(&p)
                && file_bytes(&p, 16 * 1024 * 1024).is_some_and(|bytes| {
                    contains(&bytes, b"libwayland-client.so.0")
                        && (contains(&bytes, b"SDL_VIDEO_DRIVER") || contains(&bytes, b"SDL_VIDEODRIVER"))
                })
        });
        sdl2 || sdl3
    })
}

fn has_bundled_sdl_entry(base: &Path) -> bool {
    ["lib64", "lib", ""].iter().any(|dir| {
        ["libSDL2-2.0.so.0", "libSDL3.so.0"].iter().any(|name| {
            // A broken or unreadable vendored entry is not a verified system SDL.
            match std::fs::symlink_metadata(base.join(dir).join(name)) {
                Ok(_) => true,
                Err(err) => err.kind() != std::io::ErrorKind::NotFound,
            }
        })
    })
}

fn system_sdl_x64(exe: &Path) -> bool {
    if !x64_elf(exe) {
        return false;
    }
    // Only fall back to system SDL2/SDL3 detection when no bundled SDL library
    // sits next to the executable (avoiding broken/X11-only bundled copies).
    let has_bundled = exe.parent().is_some_and(has_bundled_sdl_entry);
    if has_bundled {
        return false;
    }
    file_bytes(exe, 16 * 1024 * 1024).is_some_and(|bytes| {
        contains(&bytes, b"libSDL2-2.0.so.0") || contains(&bytes, b"libSDL3.so.0")
    })
}

fn native_arm64_sdl(exe: &Path) -> bool {
    if !arm64_elf(exe) {
        return false;
    }
    if let Some(base) = exe.parent().and_then(|p| p.canonicalize().ok()) {
        let bundled = ["lib64", "lib", ""].iter().any(|dir| {
            ["libSDL2-2.0.so.0", "libSDL3.so.0"].iter().any(|lib| {
                base.join(dir).join(lib).canonicalize().ok().is_some_and(|p| {
                    p.starts_with(&base)
                        && arm64_elf(&p)
                        && file_bytes(&p, 16 * 1024 * 1024)
                            .is_some_and(|bytes| contains(&bytes, b"libwayland-client.so.0"))
                })
            })
        });
        if bundled {
            return true;
        }
        if has_bundled_sdl_entry(&base) {
            return false;
        }
    }
    file_bytes(exe, 16 * 1024 * 1024).is_some_and(|bytes| {
        contains(&bytes, b"libSDL2-2.0.so.0")
            || contains(&bytes, b"libSDL3.so.0")
            || contains(&bytes, b"libwayland-client.so.0")
    })
}

/// Decouple `PROTON_ENABLE_WAYLAND=1` from `needs_aurora_input_route` when an
/// Xbox/xb360 gamepad target (e.g. InputPlumber `xb360`) is active and neither
/// an explicit Steam Input force-enable nor a custom binding requires Aurora's
/// translation layer.
fn proton_wayland_blocked_by_input_route(
    needs_input_route: bool,
    xbox_enabled: usize,
    has_custom_binding: bool,
    explicit_steam_input: bool,
) -> bool {
    if !needs_input_route {
        return false;
    }
    if xbox_enabled > 0 && !has_custom_binding && !explicit_steam_input {
        return false;
    }
    true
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
        // when enabling the native driver. Keep the player's input route when
        // translation is genuinely required, but allow Wayland direct scanout
        // when an xb360/Xbox device serves XInput/evdev directly.
        if driver == Support::ProtonWayland {
            let needs_route = super::needs_aurora_input_route(id, controller);
            let summary = crate::pads::connected_summary();
            let has_custom =
                crate::input_config::app_binding(id) != crate::input_config::BindingChoice::Auto;
            let explicit_si = crate::pads::effective_controller_override(id, controller) == 1;
            if proton_wayland_blocked_by_input_route(
                needs_route,
                summary.xbox_enabled,
                has_custom,
                explicit_si,
            ) {
                return Support::InputRequested;
            }
        }
        return driver;
    }
    if native_arm64_sdl(&exe) {
        return Support::TranslatedSdl;
    }
    if !Path::new("/usr/bin/FEX").is_file()
        || fex_profile().is_none()
        || (!bundled_sdl(&exe) && !system_sdl_x64(&exe))
    {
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
                // Select the display driver, not Wine's decoration policy.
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

/// Advisory UI evidence only; no endpoint connection or launch is attempted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XwaylandAvailability {
    /// The parent's DISPLAY is missing or empty; automatic selection will skip Xwayland.
    NoDisplay,
    /// A local address is consistent with the managed Sway handoff, not proof it works.
    LocalAddress,
    /// No managed local X11 address could be confirmed (e.g. bare "0").
    Unverified,
}

fn parent_x11_display_missing(display: Option<&OsStr>) -> bool {
    display.is_none_or(OsStr::is_empty)
}

fn classify_xwayland_availability(
    session: DisplaySession,
    sway_session_hint: bool,
    display: Option<&OsStr>,
) -> XwaylandAvailability {
    if session != DisplaySession::OdinWayland {
        return XwaylandAvailability::Unverified;
    }
    if parent_x11_display_missing(display) {
        return XwaylandAvailability::NoDisplay;
    }
    if sway_session_hint
        && display.and_then(OsStr::to_str)
            .and_then(|name| name.strip_prefix(':'))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    {
        XwaylandAvailability::LocalAddress
    } else {
        XwaylandAvailability::Unverified
    }
}

/// Report the address Aurora received, never claim that the X11 socket is live
/// or that a game uses it. Only Sway's local :N handshake shape is recognized.
pub fn xwayland_availability() -> XwaylandAvailability {
    let sway_session_hint = env::var("AURORA_SWAY_PID").ok()
        .and_then(|pid| pid.parse::<u32>().ok()).is_some_and(|pid| pid > 1)
        && env::var_os("SWAYSOCK").is_some_and(|name| !name.is_empty());
    classify_xwayland_availability(
        current_session(), sway_session_hint, env::var_os("DISPLAY").as_deref(),
    )
}

pub fn gamescope_display_present() -> bool {
    current_session() == DisplaySession::GamescopeDisplay
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn saved_scaling_for_managed_launch(app: AppId) -> Option<crate::perf_profile::ScalingMode> {
    if app == 0 || !is_dedicated_wayland_session() { return None; }
    super::runtime_config::display_preferences(app).scaling
}

pub(super) fn is_dedicated_wayland_session() -> bool {
    current_session() == DisplaySession::OdinWayland
}

/// Strip `ENABLE_GAMESCOPE_WSI=1` in dedicated Odin Wayland sessions while
/// preserving Auto HDR, docked display graphics variables, and explicit `0`.
fn apply_session_wsi_policy(cmd: &mut Command, session: DisplaySession, inherited_wsi: Option<&OsStr>) {
    if session != DisplaySession::OdinWayland {
        return;
    }
    let explicit = cmd
        .get_envs()
        .find(|(key, _)| *key == GAMESCOPE_WSI)
        .map(|(_, value)| value.map(OsStr::to_os_string));
    match explicit {
        Some(Some(val)) if val.as_os_str() == OsStr::new("1") => {
            cmd.env_remove(GAMESCOPE_WSI);
        }
        None if inherited_wsi == Some(OsStr::new("1")) => {
            cmd.env_remove(GAMESCOPE_WSI);
        }
        _ => {}
    }
}

/// Apply the current session's Gamescope WSI / Auto HDR preservation rule to a
/// child command (useful for both Steam games and non-Steam shortcuts).
pub fn apply_wsi_policy(cmd: &mut Command) {
    apply_session_wsi_policy(cmd, current_session(), env::var_os(GAMESCOPE_WSI).as_deref());
}

/// Isolate Vulkan/WSI swapchain environment variables for the selected display
/// backend so switching between Wayland and Xwayland games never leaks stale
/// opposite-backend WSI variables. Explicit per-game user overrides (`user_reserved`)
/// are always respected.
pub fn isolate_swapchain_env(cmd: &mut Command, route: Choice, user_reserved: impl Fn(&str) -> bool) {
    for key in super::runtime_config::stale_wsi_keys(super::runtime_config::ProtonWaylandPreference::from_odin_choice(route)) {
        if !user_reserved(key) {
            cmd.env_remove(key);
        }
    }
}

/// Apply display-route variables onto a launch-scoped [`LaunchEnvState`] without
/// overwriting Auto HDR, docked graphics, or explicit per-game user settings,
/// while scrubbing stale opposite-backend Vulkan/WSI swapchain variables.
pub fn apply_to_env_state(state: &mut LaunchEnvState, route: Choice, what: Support, profile: Option<&Path>) {
    apply_to_env_state_reserved(state, route, what, profile, |_| false);
}

/// The optional ownership predicate also protects explicit assignments whose value
/// happens to equal the inherited value (provenance cannot be inferred from a map).
pub fn apply_to_env_state_reserved(state: &mut LaunchEnvState, route: Choice, what: Support,
    profile: Option<&Path>, explicitly_set: impl Fn(&str) -> bool) {
    let reserved = |key: &str| explicitly_set(key)
        || state.current_env().get(key) != state.baseline_env().get(key)
        || state.active_wrappers().iter().any(|arg| arg.split_once('=').is_some_and(|(k, _)| k == key));
    let mut scratch = Command::new("/not-run");
    configure(&mut scratch, route, what, profile, |key| {
        reserved(key) || (key != "WAYLANDDRV_PRIMARY_MONITOR" && state.current_env().contains_key(key))
    });
    if scratch.get_envs().next().is_none() { return; }
    isolate_swapchain_env(&mut scratch, route, reserved);
    for (key, value) in scratch.get_envs() {
        if let Some(key) = key.to_str() {
            state.apply_override(key, value.and_then(|v| v.to_str()).map(str::to_owned));
        }
    }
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
    let session = current_session();
    let user_reserved = |key: &str| opts.env.iter().any(|(k, _)| k == key)
        || opts.wrapper.iter().any(|arg| arg.split_once('=').is_some_and(|(k, _)| k == key));
    if !user_reserved(GAMESCOPE_WSI) {
        apply_session_wsi_policy(cmd, session, env::var_os(GAMESCOPE_WSI).as_deref());
    }
    if app.app_id == 0 || session != DisplaySession::OdinWayland { return; }
    let prefs = super::runtime_config::display_preferences(app.app_id);
    let route = driver_for(prefs, plan.proton_dir().is_some(), legacy_choice(app.app_id));
    // The final performance launch step resolves scaling with the QAM scope;
    // display routing must not write a competing or already-applied hint.
    // prefer_direct_scanout is a preference, not a license to reconfigure an output.
    if route == Choice::Unchanged
        || child_display_disabled(cmd, opts, route)
        || (route == Choice::Xwayland && parent_x11_display_missing(env::var_os("DISPLAY").as_deref()))
    {
        return;
    }
    let what = inspect(app.app_id, plan, dir, controller);
    let exe = plan.exe(dir);
    let is_arm64_native = what == Support::TranslatedSdl && arm64_elf(&exe);
    let profile = (what == Support::TranslatedSdl && !is_arm64_native)
        .then(fex_profile)
        .flatten();
    let set: Vec<_> = cmd.get_envs().map(|(k, _)| k.to_owned()).collect();
    let reserved = |key: &str| set.iter().any(|k| k == key) || user_reserved(key)
        || (key != "WAYLANDDRV_PRIMARY_MONITOR" && env::var_os(key).is_some());
    let mut selected = Command::new("/not-run");
    if is_arm64_native {
        if !reserved("SDL_VIDEODRIVER") && !reserved("SDL_VIDEO_DRIVER") {
            let video = if route == Choice::PreferWayland {
                "wayland,x11"
            } else {
                "x11"
            };
            selected.env("SDL_VIDEODRIVER", video).env("SDL_VIDEO_DRIVER", video);
        }
    } else {
        configure(&mut selected, route, what, profile.as_deref(), reserved);
    }
    // Only scrub for a route we actually selected; fallback/explicit driver choices are opaque.
    if selected.get_envs().next().is_none() { return; }
    isolate_swapchain_env(cmd, route, |key| user_reserved(key) || set.iter().any(|k| k == key));
    for (key, value) in selected.get_envs() {
        if let Some(value) = value { cmd.env(key, value); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::runtime_config::ENV_PROTON_NO_WM_DECORATION;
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
    fn xwayland_availability_reports_missing_and_keeps_nonempty_launch_semantics() {
        use DisplaySession::*;
        use XwaylandAvailability::*;
        for display in [None, Some(OsStr::new(""))] {
            assert!(parent_x11_display_missing(display));
            assert_eq!(classify_xwayland_availability(OdinWayland, true, display), NoDisplay);
        }
        for value in [":0", ":12"] {
            let display = Some(OsStr::new(value));
            assert!(!parent_x11_display_missing(display));
            assert_eq!(classify_xwayland_availability(OdinWayland, true, display), LocalAddress);
            assert_eq!(classify_xwayland_availability(OdinWayland, false, display), Unverified);
            assert_eq!(classify_xwayland_availability(GamescopeDisplay, true, display), Unverified);
            assert_eq!(classify_xwayland_availability(Other, true, display), Unverified);
        }
        for value in ["0", ":0.0", "host:0", ":", " :0", ":a"] {
            let display = Some(OsStr::new(value));
            // Preserve the launcher's nonempty check; the UI does not attest a live endpoint.
            assert!(!parent_x11_display_missing(display));
            assert_eq!(classify_xwayland_availability(OdinWayland, true, display), Unverified);
        }
    }

    #[test]
    fn xwayland_advisory_does_not_override_explicit_child_settings() {
        let mut cmd = Command::new("/not-run");
        cmd.env("DISPLAY", ":0");
        let user = UserOptions::parse("DISPLAY=:0 env -- DISPLAY= %command%");
        assert!(child_display_disabled(&cmd, &user, Choice::Xwayland));
        let user = UserOptions::parse("DISPLAY= env -- DISPLAY=:7 %command%");
        assert!(!child_display_disabled(&cmd, &user, Choice::Xwayland));
        assert!(config(Choice::Xwayland, Support::ProtonWayland, None, &["WINE_GRAPHICS_DRIVER"]).is_empty());
        assert!(config(Choice::Xwayland, Support::ProtonWayland, None, &["PROTON_USE_WAYLAND"]).is_empty());
        assert_eq!(cmd.get_envs().count(), 1);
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
    fn w42a_native_route_neither_creates_nor_overwrites_decoration_options() {
        for reserved in [false, true] {
            for explicit in [None, Some("0"), Some("1")] {
                let mut cmd = Command::new("/not-run");
                if let Some(value) = explicit {
                    cmd.env(ENV_PROTON_NO_WM_DECORATION, value);
                }
                configure(&mut cmd, Choice::PreferWayland, Support::ProtonWayland, None,
                    |key| reserved && key == ENV_PROTON_NO_WM_DECORATION);
                assert!(cmd.get_envs().any(|(k, v)| k == "PROTON_ENABLE_WAYLAND" && v == Some(OsStr::new("1"))));
                assert_eq!(
                    cmd.get_envs().find(|(key, _)| *key == OsStr::new(ENV_PROTON_NO_WM_DECORATION)).map(|(_, v)| v),
                    explicit.map(|v| Some(OsStr::new(v))),
                );
            }
        }
    }

    #[test]
    fn explicit_options_have_priority_and_tools_do_not_change() {
        let s = Support::ProtonWayland;
        let auto = Choice::PreferWayland;
        let values = config(auto, s, None, &[]);
        assert_eq!(values.len(), 2);
        assert_eq!(values["PROTON_ENABLE_WAYLAND"], "1");
        assert!(!values.contains_key(ENV_PROTON_NO_WM_DECORATION));
        assert_eq!(values["DISABLE_WINE_WAYLAND_STEAM_OVERLAY_LAYER"], "1");
        let overlay_reserved = config(auto, s, None, &["DISABLE_WINE_WAYLAND_STEAM_OVERLAY_LAYER"]);
        assert!(!overlay_reserved.contains_key("DISABLE_WINE_WAYLAND_STEAM_OVERLAY_LAYER"));
        assert!(!overlay_reserved.contains_key(ENV_PROTON_NO_WM_DECORATION));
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
        assert!(!x.contains_key(ENV_PROTON_NO_WM_DECORATION));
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
    fn per_game_drivers_and_scaling_are_child_scoped_not_output_commands() {
        use super::super::runtime_config::{PerGameDisplayPreferences, ProtonWaylandPreference};
        use crate::perf_profile::ScalingMode;
        let prefs = PerGameDisplayPreferences {
            proton_driver: Some(ProtonWaylandPreference::UseXwayland),
            fex_driver: Some(ProtonWaylandPreference::PreferWayland),
            scaling: Some(ScalingMode::Fit), prefer_direct_scanout: Some(true),
        };
        assert_eq!(driver_for(prefs, true, Choice::Unchanged), Choice::Xwayland);
        assert_eq!(driver_for(prefs, false, Choice::Unchanged), Choice::PreferWayland);
        assert_eq!(driver_for(Default::default(), false, Choice::Unchanged), Choice::Unchanged);
        use crate::perf_profile::{apply_profile_to_command_with, ProfileStore, SCALING_MODE_HINT};
        let store = ProfileStore::default();
        let intent = store.launch_profile(Some(42), prefs.scaling);
        let mut child = Command::new("not-run");
        apply_profile_to_command_with(&mut child, &intent, &Default::default(), &[], None);
        assert_eq!(child.get_envs().find(|(k, _)| *k == SCALING_MODE_HINT).unwrap().1, Some(OsStr::new("fit")));
        let mut explicit = Command::new("not-run");
        explicit.env_remove(SCALING_MODE_HINT);
        apply_profile_to_command_with(&mut explicit, &intent, &Default::default(), &[], None);
        assert_eq!(explicit.get_envs().find(|(k, _)| *k == SCALING_MODE_HINT).unwrap().1, None);
    }

    #[test]
    fn m55o_reopen_game_default_and_split_driver_choices_keep_neighbor_resolution() {
        use super::super::runtime_config::{
            AppRuntimeConfig, PerGameDisplayPreferences, ProtonWaylandPreference,
            config_path_in, load_runtime_display_from, save_runtime_display_to, save_to,
        };
        use crate::perf_profile::ScalingMode;
        use ProtonWaylandPreference::{GameDefault, PreferWayland, UseXwayland};

        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let app = 401;
        let neighbor = 402;
        let neighbor_cfg = AppRuntimeConfig {
            resolution_override: Some("1920x1080".into()), ..Default::default()
        };
        let neighbor_display = PerGameDisplayPreferences {
            proton_driver: Some(PreferWayland), fex_driver: Some(GameDefault),
            scaling: Some(ScalingMode::Fill), prefer_direct_scanout: Some(false),
        };
        save_runtime_display_to(base, neighbor, &neighbor_cfg, neighbor_display).unwrap();
        let neighbor_path = config_path_in(base, neighbor);
        let neighbor_bytes = std::fs::read(&neighbor_path).unwrap();

        // Simulate old per-title preferences coexisting with the current file.
        // An explicit GameDefault is a real value, not a missing preference.
        let legacy = Choice::Xwayland;
        let (_, empty) = load_runtime_display_from(base, app);
        assert_eq!(driver_for(empty, true, legacy), Choice::Xwayland);

        let mut cfg = AppRuntimeConfig {
            resolution_override: Some("1280x720".into()), ..Default::default()
        };
        for (proton, fex, scaling, p_choice, f_choice) in [
            (GameDefault, UseXwayland, ScalingMode::Auto, Choice::Unchanged, Choice::Xwayland),
            (PreferWayland, GameDefault, ScalingMode::Fit, Choice::PreferWayland, Choice::Unchanged),
            (UseXwayland, PreferWayland, ScalingMode::Integer, Choice::Xwayland, Choice::PreferWayland),
            (GameDefault, GameDefault, ScalingMode::Auto, Choice::Unchanged, Choice::Unchanged),
        ] {
            let wanted = PerGameDisplayPreferences {
                proton_driver: Some(proton), fex_driver: Some(fex), scaling: Some(scaling),
                prefer_direct_scanout: Some(false),
            };
            save_runtime_display_to(base, app, &cfg, wanted).unwrap();

            // A runtime-only resolution edit must retain independent driver choices.
            cfg.resolution_override = if scaling == ScalingMode::Auto {
                None
            } else {
                Some("1600x900".into())
            };
            save_to(base, app, &cfg).unwrap();

            let (reopened_cfg, reopened_display) = load_runtime_display_from(base, app);
            assert_eq!(reopened_cfg, cfg);
            assert_eq!(reopened_display, wanted);
            assert_eq!(driver_for(reopened_display, true, legacy), p_choice);
            assert_eq!(driver_for(reopened_display, false, legacy), f_choice);
            assert_eq!(load_runtime_display_from(base, neighbor),
                (neighbor_cfg.clone(), neighbor_display));
            assert_eq!(std::fs::read(&neighbor_path).unwrap(), neighbor_bytes);

            // Build only child command metadata, never start or bind a driver.
            let mut cmd = Command::new("not-run");
            configure(&mut cmd, driver_for(reopened_display, true, legacy), Support::ProtonWayland, None, |_| false);
            let flag = cmd.get_envs().find(|(k, _)| *k == "PROTON_ENABLE_WAYLAND").map(|(_, v)| v);
            assert_eq!(flag, match p_choice {
                Choice::Unchanged => None,
                Choice::PreferWayland => Some(Some(OsStr::new("1"))),
                Choice::Xwayland => Some(Some(OsStr::new("0"))),
            });
        }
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
        assert!(arm64_elf(&exe));
        // A redirected bundled library must not be reclassified as system SDL.
        assert!(!native_arm64_sdl(&exe));
        fs::remove_file(&sdl).unwrap();
        assert!(native_arm64_sdl(&exe));
    }

    #[test]
    fn bundled_sdl3_and_system_sdl2_x64_are_detected_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("sdl3-game");
        let exe = dir.join("game");
        let sdl3 = dir.join("lib/libSDL3.so.0");
        fs::create_dir_all(sdl3.parent().unwrap()).unwrap();
        let mut x64 = vec![0; 20];
        x64[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        x64[18] = 62;
        fs::write(&exe, &x64).unwrap();
        let mut sdl3_bytes = x64.clone();
        sdl3_bytes.extend_from_slice(b"libwayland-client.so.0\0SDL_VIDEO_DRIVER\0");
        fs::write(&sdl3, &sdl3_bytes).unwrap();
        assert!(bundled_sdl(&exe));
        assert!(!system_sdl_x64(&exe));

        // System-SDL2 game without bundled libSDL2.
        let sys_dir = tmp.path().join("sys-sdl2");
        fs::create_dir_all(&sys_dir).unwrap();
        let sys_exe = sys_dir.join("game");
        let mut sys_bytes = x64;
        sys_bytes.extend_from_slice(b"libSDL2-2.0.so.0\0");
        fs::write(&sys_exe, &sys_bytes).unwrap();
        assert!(!bundled_sdl(&sys_exe));
        assert!(system_sdl_x64(&sys_exe));
    }

    #[test]
    fn proton_wayland_decouples_from_input_route_when_xb360_is_active() {
        // Active xb360 without custom binding or explicit Steam Input force allows Wayland.
        assert!(!proton_wayland_blocked_by_input_route(true, 1, false, false));
        // Explicit Steam Input force or custom binding still keeps InputRequested.
        assert!(proton_wayland_blocked_by_input_route(true, 1, true, false));
        assert!(proton_wayland_blocked_by_input_route(true, 1, false, true));
        // No Xbox controller active still keeps InputRequested.
        assert!(proton_wayland_blocked_by_input_route(true, 0, false, false));
        // When input route is not needed, never block.
        assert!(!proton_wayland_blocked_by_input_route(false, 0, false, false));
    }

    #[test]
    fn dedicated_wayland_strips_gamescope_wsi_and_preserves_hdr_and_docked_vars() {
        let mut cmd = Command::new("/not-run");
        cmd.env("DXVK_HDR", "1")
            .env("PROTON_ENABLE_HDR", "1")
            .env("ENABLE_HDR_WSI", "1")
            .env("MESA_VK_WSI_PRESENT_MODE", "mailbox")
            .env("ENABLE_GAMESCOPE_WSI", "1");

        apply_session_wsi_policy(&mut cmd, DisplaySession::OdinWayland, Some(OsStr::new("1")));
        configure(&mut cmd, Choice::PreferWayland, Support::ProtonWayland, None, |_| false);

        let envs: BTreeMap<String, Option<String>> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|s| s.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(envs.get("ENABLE_GAMESCOPE_WSI"), Some(&None));
        assert_eq!(envs.get("DXVK_HDR").and_then(|v| v.as_deref()), Some("1"));
        assert_eq!(envs.get("PROTON_ENABLE_HDR").and_then(|v| v.as_deref()), Some("1"));
        assert_eq!(envs.get("ENABLE_HDR_WSI").and_then(|v| v.as_deref()), Some("1"));
        assert_eq!(envs.get("MESA_VK_WSI_PRESENT_MODE").and_then(|v| v.as_deref()), Some("mailbox"));
        assert_eq!(envs.get("PROTON_ENABLE_WAYLAND").and_then(|v| v.as_deref()), Some("1"));

        // Explicit ENABLE_GAMESCOPE_WSI=0 is untouched, while inherited =1 is stripped.
        let mut inherited = Command::new("/not-run");
        apply_session_wsi_policy(&mut inherited, DisplaySession::OdinWayland, Some(OsStr::new("1")));
        assert!(inherited.get_envs().any(|(k, v)| k == "ENABLE_GAMESCOPE_WSI" && v.is_none()));

        let mut explicit_zero = Command::new("/not-run");
        explicit_zero.env("ENABLE_GAMESCOPE_WSI", "0");
        apply_session_wsi_policy(&mut explicit_zero, DisplaySession::OdinWayland, Some(OsStr::new("1")));
        assert!(explicit_zero.get_envs().any(|(k, v)| k == "ENABLE_GAMESCOPE_WSI" && v == Some(OsStr::new("0"))));

        // Gamescope session preserves ENABLE_GAMESCOPE_WSI=1 alongside Auto HDR vars.
        let mut gs = Command::new("/not-run");
        gs.env("DXVK_HDR", "1").env("ENABLE_GAMESCOPE_WSI", "1");
        apply_session_wsi_policy(&mut gs, DisplaySession::GamescopeDisplay, Some(OsStr::new("1")));
        assert!(gs.get_envs().any(|(k, v)| k == "ENABLE_GAMESCOPE_WSI" && v == Some(OsStr::new("1"))));
        assert!(gs.get_envs().any(|(k, v)| k == "DXVK_HDR" && v == Some(OsStr::new("1"))));
    }

    #[test]
    fn switching_games_and_exit_restores_clean_display_and_graphics_env() {
        let baseline = BTreeMap::from([
            ("WAYLAND_DISPLAY".into(), "wayland-1".into()),
            ("DXVK_HDR".into(), "1".into()),
            ("PROTON_ENABLE_HDR".into(), "1".into()),
            ("ENABLE_HDR_WSI".into(), "1".into()),
            ("ENABLE_GAMESCOPE_WSI".into(), "1".into()),
        ]);
        let mut state = LaunchEnvState::new(baseline.clone());
        let steam = compose_steam_launch(
            "TU_DEBUG=sysmem %command% -novid",
            &PluginLaunchSpec {
                armada_control: true,
                framegen: FrameGenPlugin::LsfgVk,
                env: vec![("DISABLE_LSFG_SGSR".into(), "0".into())],
                ..Default::default()
            },
            true,
        )
        .unwrap();
        state.enter_game("steam:100", &steam, true);
        apply_to_env_state(&mut state, Choice::PreferWayland, Support::ProtonWayland, None);
        assert_eq!(state.current_env().get("PROTON_ENABLE_WAYLAND").map(String::as_str), Some("1"));
        assert_eq!(state.current_env().get("DXVK_HDR").map(String::as_str), Some("1"));
        assert!(!state.current_env().contains_key("ENABLE_GAMESCOPE_WSI"));

        // Switch to an Xwayland shortcut game: previous Proton Wayland & LSFG overrides are cleared.
        let shortcut = compose_shortcut_launch(
            r#""/mnt/SD Card/My Tools/wrap.sh" %command% --profile "docked 4k""#,
            &PluginLaunchSpec {
                framegen: FrameGenPlugin::Vela,
                env: vec![("ENABLE_VELA".into(), "1".into())],
                ..Default::default()
            },
            true,
        )
        .unwrap();
        state.enter_game("shortcut:200", &shortcut, true);
        apply_to_env_state(&mut state, Choice::Xwayland, Support::TranslatedSdl, None);
        assert!(!state.current_env().contains_key("PROTON_ENABLE_WAYLAND"));
        assert!(!state.current_env().contains_key("DISABLE_LSFG_SGSR"));
        assert!(!state.current_env().contains_key("TU_DEBUG"));
        assert_eq!(state.current_env().get("SDL_VIDEODRIVER").map(String::as_str), Some("x11"));
        assert_eq!(state.current_env().get("ENABLE_VELA").map(String::as_str), Some("1"));

        // On exit, every per-game display and plugin override is restored to the clean baseline.
        state.exit_game();
        assert_eq!(state.current_env(), &baseline);
    }

    #[test]
    fn w31a_fex_unavailable_route_and_equal_user_override_keep_graphics_state() {
        let key = "VK_X11_OVERRIDE_MIN_IMAGE_COUNT";
        let baseline = BTreeMap::from([(key.into(), "3".into()), ("DXVK_HDR".into(), "1".into())]);
        let mut state = LaunchEnvState::new(baseline.clone());
        state.enter_game("native", &ComposedLaunch::default(), false);
        apply_to_env_state(&mut state, Choice::PreferWayland, Support::TranslatedSdl, None);
        assert_eq!(state.current_env(), &baseline); // missing FEX profile is a full fallback
        apply_to_env_state_reserved(&mut state, Choice::PreferWayland, Support::TranslatedSdl,
            Some(Path::new("profile")), |k| k == key);
        assert_eq!(state.current_env().get(key), baseline.get(key));
        assert_eq!(state.current_env().get("SDL_VIDEODRIVER").map(String::as_str), Some("wayland"));
        state.exit_game();
        assert_eq!(state.current_env(), &baseline);
    }

    #[test]
    fn swapchain_isolation_strips_opposite_backend_wsi_vars_on_wayland_xwayland_switch() {
        // Switching to an Xwayland game strips inherited Wayland-only WSI/swapchain vars
        // unless explicitly requested in the game's Launch Options.
        let mut x11_cmd = Command::new("/not-run");
        x11_cmd
            .env("ENABLE_HDR_WSI", "1")
            .env("WAYLANDDRV_PRIMARY_MONITOR", "DSI-1")
            .env("DISABLE_WINE_WAYLAND_STEAM_OVERLAY_LAYER", "1")
            .env(ENV_PROTON_NO_WM_DECORATION, "1")
            .env("SDL_VIDEO_WAYLAND_SCALE_TO_DISPLAY", "1")
            .env("DXVK_HDR", "1");
        isolate_swapchain_env(&mut x11_cmd, Choice::Xwayland, |k| k == "WAYLANDDRV_PRIMARY_MONITOR");
        let x11_envs: BTreeMap<String, Option<String>> = x11_cmd
            .get_envs()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|s| s.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(x11_envs.get("ENABLE_HDR_WSI").and_then(|v| v.as_deref()), Some("1"));
        assert_eq!(x11_envs.get("DISABLE_WINE_WAYLAND_STEAM_OVERLAY_LAYER"), Some(&None));
        assert_eq!(x11_envs.get(ENV_PROTON_NO_WM_DECORATION), Some(&None));
        let mut manual = Command::new("/not-run");
        manual.env(ENV_PROTON_NO_WM_DECORATION, "0");
        isolate_swapchain_env(&mut manual, Choice::Xwayland, |k| k == ENV_PROTON_NO_WM_DECORATION);
        assert!(manual.get_envs().any(|(k, v)| k == ENV_PROTON_NO_WM_DECORATION && v == Some(OsStr::new("0"))));
        assert_eq!(x11_envs.get("SDL_VIDEO_WAYLAND_SCALE_TO_DISPLAY").and_then(|v| v.as_deref()), Some("1"));
        // Explicitly reserved user override and non-Wayland-only graphics vars are kept.
        assert_eq!(x11_envs.get("WAYLANDDRV_PRIMARY_MONITOR").and_then(|v| v.as_deref()), Some("DSI-1"));
        assert_eq!(x11_envs.get("DXVK_HDR").and_then(|v| v.as_deref()), Some("1"));

        // Switching to a native Wayland game strips X11/Xwayland-only swapchain vars.
        let mut wl_cmd = Command::new("/not-run");
        wl_cmd
            .env("__GL_SYNC_TO_VBLANK", "0")
            .env("MESA_GLX_FORCE_SWAPINTERVAL", "0")
            .env("VK_X11_OVERRIDE_MIN_IMAGE_COUNT", "3")
            .env("ENABLE_HDR_WSI", "1");
        isolate_swapchain_env(&mut wl_cmd, Choice::PreferWayland, |_| false);
        let wl_envs: BTreeMap<String, Option<String>> = wl_cmd
            .get_envs()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|s| s.to_string_lossy().into_owned())))
            .collect();
        assert_eq!(wl_envs.get("__GL_SYNC_TO_VBLANK"), Some(&None));
        assert_eq!(wl_envs.get("MESA_GLX_FORCE_SWAPINTERVAL"), Some(&None));
        assert_eq!(wl_envs.get("VK_X11_OVERRIDE_MIN_IMAGE_COUNT"), Some(&None));
        assert_eq!(wl_envs.get("ENABLE_HDR_WSI").and_then(|v| v.as_deref()), Some("1"));

        // LaunchEnvState emits env_remove on Command when switching Wayland -> Xwayland -> exit.
        let baseline = BTreeMap::from([
            ("WAYLAND_DISPLAY".into(), "wayland-1".into()),
            ("ENABLE_HDR_WSI".into(), "1".into()),
            ("WAYLANDDRV_PRIMARY_MONITOR".into(), "DSI-1".into()),
            ("VK_X11_OVERRIDE_MIN_IMAGE_COUNT".into(), "3".into()),
        ]);
        let mut state = LaunchEnvState::new(baseline.clone());
        let empty = ComposedLaunch::default();
        state.enter_game("steam:wayland", &empty, true);
        apply_to_env_state(&mut state, Choice::PreferWayland, Support::ProtonWayland, None);
        assert!(state.current_env().contains_key("ENABLE_HDR_WSI"));
        assert!(!state.current_env().contains_key("VK_X11_OVERRIDE_MIN_IMAGE_COUNT"));

        state.enter_game("steam:xwayland", &empty, true);
        apply_to_env_state(&mut state, Choice::Xwayland, Support::ProtonWayland, None);
        assert_eq!(state.current_env().get("ENABLE_HDR_WSI"), baseline.get("ENABLE_HDR_WSI"));
        assert_eq!(state.current_env().get("WAYLANDDRV_PRIMARY_MONITOR"), baseline.get("WAYLANDDRV_PRIMARY_MONITOR"));
        assert!(!state.current_env().contains_key("DISABLE_WINE_WAYLAND_STEAM_OVERLAY_LAYER"));
        assert!(!state.current_env().contains_key(ENV_PROTON_NO_WM_DECORATION));
        assert_eq!(state.current_env().get("WINE_GRAPHICS_DRIVER").map(String::as_str), Some("x11"));

        let mut child = Command::new("/not-run");
        state.apply_to_command(&mut child);
        assert!(!child.get_envs().any(|(k, _)| k == "ENABLE_HDR_WSI" || k == "WAYLANDDRV_PRIMARY_MONITOR"));

        state.exit_game();
        assert_eq!(state.current_env(), &baseline);
    }
}
