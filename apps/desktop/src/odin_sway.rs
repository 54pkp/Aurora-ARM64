//! A dedicated Sway session. The supervisor owns both children and sleeps in
//! epoll between lifecycle events. No process list scans or IPC polling.
use crate::bigpicture::quick_access::chord_bridge::{
    COMPOSITOR_ENV, MENU_CONTROLLER_ENV, menu_controller_env,
};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::{Duration, Instant};
use tokio::net::{UnixDatagram, UnixStream};
use tokio::process::{Child, Command};
use tokio::signal::unix::{SignalKind, signal};
use tokio::time::timeout;

pub(crate) mod ab_report;
mod boot_guard;
pub(crate) mod color;
pub(crate) mod drm_probe;
pub(crate) mod feedback;
mod focus;
#[path = "odin_sway/ipc.rs"]
mod ipc;
pub(crate) mod scanout_guard;
pub(crate) mod text_target;
mod plan;

pub(crate) use crate::odin_resume::recovery::command_toggles_dpms;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const HELPER: &str = "--odin-sway-ready";
const HANDSHAKE: &str = "AURORA_SWAY_HANDSHAKE";
const EXE: &str = "AURORA_SWAY_EXECUTABLE";
const PROBE: &str = "AURORA_ISOLATED_PROBE";
const DEFER_PLACEHOLDER: &str = "AURORA_SWAY_DEFER_PLACEHOLDER";
const PARK_SPLIT: &str = "AURORA_SWAY_PARK_SPLIT";
const DISPLAY_PPI_ENV: &str = "AURORA_DISPLAY_PPI";
/// AYN Odin 3 6" 1080p OLED (~367 PPI) -> 150% logical scaling (1280x720)
/// while Sway keeps physical `scale 1` for 1:1 game direct scanout.
const ODIN3_PANEL_PPI: &str = "367";
/// Fallback restore delay when a game window closes while its launch scope
/// still has live child processes.
#[allow(dead_code)]
pub(crate) const FALLBACK_RESTORE_DELAY: Duration = Duration::from_millis(150);

/// Skip the 150 ms `RESTORE_DELAY` when the launched game scope has already
/// exited cleanly (`scope_populated == Some(false)` or `!scope_open`),
/// making return to Aurora Home instant.
#[allow(dead_code)]
pub(crate) const fn restore_delay_for_scope(scope_populated: Option<bool>, scope_open: bool) -> Duration {
    if matches!(scope_populated, Some(false)) || !scope_open {
        Duration::ZERO
    } else {
        FALLBACK_RESTORE_DELAY
    }
}

fn display_ppi_env(headless: bool, value: Option<&OsStr>) -> Option<std::ffi::OsString> {
    if headless {
        return None;
    }
    match value {
        Some(existing) if !existing.is_empty() => Some(existing.to_os_string()),
        _ => Some(std::ffi::OsString::from(ODIN3_PANEL_PPI)),
    }
}

fn apply_display_scale_handoff(cmd: &mut Command, headless: bool, value: Option<&OsStr>) {
    if let Some(ppi) = display_ppi_env(headless, value) {
        cmd.env(DISPLAY_PPI_ENV, ppi);
    } else {
        cmd.env_remove(DISPLAY_PPI_ENV);
    }
}

fn drm_default_enabled(headless: bool, value: Option<&OsStr>) -> bool {
    if headless {
        value == Some(OsStr::new("1"))
    } else {
        value != Some(OsStr::new("0"))
    }
}

fn defer_placeholder_env(headless: bool, value: Option<&OsStr>) -> Option<&'static str> {
    drm_default_enabled(headless, value).then_some("1")
}

fn apply_placeholder_deferral(cmd: &mut Command, headless: bool, value: Option<&OsStr>) {
    if let Some(enabled) = defer_placeholder_env(headless, value) {
        cmd.env(DEFER_PLACEHOLDER, enabled);
    } else {
        cmd.env_remove(DEFER_PLACEHOLDER);
    }
}

fn apply_menu_controller(cmd: &mut Command, headless: bool, value: Option<&OsStr>) {
    if let Some(enabled) = menu_controller_env(headless, value) {
        cmd.env(MENU_CONTROLLER_ENV, enabled);
    } else {
        cmd.env_remove(MENU_CONTROLLER_ENV);
    }
}

pub(super) fn entrypoint() -> Option<Result<()>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.first()?.to_str()? {
        "--odin-sway" => Some((|| {
            let settings = Settings::read(&args[1..])?;
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(supervise(settings))
        })()),
        "--odin-display-plan" => Some(plan::report(&args[1..])),
        "--odin-ab-report" => Some(ab_report::cli(&args[1..])),
        "--odin-color-check" if args.len() == 1 => Some(color::replay()),
        "--odin-color-model" if args.len() == 1 => Some(color::model()),
        "--odin-color-tables" if args.len() == 2 => Some(color::stream(&args[1])),
        "--odin-color-check" | "--odin-color-model" | "--odin-color-tables" => Some(Err("invalid color diagnostic arguments".into())),
        HELPER => Some(notify()),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Settings {
    headless: bool,
    vulkan: bool,
    stock: bool,
    lab: Option<bool>,
    transform: u16,
    hz: u16,
}

impl Settings {
    fn parse(args: &[impl AsRef<OsStr>]) -> Result<Self> {
        let mut args = args.iter().map(|s| s.as_ref().to_str().unwrap_or(""));
        let headless = match args.next() {
            Some("--virtual") => true,
            Some("--drm") => false,
            _ => return Err("expected --virtual or --drm".into()),
        };
        let mut s = Settings {
            headless,
            vulkan: false,
            stock: false,
            lab: None,
            transform: 90,
            hz: 120,
        };
        for flag in args {
            match flag {
                "--vulkan" => s.vulkan = true,
                "--stock" if s.lab.is_none() => s.stock = true,
                "--lab-on" if !s.stock && s.lab.is_none() => s.lab = Some(true),
                "--lab-off" if !s.stock && s.lab.is_none() => s.lab = Some(false),
                "--reverse" => s.transform = 270,
                "--60hz" => s.hz = 60,
                _ => return Err("unknown or conflicting Sway option".into()),
            }
        }
        Ok(s)
    }

    fn read(args: &[impl AsRef<OsStr>]) -> Result<Self> {
        let settings = Self::parse(args)?;
        if [
            "WAYLAND_DISPLAY",
            "WAYLAND_SOCKET",
            "DISPLAY",
            "GAMESCOPE_WAYLAND_DISPLAY",
            "SWAYSOCK",
            "I3SOCK",
        ]
        .iter()
        .any(|name| env::var_os(name).is_some_and(|v| !v.is_empty()))
        {
            return Err("refusing to replace or nest in an existing graphical session".into());
        }
        if settings.headless {
            if env::var_os(PROBE).as_deref() != Some(OsStr::new("1"))
                || Path::new("/dev/input").exists()
                || Path::new("/run/dbus/system_bus_socket").exists()
                || fs::read_dir("/dev/dri")?.try_fold(false, |found, e| {
                    Ok::<_, io::Error>(found || e?.file_name().as_encoded_bytes().starts_with(b"card"))
                })?
            {
                return Err("use a render-node-only sandbox for --virtual".into());
            }
        } else if env::var_os(PROBE).is_some() || env::var_os("XDG_SESSION_ID").is_none() {
            return Err("a dedicated login session is required for --drm".into());
        }
        Ok(settings)
    }

    fn config(self) -> String {
        let (xwayland, panel, xwayland_rules) = if self.headless {
            ("disable", "HEADLESS-1", "")
        } else {
            // Strip Sway titlebars/borders from XWayland Wine/Proton windows
            // without forcing fullscreen on 1x1 placeholders (D04) or
            // multi-window launchers.
            ("enable", "DSI-1", "for_window [shell=\"xwayland\"] border none\n")
        };
        // Clockwise Sway angles. Keep 1:1 pixels; do not enable fractional scaling.
        // Never emit DPMS or output power commands (Qualcomm SM8750 DSI wedges with -110).
        let cfg = format!(
            "xwayland {xwayland}\n\
                 swaybg_command -\n\
                 default_border none\n\
                 default_floating_border none\n\
                 focus_follows_mouse no\n\
                 focus_on_window_activation focus\n\
                 for_window [tiling] fullscreen enable\n\
                 {xwayland_rules}\
                 seat * hide_cursor 150\n\
                 seat * hide_cursor when-typing enable\n\
                 bindsym --no-repeat F12 nop aurora-screenshot\n\
                 bindsym --no-repeat Mod4+1 nop aurora-guide\n\
                 bindsym --no-repeat Mod4+2 nop aurora-qam\n\
                 bindsym --no-repeat Mod4+x nop aurora-osk\n\
                 output {panel} mode 1080x1920@{}Hz transform {} scale 1\n\
                 exec exec \"$AURORA_SWAY_EXECUTABLE\" --odin-sway-ready\n",
            self.hz, self.transform
        );
        debug_assert!(!command_toggles_dpms(&cfg));
        cfg
    }
}

// Sway decides both display names. Pass only these names, never the compositor
// environment, to the parent. This also keeps the private wlroots out of games.
fn notify() -> Result<()> {
    let path = env::var_os(HANDSHAKE).ok_or("no supervisor")?;
    let data = (env::var("SWAYSOCK")?, env::var("WAYLAND_DISPLAY")?, env::var("DISPLAY").ok());
    std::os::unix::net::UnixDatagram::unbound()?.send_to(&serde_json::to_vec(&data)?, path)?;
    Ok(())
}

struct Runtime(PathBuf);

impl Runtime {
    fn create(dir: &Path) -> Result<Self> {
        let m = fs::symlink_metadata(dir)?;
        // SAFETY: geteuid has no preconditions.
        if !dir.is_absolute() || !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
            return Err("expected a private XDG_RUNTIME_DIR".into());
        }
        let path = dir.join(format!("aurora-sway-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        for name in ["ready", "config"] {
            let _ = fs::remove_file(self.0.join(name));
        }
        let _ = fs::remove_dir(&self.0);
    }
}

struct Displays {
    ipc: String,
    wayland: String,
    x11: Option<String>,
}

impl Displays {
    fn parse(data: &[u8], dir: &Path, headless: bool) -> Result<Self> {
        let (ipc, wayland, x11): (String, String, Option<String>) = serde_json::from_slice(data)?;
        fn numbered(s: &str, prefix: &str) -> bool {
            s.strip_prefix(prefix)
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        }
        if Path::new(&ipc).parent() != Some(dir)
            || !Path::new(&ipc).is_absolute()
            || !numbered(&wayland, "wayland-")
            || x11.as_deref().is_some_and(|x| headless || !numbered(x, ":"))
        {
            return Err("unexpected Sway display addresses".into());
        }
        Ok(Self { ipc, wayland, x11 })
    }

    async fn receive(socket: &UnixDatagram, dir: &Path, headless: bool, pid: u32) -> Result<Self> {
        let mut bytes = [0u8; 1024];
        let len = socket.recv(&mut bytes).await?;
        let names = Self::parse(&bytes[..len], dir, headless)?;
        for address in [PathBuf::from(&names.ipc), dir.join(&names.wayland)] {
            let peer = UnixStream::connect(address).await?.peer_cred()?;
            // SAFETY: geteuid has no preconditions.
            if peer.pid() != Some(pid as i32) || peer.uid() != unsafe { libc::geteuid() } {
                return Err("display socket belongs to another process".into());
            }
        }
        Ok(names)
    }
}

fn spawn(cmd: &mut Command) -> io::Result<Child> {
    let parent = std::process::id();
    // SAFETY: this single-threaded supervisor only makes async-signal-safe
    // system calls in the child and creates no shared state there.
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM, 0, 0, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() != parent as i32 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            Ok(())
        });
    }
    cmd.kill_on_drop(true).spawn()
}

async fn stop(child: &mut Child) -> io::Result<()> {
    if let Some(pid) = child.id() {
        // SAFETY: an unreaped direct child's PID cannot be recycled.
        unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        match timeout(Duration::from_secs(4), child.wait()).await {
            Ok(result) => {
                result?;
            }
            Err(_) => child.kill().await?,
        }
    }
    Ok(())
}

fn finished(name: &str, status: ExitStatus) -> Result<()> {
    if !status.success() {
        return Err(format!("{name} ended with {status}").into());
    }
    Ok(())
}

fn check_prelaunch_kms(settings: Settings, probe: impl FnOnce(bool)) {
    // Only probe physical KMS state for --drm launches, never --virtual headless.
    if !settings.headless {
        probe(settings.lab.is_some());
    }
}

async fn supervise(request: Settings) -> Result<()> {
    let exe = env::current_exe()?;
    let mut plan = plan::select(request, exe.parent().ok_or("missing application directory")?);
    let guard_path = (!request.headless).then(boot_guard::state_path).flatten();
    let mut guard_state = guard_path
        .as_deref()
        .map(boot_guard::load)
        .unwrap_or_default();
    if !request.headless {
        match boot_guard::evaluate(&guard_state, boot_guard::now_epoch(), plan != request) {
            boot_guard::BootDecision::Proceed => {}
            boot_guard::BootDecision::FallbackToStock { failures } => {
                eprintln!(
                    "aurora-sway: {failures} recent startup failure(s); auto-falling back to stock Sway"
                );
                plan = request;
            }
            boot_guard::BootDecision::FallbackToDesktop { failures, last_error } => {
                eprintln!(
                    "{}",
                    boot_guard::fallback_message(failures, &last_error, guard_path.as_deref())
                );
                return Err("anti-boot-loop guard tripped; falling back to desktop session".into());
            }
        }
    }
    check_prelaunch_kms(plan, drm_probe::warn_if_stale_kms_state);
    let mut retryable = false;
    let mut started_at = None;
    let mut outcome = run_once(plan, &mut retryable, &mut started_at).await;
    if outcome.is_err() && request != plan && retryable {
        // No client was launched. The previous child has exited or could
        // not be spawned. Never replace an active session or restart a game.
        eprintln!("aurora-sway: private display startup failed, trying stock Sway once");
        started_at = None;
        outcome = run_once(request, &mut retryable, &mut started_at).await;
    }
    if !request.headless {
        let uptime = started_at.map(|t| t.elapsed()).unwrap_or_default();
        if boot_guard::is_healthy_session(outcome.is_ok(), uptime) {
            boot_guard::record_healthy(&mut guard_state);
            if let Some(path) = guard_path.as_deref() {
                boot_guard::clear(path);
            }
        } else if let Err(err) = &outcome {
            let tripped = boot_guard::record_failure(
                &mut guard_state,
                boot_guard::now_epoch(),
                &err.to_string(),
            );
            if let Some(path) = guard_path.as_deref() {
                if let Err(save_err) = boot_guard::save(path, &guard_state) {
                    eprintln!(
                        "aurora-sway: could not persist boot guard state {}: {save_err}",
                        path.display()
                    );
                }
            }
            if tripped {
                eprintln!(
                    "{}",
                    boot_guard::fallback_message(
                        guard_state.consecutive_failures,
                        &guard_state.last_error,
                        guard_path.as_deref(),
                    )
                );
            }
        }
    }
    outcome
}

async fn run_once(
    settings: Settings,
    retryable: &mut bool,
    started_at: &mut Option<Instant>,
) -> Result<()> {
    *retryable = false;
    *started_at = None;
    let exe = env::current_exe()?;
    let root = exe.parent().ok_or("missing application directory")?;
    let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").ok_or("no runtime directory")?);
    let session = Runtime::create(&runtime)?;
    let socket = UnixDatagram::bind(session.0.join("ready"))?;
    let config = session.0.join("config");
    fs::write(&config, settings.config())?;
    let mut term = signal(SignalKind::terminate())?;
    let mut intr = signal(SignalKind::interrupt())?;
    let mut hup = signal(SignalKind::hangup())?;
    let dir = root.join(if settings.lab.is_some() {
        "libexec/sway-rotation"
    } else {
        "libexec/sway"
    });
    let mut cmd = Command::new(dir.join("sway"));
    cmd.arg("-c")
        .arg(config)
        .current_dir(root)
        .env(EXE, &exe)
        .env(HANDSHAKE, session.0.join("ready"))
        .env("XDG_SESSION_TYPE", "wayland")
        .env("DISABLE_LSFG_SGSR", "1")
        .env("WLR_RENDERER", if settings.vulkan { "vulkan" } else { "gles2" })
        .env_remove("WLR_ODIN_SCANOUT_ROTATION")
        .env_remove("WLR_ODIN_TRACE_FLIPS")
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("LD_PRELOAD")
        .env_remove("WLR_DRM_DEVICES")
        .env_remove("WLR_RENDER_DRM_DEVICE")
        .env_remove("WLR_BACKENDS")
        .env_remove(COMPOSITOR_ENV)
        .env_remove(MENU_CONTROLLER_ENV);
    apply_placeholder_deferral(&mut cmd, settings.headless, env::var_os(DEFER_PLACEHOLDER).as_deref());
    if settings.headless {
        cmd.env("WLR_BACKENDS", "headless")
            .env("WLR_HEADLESS_OUTPUTS", "1")
            .env("WLR_RENDER_DRM_DEVICE", "/dev/dri/renderD128")
            .env("WLR_XWAYLAND", "/nonexistent");
    }
    if let Some(enabled) = settings.lab {
        if !dir.join("libwlroots-0.20.so").is_file() {
            return Err("rotation experiment requires matching wlroots".into());
        }
        cmd.env("LD_LIBRARY_PATH", &dir);
        if enabled {
            cmd.env("WLR_ODIN_SCANOUT_ROTATION", "1");
        }
    }
    let mut sway = spawn(&mut cmd).inspect_err(|_| *retryable = true)?;
    let mut started = false;
    let pid = sway.id().ok_or("missing compositor pid")?;
    let result = async {
        let displays = tokio::select! {
            v = timeout(Duration::from_secs(15), Displays::receive(&socket, &runtime, settings.headless, pid)) => v??,
            v = sway.wait() => return Err(format!("Sway exited during startup: {}", v?).into()),
            _ = term.recv() => return Ok(()),
            _ = intr.recv() => return Ok(()),
            _ = hup.recv() => return Ok(()),
        };
        let events = timeout(Duration::from_secs(3), ipc::Events::connect(&displays.ipc, pid)).await??;
        let mut client = Command::new(root.join("launch-aurora"));
        client
            .current_dir(root)
            .env("XDG_SESSION_TYPE", "wayland")
            .env("XDG_CURRENT_DESKTOP", "sway")
            .env(COMPOSITOR_ENV, if settings.vulkan { "sway-vk" } else { "sway" })
            .env("AURORA_WAYLAND_SESSION", if settings.headless { "probe" } else { "drm" })
            .env("AURORA_SWAY_PID", pid.to_string())
            .env("AURORA_SWAY_RENDERER", if settings.vulkan { "vulkan" } else { "gles2" })
            .env("SWAYSOCK", displays.ipc)
            .env("WAYLAND_DISPLAY", displays.wayland)
            .env_remove("WLR_ODIN_SCANOUT_ROTATION")
            .env_remove("WLR_ODIN_TRACE_FLIPS")
            .env_remove(DEFER_PLACEHOLDER)
            .env_remove(PARK_SPLIT)
            .env_remove("DISPLAY")
            .env_remove("GAMESCOPE_WAYLAND_DISPLAY")
            .env_remove("GAMESCOPE_LIMITER_FILE")
            .env_remove("GAMESCOPE_MODE_SAVE_FILE")
            .env_remove("GAMESCOPE_PATCHED_EDID_FILE")
            .env_remove("GAMESCOPE_DISABLE_ASYNC_FLIPS")
            .env_remove("GAMESCOPE_FORCE_VULKAN_REALTIME")
            .env_remove("GAMESCOPE_FALLBACK_APPID")
            .env_remove("GAMESCOPE_NV12_COLORSPACE")
            .env_remove("STEAM_MULTIPLE_XWAYLANDS")
            .env_remove("STEAM_USE_MANGOAPP")
            .env_remove("STEAM_MANGOAPP_PRESETS_SUPPORTED")
            .env_remove("STEAM_MANGOAPP_HORIZONTAL_SUPPORTED")
            .env_remove("STEAM_GAMESCOPE_COLOR_MANAGED")
            .env_remove("STEAM_GAMESCOPE_HDR_SUPPORTED")
            .env_remove("STEAM_GAMESCOPE_VRR_SUPPORTED")
            .env_remove("STEAM_GAMESCOPE_DYNAMIC_FPSLIMITER")
            .env_remove("STEAM_GAMESCOPE_FANCY_SCALING_SUPPORT")
            .env_remove("STEAM_GAMESCOPE_NIS_SUPPORTED")
            .env_remove("STEAM_GAMESCOPE_HAS_TEARING_SUPPORT")
            .env_remove("STEAM_GAMESCOPE_TEARING_SUPPORTED")
            .env_remove("STEAM_GAMESCOPE_VIRTUAL_WHITE")
            .env_remove("MANGOHUD_CONFIGFILE")
            .env_remove("RADV_FORCE_VRS_CONFIG_FILE")
            .env_remove("QT_IM_MODULE")
            .env_remove("GTK_IM_MODULE");
        apply_menu_controller(&mut client, settings.headless, env::var_os(MENU_CONTROLLER_ENV).as_deref());
        apply_display_scale_handoff(&mut client, settings.headless, env::var_os(DISPLAY_PPI_ENV).as_deref());
        if let Some(x11) = displays.x11 {
            client.env("DISPLAY", x11);
        }
        started = true;
        let mut app = spawn(&mut client)?;
        let app_pid = app.id().ok_or("no Aurora pid")?;
        *started_at = Some(Instant::now());
        eprintln!("aurora-sway: display ownership verified");
        let outcome = tokio::select! {
            v = app.wait() => finished("Aurora", v?),
            v = sway.wait() => Err(format!("Sway ended before Aurora: {}", v?).into()),
            _ = events.follow(app_pid, settings.headless) => unreachable!(),
            _ = term.recv() => Ok(()),
            _ = intr.recv() => Ok(()),
            _ = hup.recv() => Ok(()),
        };
        stop(&mut app).await?;
        outcome
    }
    .await;
    stop(&mut sway).await?;
    *retryable = !started;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_accept_explicit_session_modes_and_known_parameters() {
        for bad in [
            vec![],
            vec!["--vulkan"],
            vec!["--virtual", "--drm"],
            vec!["--drm", "--lab-on", "--lab-off"],
            vec!["--drm", "--stock", "--lab-on"],
            vec!["--drm", "--lab-off", "--stock"],
            vec!["--virtual", "; exec anything"],
        ] {
            assert!(Settings::parse(&bad).is_err());
        }
        let opts = Settings::parse(&["--virtual"]).unwrap();
        assert_eq!(opts.lab, None);
        assert!(!opts.vulkan);
        assert!(opts.config().contains("xwayland disable\n"));
        assert!(opts.config().contains("HEADLESS-1 mode 1080x1920@120Hz transform 90 scale 1\n"));
        let opts = Settings::parse(&["--drm", "--vulkan", "--reverse", "--60hz", "--lab-off"]).unwrap();
        assert_eq!(opts.lab, Some(false));
        assert!(opts.config().contains("DSI-1 mode 1080x1920@60Hz transform 270 scale 1\n"));
        assert!(opts.vulkan);
        assert!(!opts.config().contains("include "));
    }

    #[test]
    fn limit_handshake_to_local_sockets_and_isolate_x11() {
        let runtime = Path::new("/test");
        let valid = br#"["/test/sway.sock","wayland-1",":0"]"#;
        assert!(Displays::parse(valid, runtime, false).is_ok());
        assert!(Displays::parse(valid, runtime, true).is_err());
        assert!(Displays::parse(br#"["/test/sway.sock","wayland-0",null]"#, runtime, true).is_ok());
        for bad in ["/other/foo", "../test/evil", "/test/dir/evil"] {
            let msg = serde_json::to_vec(&(bad, "wayland-1", ":0")).unwrap();
            assert!(Displays::parse(&msg, runtime, false).is_err());
        }
        for bad in ["wayland-", "wayland-1/other", "../wayland-1", "/test/wayland-0"] {
            let msg = serde_json::to_vec(&("/test/sock", bad, ":1")).unwrap();
            assert!(Displays::parse(&msg, runtime, false).is_err());
        }
        assert!(Displays::parse(br#"["/test/s","wayland-0","host:1"]"#, runtime, false).is_err());
    }

    #[test]
    fn drm_enables_placeholder_deferral_unless_explicitly_zero() {
        assert_eq!(defer_placeholder_env(false, None), Some("1"));
        assert_eq!(defer_placeholder_env(false, Some(OsStr::new("1"))), Some("1"));
        assert_eq!(defer_placeholder_env(false, Some(OsStr::new(""))), Some("1"));
        assert_eq!(defer_placeholder_env(false, Some(OsStr::new("yes"))), Some("1"));
        assert_eq!(defer_placeholder_env(false, Some(OsStr::new("0"))), None);

        assert_eq!(defer_placeholder_env(true, None), None);
        assert_eq!(defer_placeholder_env(true, Some(OsStr::new("0"))), None);
        assert_eq!(defer_placeholder_env(true, Some(OsStr::new(""))), None);
        assert_eq!(defer_placeholder_env(true, Some(OsStr::new("yes"))), None);
        assert_eq!(defer_placeholder_env(true, Some(OsStr::new("1"))), Some("1"));

        let env_entry = |headless, value| {
            let mut cmd = Command::new("sway");
            apply_placeholder_deferral(&mut cmd, headless, value);
            cmd.as_std()
                .get_envs()
                .find(|(k, _)| *k == OsStr::new(DEFER_PLACEHOLDER))
                .map(|(_, v)| v.map(OsStr::to_os_string))
        };
        assert_eq!(env_entry(false, None), Some(Some(OsStr::new("1").to_os_string())));
        assert_eq!(env_entry(false, Some(OsStr::new("0"))), Some(None));
        assert_eq!(env_entry(true, None), Some(None));
        assert_eq!(env_entry(true, Some(OsStr::new("1"))), Some(Some(OsStr::new("1").to_os_string())));
    }

    #[test]
    fn prelaunch_kms_probe_runs_only_for_drm_sessions() {
        for args in [vec!["--virtual"], vec!["--virtual", "--vulkan"]] {
            let s = Settings::parse(&args).unwrap();
            check_prelaunch_kms(s, |_| panic!("KMS probe must not run in headless mode"));
        }
        for (args, expected_patched) in [
            (vec!["--drm"], false),
            (vec!["--drm", "--stock"], false),
            (vec!["--drm", "--lab-on"], true),
            (vec!["--drm", "--lab-off"], true),
        ] {
            let s = Settings::parse(&args).unwrap();
            let mut observed = None;
            check_prelaunch_kms(s, |patched| observed = Some(patched));
            assert_eq!(observed, Some(expected_patched), "{args:?}");
        }
    }

    #[test]
    fn drm_enables_menu_controller_unless_explicitly_zero() {
        let env_entry = |headless, value| {
            let mut cmd = Command::new("launch-aurora");
            apply_menu_controller(&mut cmd, headless, value);
            cmd.as_std()
                .get_envs()
                .find(|(k, _)| *k == OsStr::new(MENU_CONTROLLER_ENV))
                .map(|(_, v)| v.map(OsStr::to_os_string))
        };
        assert_eq!(env_entry(false, None), Some(Some(OsStr::new("1").to_os_string())));
        assert_eq!(env_entry(false, Some(OsStr::new("1"))), Some(Some(OsStr::new("1").to_os_string())));
        assert_eq!(env_entry(false, Some(OsStr::new("0"))), Some(None));
        // Virtual probes must always strip AURORA_MENU_CONTROLLER even if inherited.
        assert_eq!(env_entry(true, None), Some(None));
        assert_eq!(env_entry(true, Some(OsStr::new("1"))), Some(None));
    }

    #[test]
    fn generated_sway_configs_never_toggle_dpms_or_output_power() {
        for args in [
            vec!["--virtual"],
            vec!["--virtual", "--vulkan"],
            vec!["--drm"],
            vec!["--drm", "--stock"],
            vec!["--drm", "--vulkan", "--reverse", "--60hz", "--lab-off"],
            vec!["--drm", "--vulkan", "--lab-on"],
        ] {
            let cfg = Settings::parse(&args).unwrap().config();
            assert!(!command_toggles_dpms(&cfg), "unexpected DPMS/power rule in {args:?}: {cfg}");
        }
    }

    #[test]
    fn drm_config_strips_xwayland_borders_without_forcing_placeholder_fullscreen() {
        let drm = Settings::parse(&["--drm"]).unwrap().config();
        assert!(drm.contains("for_window [shell=\"xwayland\"] border none\n"));
        assert!(!drm.contains("for_window [shell=\"xwayland\"] fullscreen"));

        let headless = Settings::parse(&["--virtual"]).unwrap().config();
        assert!(!headless.contains("for_window [shell=\"xwayland\"] border none"));
    }

    #[test]
    fn sway_config_hides_cursor_promptly_for_direct_scanout_recovery() {
        for args in [vec!["--drm"], vec!["--drm", "--vulkan", "--lab-on"], vec!["--virtual"]] {
            let cfg = Settings::parse(&args).unwrap().config();
            assert!(cfg.contains("seat * hide_cursor 150\n"), "{cfg}");
            assert!(cfg.contains("seat * hide_cursor when-typing enable\n"), "{cfg}");
            assert!(!command_toggles_dpms(&cfg));
        }
    }

    #[test]
    fn generated_sway_configs_bind_f12_for_aurora_screenshot() {
        for args in [vec!["--drm"], vec!["--virtual"]] {
            let cfg = Settings::parse(&args).unwrap().config();
            assert!(cfg.contains("bindsym --no-repeat F12 nop aurora-screenshot\n"), "{cfg}");
        }
    }

    #[test]
    fn generated_sway_configs_bind_mod4_overlay_chords() {
        for args in [vec!["--drm"], vec!["--virtual"]] {
            let cfg = Settings::parse(&args).unwrap().config();
            assert!(cfg.contains("bindsym --no-repeat Mod4+1 nop aurora-guide\n"), "{cfg}");
            assert!(cfg.contains("bindsym --no-repeat Mod4+2 nop aurora-qam\n"), "{cfg}");
            assert!(cfg.contains("bindsym --no-repeat Mod4+x nop aurora-osk\n"), "{cfg}");
            assert!(!command_toggles_dpms(&cfg), "{cfg}");
        }
    }

    #[test]
    fn zero_delay_restore_skips_150ms_wait_when_game_scope_has_exited() {
        assert_eq!(restore_delay_for_scope(Some(false), true), Duration::ZERO);
        assert_eq!(restore_delay_for_scope(Some(false), false), Duration::ZERO);
        assert_eq!(restore_delay_for_scope(None, false), Duration::ZERO);
        assert_eq!(restore_delay_for_scope(Some(true), false), Duration::ZERO);
        assert_eq!(restore_delay_for_scope(Some(true), true), FALLBACK_RESTORE_DELAY);
        assert_eq!(restore_delay_for_scope(None, true), FALLBACK_RESTORE_DELAY);
    }

    #[test]
    fn drm_hands_off_odin3_150_percent_dpi_while_sway_keeps_physical_scale_1() {
        let cfg = Settings::parse(&["--drm"]).unwrap().config();
        assert!(cfg.contains("DSI-1 mode 1080x1920@120Hz transform 90 scale 1\n"));
        assert!(!command_toggles_dpms(&cfg));

        let env_entry = |headless, value| {
            let mut cmd = Command::new("launch-aurora");
            apply_display_scale_handoff(&mut cmd, headless, value);
            cmd.as_std()
                .get_envs()
                .find(|(k, _)| *k == OsStr::new(DISPLAY_PPI_ENV))
                .map(|(_, v)| v.map(OsStr::to_os_string))
        };
        assert_eq!(env_entry(false, None), Some(Some(OsStr::new("367").to_os_string())));
        assert_eq!(env_entry(false, Some(OsStr::new(""))), Some(Some(OsStr::new("367").to_os_string())));
        assert_eq!(env_entry(false, Some(OsStr::new("300"))), Some(Some(OsStr::new("300").to_os_string())));
        assert_eq!(env_entry(true, None), Some(None));
        assert_eq!(env_entry(true, Some(OsStr::new("367"))), Some(None));
    }
}
