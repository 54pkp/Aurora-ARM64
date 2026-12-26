//! A dedicated Sway session. The supervisor owns both children and sleeps in
//! epoll between lifecycle events. The dedicated DRM handoff also makes one
//! identity-scoped Gamescope scan and a bounded current-boot kernel observation.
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
use std::time::{Duration, Instant, SystemTime};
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

// The overlay consumes the same fixed payload as the authenticated sender.
pub(crate) const REPAINT_TICK_PAYLOAD: &str = ipc::REPAINT_TICK_PAYLOAD;
const MIN_REPAINT_TICK_INTERVAL: Duration = Duration::from_millis(500);

/// One budget per supervised session, not per IPC connection. An acknowledged
/// tick is a wake receipt, not evidence that the panel presented a frame.
#[derive(Default)]
struct RepaintTickBudget {
    last_attempt: Option<Instant>,
    attempts: u64,
    acknowledged: u64,
    failed: u64,
    throttled: u64,
    failure_streak: u8,
}

impl RepaintTickBudget {
    fn interval(&self) -> Duration {
        MIN_REPAINT_TICK_INTERVAL * (1_u32 << self.failure_streak.min(3))
    }

    fn begin(&mut self, now: Instant) -> bool {
        if self.last_attempt.is_some_and(|last| now.saturating_duration_since(last) < self.interval()) {
            self.throttled = self.throttled.saturating_add(1);
            return false;
        }
        self.last_attempt = Some(now);
        self.attempts = self.attempts.saturating_add(1);
        true
    }

    fn finish(&mut self, acknowledged: bool) {
        if acknowledged {
            self.acknowledged = self.acknowledged.saturating_add(1);
            self.failure_streak = 0;
        } else {
            self.failed = self.failed.saturating_add(1);
            self.failure_streak = self.failure_streak.saturating_add(1);
        }
    }

    fn log(&self, outcome: &str) {
        eprintln!("aurora-sway: repaint tick {outcome} (attempts={}, acknowledged={}, failed={}, throttled={}, min_interval_ms={})",
            self.attempts, self.acknowledged, self.failed, self.throttled, self.interval().as_millis());
    }
}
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
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) const FALLBACK_RESTORE_DELAY: Duration = Duration::from_millis(150);

/// Skip the 150 ms `RESTORE_DELAY` when the launched game scope has already
/// exited cleanly (`scope_populated == Some(false)` or `!scope_open`),
/// making return to Aurora Home instant.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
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
            match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(supervise(settings))?
            {
                SessionExit::Finished => Ok(()),
                // The supervisor has already cleaned up its children.
                // Only this explicit guard decision requests a desktop handoff.
                SessionExit::DesktopFallback => std::process::exit(boot_guard::DESKTOP_FALLBACK_EXIT),
            }
        })()),
        "--odin-display-plan" => Some(plan::report(&args[1..])),
        "--odin-ab-report" => Some(ab_report::cli(&args[1..])),
        "--odin-scanout-diag" => Some((|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(scanout_diag_cli(&args[1..]))
        })()),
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
        let (xwayland, panel, game_border_rules) = if self.headless {
            ("disable", "HEADLESS-1", "")
        } else {
            // Strip Sway titlebars/borders from identified Wine/Proton windows
            // without forcing fullscreen on 1x1 placeholders (D04) or
            // multi-window launchers.
            // Match late game identities and floating transitions without changing
            // window placement, focus or fullscreen state. Sway 1.12 has no
            // fullscreen criterion: arrange_fullscreen already omits server
            // decorations for all fullscreen views, including xdg-shell.
            // A Wine client-side frame must instead be handled at launch.
            ("enable", "DSI-1", concat!(
                "for_window [shell=\"xwayland\"] border none\n",
                "for_window [shell=\"xwayland\" floating] border none\n",
                "for_window [shell=\"xwayland\" window_type=\"normal\"] border none\n",
                "for_window [class=\"^steam_app_\"] border none\n",
                "for_window [app_id=\"^steam_app_\"] border none\n",
                "for_window [class=\"(?i)\\.exe$\"] border none\n",
                "for_window [app_id=\"(?i)\\.exe$\"] border none\n",
            ))
        };
        let desktop_intent = if self.headless { "" } else {
            "bindsym --no-repeat Mod4+Shift+d exec exec \"$AURORA_SESSION_LAUNCHER\" --switch-to-desktop\n"
        };
        // Clockwise Sway angles. Keep 1:1 pixels; do not enable fractional scaling.
        // Leave the physical power key entirely to armada-powerbuttond/event0.
        // odin_resume observes logind; a second compositor binding could double-suspend.
        // Never emit DPMS or output power commands (Qualcomm SM8750 DSI wedges with -110).
        let cfg = format!(
            "xwayland {xwayland}\n\
                 swaybg_command -\n\
                 default_border none\n\
                 default_floating_border none\n\
                 workspace_layout stacking\n\
                 focus_follows_mouse no\n\
                 focus_on_window_activation focus\n\
                 popup_during_fullscreen smart\n\
                 for_window [tiling] fullscreen enable\n\
                 {game_border_rules}\
                 seat * hide_cursor 150\n\
                 seat * hide_cursor when-typing enable\n\
                 bindsym --locked XF86AudioRaiseVolume nop aurora-vol-up\n\
                 bindsym --locked XF86AudioLowerVolume nop aurora-vol-down\n\
                 bindsym --locked XF86AudioMute nop aurora-vol-mute\n\
                 bindsym --locked XF86MonBrightnessUp nop aurora-bright-up\n\
                 bindsym --locked XF86MonBrightnessDown nop aurora-bright-down\n\
                 bindsym --no-repeat F12 nop aurora-screenshot\n\
                 bindsym --no-repeat Mod4+1 nop aurora-guide\n\
                 bindsym --no-repeat Mod4+2 nop aurora-qam\n\
                 bindsym --no-repeat Mod4+x nop aurora-osk\n\
                 {desktop_intent}\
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

    async fn receive(socket: &UnixDatagram, dir: &Path, headless: bool, pid: u32) -> Result<(Self, UnixStream)> {
        let mut bytes = [0u8; 1024];
        let len = socket.recv(&mut bytes).await?;
        let names = Self::parse(&bytes[..len], dir, headless)?;
        // Keep the actual verified IPC descriptor for the startup GET_OUTPUTS;
        // do not reopen the path after its peer has been checked.
        let ipc = UnixStream::connect(&names.ipc).await?;
        let wayland = UnixStream::connect(dir.join(&names.wayland)).await?;
        for stream in [&ipc, &wayland] {
            let peer = stream.peer_cred()?;
            // SAFETY: geteuid has no preconditions.
            if peer.pid() != Some(pid as i32) || peer.uid() != unsafe { libc::geteuid() } {
                return Err("display socket belongs to another process".into());
            }
        }
        Ok((names, ipc))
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
        match timeout(Duration::from_secs(6), child.wait()).await {
            Ok(result) => {
                result?;
            }
            Err(_) => child.kill().await?,
        }
    }
    Ok(())
}

fn retry_early_viewport(headless: bool, status: Option<i32>, age: Duration) -> bool {
    !headless && status == Some(crate::odin_session::VIEWPORT_NOT_READY_EXIT)
        && age <= Duration::from_secs(15)
}

fn finished(name: &str, status: ExitStatus) -> Result<()> {
    if !status.success() {
        return Err(format!("{name} ended with {status}").into());
    }
    Ok(())
}

fn check_prelaunch_kms<T>(settings: Settings, probe: impl FnOnce(bool) -> T) -> Option<T> {
    (!settings.headless).then(|| probe(settings.lab.is_some()))
}

const STARTUP_RETRY_BACKOFFS: [Duration; 4] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_millis(1000),
    Duration::from_millis(1500),
];

async fn wait_for_lit_output<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    budget: Duration,
) -> Result<String> {
    // A valid SWAYSOCK can appear while seatd is still handing over the
    // panel. Retry read-only GET_OUTPUTS during this short settle window.
    timeout(budget, async {
        let mut previous = None;
        loop {
            let outputs = ipc::outputs(stream).await?;
            let observed = crate::odin_session::lit_drm_output(&outputs);
            if let Some(name) = observed && previous.as_deref() == Some(name) {
                return Ok(name.to_owned());
            }
            // A one-sample blink or an external-to-panel handoff is not ready.
            previous = observed.map(str::to_owned);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .map_err(|_| "Sway has no active, powered output with a current mode (startup timeout)")?
}

async fn sleep_abortable_on_signal(delay: Duration) -> bool {
    let (Ok(mut term), Ok(mut intr), Ok(mut hup)) = (
        signal(SignalKind::terminate()), signal(SignalKind::interrupt()), signal(SignalKind::hangup()),
    ) else {
        return false;
    };
    tokio::select! {
        biased;
        _ = term.recv() => false,
        _ = intr.recv() => false,
        _ = hup.recv() => false,
        _ = tokio::time::sleep(delay) => true,
    }
}

/// Retry a retryable DRM startup failure (e.g. transient `seatd`/DRM master
/// handoff race on immediate SDDM re-login) up to `backoffs.len()` times with
/// bounded backoff before falling back once to stock Sway when `plan != request`.
///
/// Never retries when `request.headless` is true or when `retryable == false`.
/// Aborts immediately if a termination signal interrupts the backoff sleep.
async fn supervise_plan_retry_sequence<RunFn, RunFut, SleepFn, SleepFut>(
    request: Settings,
    plan: Settings,
    backoffs: &[Duration],
    mut run_attempt: RunFn,
    mut sleep_or_signal: SleepFn,
) -> (Result<()>, Option<Instant>)
where
    RunFn: FnMut(Settings) -> RunFut,
    RunFut: std::future::Future<Output = (Result<()>, bool, Option<Instant>)>,
    SleepFn: FnMut(Duration) -> SleepFut,
    SleepFut: std::future::Future<Output = bool>,
{
    let (mut outcome, mut retryable, mut started_at) = run_attempt(plan).await;
    if outcome.is_err() && !request.headless && retryable {
        for (idx, &delay) in backoffs.iter().enumerate() {
            eprintln!(
                "aurora-sway: transient startup failure; retrying planned session ({}/{}) after {}ms",
                idx + 1,
                backoffs.len(),
                delay.as_millis()
            );
            if !sleep_or_signal(delay).await {
                return (Ok(()), None);
            }
            let (next_outcome, next_retryable, next_started) = run_attempt(plan).await;
            outcome = next_outcome;
            retryable = next_retryable;
            started_at = next_started;
            if outcome.is_ok() || !retryable {
                break;
            }
        }
    }
    if outcome.is_err() && request != plan && retryable {
        // No client was launched. The previous child has exited or could
        // not be spawned. Never replace an active session or restart a game.
        eprintln!("aurora-sway: private display startup failed, trying stock Sway once");
        let (fallback_outcome, _fallback_retryable, fallback_started) = run_attempt(request).await;
        outcome = fallback_outcome;
        started_at = fallback_started;
    }
    (outcome, started_at)
}

enum SessionExit {
    Finished,
    DesktopFallback,
}

async fn supervise(request: Settings) -> Result<SessionExit> {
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
                return Ok(SessionExit::DesktopFallback);
            }
        }
    }
    let (outcome, started_at) = supervise_plan_retry_sequence(
        request,
        plan,
        &STARTUP_RETRY_BACKOFFS,
        |settings| async move {
            let mut retryable = false;
            let mut started_at = None;
            let outcome = run_once(settings, &mut retryable, &mut started_at).await;
            (outcome, retryable, started_at)
        },
        sleep_abortable_on_signal,
    )
    .await;
    if !request.headless && finish_boot_guard(&mut guard_state, guard_path.as_deref(), &outcome, started_at) {
        return Ok(SessionExit::DesktopFallback);
    }
    outcome.map(|()| SessionExit::Finished)
}

fn finish_boot_guard(
    guard_state: &mut boot_guard::BootGuardState,
    guard_path: Option<&Path>,
    outcome: &Result<()>,
    started_at: Option<Instant>,
) -> bool {
    // A signal during backoff returns Ok without a running session. Leave history intact.
    if started_at.is_some_and(|t| boot_guard::is_healthy_session(outcome.is_ok(), t.elapsed())) {
        boot_guard::record_healthy(guard_state);
        if let Some(path) = guard_path {
            boot_guard::clear(path);
        }
    } else if let Err(err) = outcome {
        let tripped = boot_guard::record_failure(
            guard_state,
            boot_guard::now_epoch(),
            &err.to_string(),
        );
        if let Some(path) = guard_path {
            if let Err(save_err) = boot_guard::save(path, guard_state) {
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
                    guard_path,
                )
            );
        }
        return tripped;
    }
    false
}

async fn run_once(
    settings: Settings,
    retryable: &mut bool,
    started_at: &mut Option<Instant>,
) -> Result<()> {
    let mut reload = false;
    let first = run_drm_attempt(settings, retryable, started_at, true, &mut reload).await;
    if first.is_err() || !reload { return first; }
    // The guard reservation was persisted before the old Sway was stopped.
    // Never turn a failed recovery into another generic startup retry/fallback.
    let result = run_drm_attempt(settings, retryable, started_at, false, &mut reload).await;
    *retryable = false;
    result
}

// Keep the journal cursor and monotonic healing window tied to this exact
// launch attempt. In particular, capture both before the child can modeset.
fn spawn_with_launch_stamp<T>(spawn_child: impl FnOnce() -> io::Result<T>)
    -> io::Result<(T, SystemTime, Instant)> {
    let launch_since = SystemTime::now();
    let launch_at = Instant::now();
    let child = spawn_child()?;
    Ok((child, launch_since, launch_at))
}

async fn run_drm_attempt(
    settings: Settings, retryable: &mut bool, started_at: &mut Option<Instant>,
    allow_self_heal: bool, reload: &mut bool,
) -> Result<()> {
    *reload = false;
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
    let stopped_gamescope = if !settings.headless {
        // Settings::read already rejected occupied seats. This can only target
        // the validated login's own Gamescope, never a compositor in another seat.
        tokio::select! {
            biased;
            _ = term.recv() => return Ok(()),
            _ = intr.recv() => return Ok(()),
            _ = hup.recv() => return Ok(()),
            stopped = drm_probe::stop_own_gamescope(settings.headless) => stopped,
        }
    } else { false };
    let stale_kms = if let Some(probe) = check_prelaunch_kms(settings, |_| {
        let caps = if settings.stock { drm_probe::WlrootsResetCaps::Stock }
                   else { drm_probe::detect_wlroots_caps(&dir.join("libwlroots-0.20.so")) };
        drm_probe::wait_for_panel_ready(caps)
    }) {
        let report = tokio::select! {
            biased;
            _ = term.recv() => return Ok(()),
            _ = intr.recv() => return Ok(()),
            _ = hup.recv() => return Ok(()),
            report = probe => report,
        };
        if !report.panel_modes_ready || report.has_stale_kms() {
            eprintln!("aurora-sway: advisory prelaunch DRM state {report:?}; verifying actual outputs after Sway startup");
        }
        report.has_stale_kms()
    } else { false };
    let mut cmd = Command::new(dir.join("sway"));
    cmd.arg("-c")
        .arg(config)
        .current_dir(root)
        .env(EXE, &exe)
        .env("AURORA_SESSION_LAUNCHER", root.join("launch-aurora"))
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
    let (mut sway, launch_since, launch_at) = spawn_with_launch_stamp(|| spawn(&mut cmd))
        .inspect_err(|_| *retryable = true)?;
    let mut started = false;
    let mut suppress_retries = false;
    let pid = sway.id().ok_or("missing compositor pid")?;
    let result = async {
        let (displays, mut probe_ipc) = tokio::select! {
            v = timeout(Duration::from_secs(15), Displays::receive(&socket, &runtime, settings.headless, pid)) => v??,
            v = sway.wait() => return Err(format!("Sway exited during startup: {}", v?).into()),
            _ = term.recv() => return Ok(()),
            _ = intr.recv() => return Ok(()),
            _ = hup.recv() => return Ok(()),
        };
        if !settings.headless {
            let output = tokio::select! {
                biased;
                _ = term.recv() => return Ok(()),
                _ = intr.recv() => return Ok(()),
                _ = hup.recv() => return Ok(()),
                v = sway.wait() => return Err(format!("Sway exited waiting for panel: {}", v?).into()),
                v = wait_for_lit_output(&mut probe_ipc, Duration::from_millis(2500)) => v?,
            };
            eprintln!("aurora-sway: startup output {output} is active, powered and mode-set");
            // Observe before starting the client: a self-heal must never tear
            // down an active game. Missing/denied journal access is advisory.
            let observation = tokio::select! {
                biased;
                _ = term.recv() => return Ok(()),
                _ = intr.recv() => return Ok(()),
                _ = hup.recv() => return Ok(()),
                v = sway.wait() => return Err(format!("Sway ended during hot-switch watch: {}", v?).into()),
                event = drm_probe::watch_hot_switch_dpu_fault(launch_since, launch_at, stopped_gamescope, stale_kms) => event,
            };
            if let Some((fault, elapsed)) = observation {
                suppress_retries = true;
                if !allow_self_heal {
                    return Err(format!("DPU {fault:?} after self-heal; no second reload, deferring to boot guard").into());
                }
                match drm_probe::reserve_dpu_self_heal(fault, elapsed)? {
                    drm_probe::HealDecision::TriggerOnce => {
                        eprintln!("aurora-sway: DPU {fault:?}; persisted single self-heal, gracefully reloading Sway");
                        *reload = true;
                        return Ok(());
                    }
                    drm_probe::HealDecision::RateLimited { remaining_secs } => {
                        return Err(format!("DPU {fault:?}: self-heal rate limited for {remaining_secs}s; deferring to boot guard").into());
                    }
                    drm_probe::HealDecision::OutsideWindow | drm_probe::HealDecision::NoFault => {
                        suppress_retries = false;
                    }
                }
            }
        }
        drop(probe_ipc);
        let events = tokio::select! {
            biased;
            _ = term.recv() => return Ok(()),
            _ = intr.recv() => return Ok(()),
            _ = hup.recv() => return Ok(()),
            v = sway.wait() => return Err(format!("Sway exited connecting event socket: {}", v?).into()),
            v = timeout(Duration::from_secs(3), ipc::Events::connect_for_launch(&displays.ipc, pid)) => v??,
        };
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
        let mut app = spawn(&mut client).inspect_err(|err| {
            // Retry temporary resource pressure only while no GUI/controller
            // worker has been created. Permission and missing bundle fail once.
            started = !matches!(err.kind(), io::ErrorKind::WouldBlock
                | io::ErrorKind::Interrupted | io::ErrorKind::OutOfMemory);
        })?;
        started = true;
        let app_pid = app.id().ok_or("no Aurora pid")?;
        let launched = Instant::now();
        *started_at = Some(launched);
        eprintln!("aurora-sway: display ownership verified");
        // Reset consecutive failures while this verified session is still healthy,
        // not just when it eventually exits. Never touch persistent state in a probe.
        let clear_after_uptime = async {
            if !settings.headless {
                tokio::time::sleep(Duration::from_secs(boot_guard::MIN_HEALTHY_UPTIME_SECS)).await;
                if let Some(path) = boot_guard::state_path() {
                    boot_guard::clear(&path);
                }
            }
            std::future::pending::<()>().await
        };
        let outcome = tokio::select! {
            _ = clear_after_uptime => unreachable!(),
            v = app.wait() => {
                let status = v?;
                if retry_early_viewport(settings.headless, status.code(), launched.elapsed()) {
                    // The child explicitly exited before acquiring any input or
                    // game resource. Both children are reaped before a retry.
                    started = false;
                    *started_at = None;
                }
                finished("Aurora", status)
            },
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
    *retryable = !started && !suppress_retries;
    result
}

// An exit notification can race the last unmap and the normal restore-home
// event. Do not move workspaces or touch a foreign view: this narrow fallback
// only accepts the singleton native Home on Sway's currently selected workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SoleHome {
    view: focus::View,
    output: u64,
    workspace: u64,
    stacked_parent: Option<u64>,
    focused: bool,
    fullscreen: u64,
}

impl SoleHome {
    fn shown(self) -> bool { self.focused && self.fullscreen == 1 }

    fn same_target(self, other: Self) -> bool {
        self.view == other.view && self.output == other.output
            && self.workspace == other.workspace && self.stacked_parent == other.stacked_parent
    }
}

fn sole_active_home(root: &serde_json::Value, owner: u32) -> Option<SoleHome> {
    selected_home(root, owner, None)
}

fn selected_home(root: &serde_json::Value, owner: u32, seat_focus: Option<u64>) -> Option<SoleHome> {
    let mut ws = root;
    let mut path = [0; 2];
    for (i, kind) in ["root", "output"].into_iter().enumerate() {
        if ws["type"] != kind { return None; }
        let selected = ws["focus"].as_array()?.first()?.as_u64()?;
        let mut matches = ws["nodes"].as_array()?.iter().filter(|c| c["id"].as_u64() == Some(selected));
        ws = matches.next()?;
        if matches.next().is_some() { return None; }
        path[i] = selected;
    }
    if !std::ptr::eq(ws, ipc::active_workspace_one(root)?)
        || ws["type"] != "workspace" || ws["name"] != "1" || !ws["floating_nodes"].as_array()?.is_empty()
    {
        return None;
    }
    let [node] = ws["nodes"].as_array()?.as_slice() else { return None };
    let node_id = node["id"].as_u64()?;
    let [selected] = ws["focus"].as_array()?.as_slice() else { return None };
    if selected.as_u64() != Some(node_id) { return None; }
    // Sway can keep a singleton stacked container after the last game
    // unmaps. This container is not a window. Only the observed single
    // identity-less, non-floating stack on the selected focus chain may be
    // unwrapped; never search a subtree for a convenient native window.
    let (home, stacked_parent) = if node["pid"].is_null() {
        if node["type"] != "con" || node["layout"] != "stacked"
            || !node["app_id"].is_null() || !node["shell"].is_null()
            || !node["window"].is_null() || !node["window_properties"].is_null()
            || node["sticky"] != false || node["scratchpad_state"] != "none"
            || !node["floating_nodes"].as_array()?.is_empty()
        {
            return None;
        }
        let [leaf] = node["nodes"].as_array()?.as_slice() else { return None };
        let [selected] = node["focus"].as_array()?.as_slice() else { return None };
        if selected.as_u64()? != leaf["id"].as_u64()? { return None; }
        (leaf, Some(node_id))
    } else {
        (node, None)
    };
    let view = focus::View::from(home)?;
    if view.pid != owner || home["app_id"] != "SteamInRust" || home["shell"] != "xdg_shell"
        || home["type"] != "con" || home["visible"] != true || home["sticky"] != false
        || home["scratchpad_state"].as_str().is_some_and(|s| s != "none")
        || !home["nodes"].as_array()?.is_empty()
        || !home["floating_nodes"].as_array()?.is_empty()
    {
        return None;
    }
    let focused = home["focused"].as_bool()?;
    let fullscreen = home["fullscreen_mode"].as_u64()?;
    if fullscreen > 1 { return None; }
    if !focused {
        // After the last outer game unmaps, Sway may focus the workspace
        // itself. A selected stack alone is NOT evidence of seat ownership.
        if seat_focus? != path[1] || stacked_parent.is_none() || fullscreen != 0
            || ws["output"] != "DSI-1" || ws["layout"] != "stacked"
            || !node["name"].is_null() || node["fullscreen_mode"] != 0 || node["rect"] != home["rect"]
            || home["name"] != "Aurora" || !home["window"].is_null() || !home["window_properties"].is_null()
            || home["scratchpad_state"] != "none" || !home["focus"].as_array()?.is_empty()
            || !exclusive_home_tree(root, path[1], view.id)
        { return None; }
    }
    if stacked_parent.is_some() {
        let rect = &home["rect"];
        let want = &ws["rect"];
        if fullscreen == 1 {
            if rect != want { return None; }
        } else {
            let y = rect["y"].as_i64()?;
            let h = rect["height"].as_i64()?;
            let wy = want["y"].as_i64()?;
            let wh = want["height"].as_i64()?;
            if rect["x"] != want["x"] || rect["width"] != want["width"]
                || y <= wy || h <= 0 || y.checked_add(h)? != wy.checked_add(wh)?
            { return None; }
        }
    }
    Some(SoleHome {
        view, output: path[0], workspace: path[1], stacked_parent, focused, fullscreen,
    })
}

// GET_TREE includes the hidden scratch workspace. Require it (and every
// other branch) to contain no floating or native/X11 competitor, even hidden.
fn exclusive_home_tree(tree: &serde_json::Value, focused: u64, home: u64) -> bool {
    let mut pending = vec![tree];
    let mut ids = std::collections::HashSet::new();
    while let Some(node) = pending.pop() {
        let Some(id) = node["id"].as_u64() else { return false };
        let Some(children) = node["nodes"].as_array() else { return false };
        if id == 0 || !ids.insert(id) || node["focused"].as_bool() != Some(id == focused)
            || !node["floating_nodes"].as_array().is_some_and(Vec::is_empty)
            || (id != home && (!node["pid"].is_null() || !node["app_id"].is_null()
                || !node["shell"].is_null() || !node["window"].is_null() || !node["window_properties"].is_null()))
        { return false; }
        pending.extend(children);
    }
    ids.contains(&focused) && ids.contains(&home)
}

fn exit_scope_gone(app_id: u32, owner: u32) -> bool {
    if app_id == 0 { return false; }
    // Same --user scope as odin_observer. An inaccessible hierarchy is
    // never proof that systemd collected the particular launch.
    // SAFETY: geteuid takes no arguments and has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let slice = PathBuf::from(format!("/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service/app.slice"));
    let unit = slice.join(format!("app-aurora-game{app_id}-{owner}.scope"));
    fs::symlink_metadata(unit).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        && fs::read_to_string(slice.join("cgroup.events"))
            .is_ok_and(|events| events.lines().any(|s| s == "populated 1" || s == "populated 0"))
}

async fn reclaim_workspace_home<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S, tree: &serde_json::Value, seat: &serde_json::Value, home: SoleHome,
    current: impl Fn() -> bool, released: impl Fn() -> bool,
) -> Result<bool> {
    if home.focused || !current() || !released() || ipc::window_tree(stream).await? != *tree
        || ipc::single_seat(stream).await?.as_ref() != Some(seat) || !released() || !current()
    { return Ok(false); }
    if !ipc::focus_and_fullscreen(stream, home.view).await? { return Ok(false); }
    let after = ipc::window_tree(stream).await?;
    Ok(sole_active_home(&after, home.view.pid).is_some_and(|shown| shown.same_target(home) && shown.shown())
        && exclusive_home_tree(&after, home.view.id, home.view.id)
        && ipc::single_seat(stream).await?
            .is_some_and(|s| s["focus"] == home.view.id && s["name"] == seat["name"])
        && released() && current())
}

fn stranded_launcher(tree: &serde_json::Value, original: SoleHome) -> Option<SoleHome> {
    let live = sole_active_home(tree, original.view.pid)?;
    if !original.shown() || live.fullscreen != 0 || live.stacked_parent.is_none()
        || !live.same_target(original) || !exclusive_home_tree(tree, live.view.id, live.view.id)
    { return None; }
    let ws = ipc::active_workspace_one(tree)?;
    let stack = &ws["nodes"][0];
    let leaf = &stack["nodes"][0];
    if ws["layout"] != "stacked" || ws["output"] != "DSI-1" || !stack["name"].is_null()
        || stack["fullscreen_mode"] != 0 || stack["rect"] != leaf["rect"]
        || !leaf["focus"].as_array()?.is_empty() || leaf["scratchpad_state"] != "none"
    { return None; }
    // Two stacking decorations, not an arbitrary windowed client or a split.
    let mut top = ws["rect"]["y"].as_i64()?;
    for node in [stack, leaf] {
        if node["border"] != "none" || node["deco_rect"]["width"] != ws["rect"]["width"] { return None; }
        top = top.checked_add(node["deco_rect"]["height"].as_i64().filter(|h| *h > 0)?)?;
    }
    (leaf["rect"]["y"].as_i64()? == top).then_some(live)
}

async fn restore_stranded_launcher<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S, original: SoleHome, seat: &serde_json::Value, current: impl Fn() -> bool,
) -> Result<bool> {
    if !current() || seat["focus"] != original.view.id || !seat["name"].as_str().is_some_and(|n| !n.is_empty())
        || ipc::single_seat(stream).await?.as_ref() != Some(seat)
    { return Ok(false); }
    let tree = ipc::window_tree(stream).await?;
    let Some(live) = stranded_launcher(&tree, original) else { return Ok(false) };
    tokio::time::sleep(FALLBACK_RESTORE_DELAY).await;
    if !current() || ipc::single_seat(stream).await?.as_ref() != Some(seat)
        || ipc::window_tree(stream).await? != tree || !current()
    { return Ok(false); }
    // Never move, refocus, or retry. A late mapping still owns the normal
    // presentation path and invalidates the readback.
    if !ipc::fullscreen(stream, live.view).await? { return Ok(false); }
    let after = ipc::window_tree(stream).await?;
    Ok(sole_active_home(&after, original.view.pid) == Some(original)
        && exclusive_home_tree(&after, live.view.id, live.view.id)
        && ipc::single_seat(stream).await?.as_ref() == Some(seat) && current())
}

pub(crate) async fn settle_shortcut_handoff(
    target: &(String, u32), current: impl Fn() -> bool, app: u32, child: u32,
) {
    use ipc::CommandSocket as _;
    let owner = std::process::id();
    let eligible = || current() && crate::odin_layer::interactive_layers_released();
    // The child may still be systemd-run before exec. Pin its UID/start time
    // now, then additionally require the exact Lepton leader and game scope.
    let identity = |started: bool| focus::identify(child, owner, |group, comm| {
        (!started || (comm.trim_end() == "lepton" && focus::in_game_scope(group, app, owner)))
            .then(String::new)
    });
    let _ = timeout(Duration::from_secs(5), async {
        let Some(leader) = identity(false) else { return };
        if !eligible() { return; }
        let Some(Ok(mut stream)) = UnixStream::reconnect_command_socket(Some(target)).await else { return };
        let Ok(Some(seat)) = ipc::single_seat(&mut stream).await else { return };
        let Ok(tree) = ipc::window_tree(&mut stream).await else { return };
        let Some(home) = sole_active_home(&tree, owner) else { return };
        if !home.shown() || seat["focus"] != home.view.id || !exclusive_home_tree(&tree, home.view.id, home.view.id)
        { return; }
        // W128 had already dropped fullscreen by 3.31s. Bound observation
        // to one handoff on this worker, and never repeat a write attempt.
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(350)).await;
            if !eligible() || identity(false).as_ref() != Some(&leader) { return; }
            let Ok(tree) = ipc::window_tree(&mut stream).await else { return };
            if sole_active_home(&tree, owner) == Some(home)
                && exclusive_home_tree(&tree, home.view.id, home.view.id)
            { continue; }
            if stranded_launcher(&tree, home).is_some() {
                let _ = restore_stranded_launcher(&mut stream, home, &seat,
                    || eligible() && identity(true).as_ref() == Some(&leader)).await;
            }
            return;
        }
    }).await;
}

pub(crate) async fn settle_home_return(target: &(String, u32), current: impl Fn() -> bool, stopped: Option<u32>) {
    use ipc::CommandSocket as _;
    let _ = timeout(Duration::from_millis(1800), async {
        // Give the existing focus/parking event stream first refusal. Explicit
        // budgets avoid both polling an idle display and leaving a timer behind.
        tokio::time::sleep(FALLBACK_RESTORE_DELAY).await;
        if !current() { return; }
        let Some(Ok(mut stream)) = UnixStream::reconnect_command_socket(Some(target)).await else { return };
        let owner = std::process::id();
        for wait in [0, 160, 320] {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            if !current() { return; }
            let Ok(Some(seat)) = ipc::single_seat(&mut stream).await else { return };
            let Ok(tree) = ipc::window_tree(&mut stream).await else { return };
            let seat_focus = stopped.filter(|_| seat["name"].as_str().is_some_and(|n| !n.is_empty()))
                .and_then(|_| seat["focus"].as_u64());
            let Some(home) = selected_home(&tree, owner, seat_focus) else { continue };
            if home.shown() { return; }
            let released = || stopped.is_some_and(|app| exit_scope_gone(app, owner))
                && crate::odin_layer::interactive_layers_released();
            if !home.focused {
                if !released() { continue; }
                if matches!(reclaim_workspace_home(&mut stream, &tree, &seat, home, &current, released).await, Ok(true)) {
                    tracing::debug!(con_id = home.view.id, "stopped game returned workspace focus to Home");
                }
                return; // Never replay on drift, ambiguous command or failed readback.
            }
            let Ok(fresh) = ipc::window_tree(&mut stream).await else { return };
            if !current() || sole_active_home(&fresh, owner) != Some(home) { return; }
            if matches!(ipc::fullscreen(&mut stream, home.view).await, Ok(true))
                && let Ok(after) = ipc::window_tree(&mut stream).await
                && sole_active_home(&after, owner).is_some_and(|shown| shown.same_target(home) && shown.shown())
                && current()
            {
                tracing::debug!(con_id = home.view.id, "restore-home focus and fullscreen verified");
            }
            return; // Never replay an ambiguous or rejected command.
        }
    }).await;
}

fn find_focused_window<'a>(node: &'a serde_json::Value) -> Option<&'a serde_json::Value> {
    if node.get("focused").and_then(serde_json::Value::as_bool) == Some(true)
        && node.get("pid").and_then(serde_json::Value::as_u64).is_some()
    {
        return Some(node);
    }
    for key in ["nodes", "floating_nodes"] {
        if let Some(arr) = node.get(key).and_then(serde_json::Value::as_array) {
            for child in arr {
                if let Some(found) = find_focused_window(child) {
                    return Some(found);
                }
            }
        }
    }
    None
}

/// Pure, read-only scanout diagnostic classifier joining Sway `GET_TREE`,
/// Sway `GET_OUTPUTS`, and `odin3-planes` NDJSON to identify `xdg_shell` vs
/// `xwayland` scanout status and deterministic fallback reasons.
fn classify_scanout_diag(
    tree: &serde_json::Value,
    outputs: &serde_json::Value,
    planes_ndjson: &str,
) -> serde_json::Value {
    let focused = find_focused_window(tree);
    let shell = focused
        .and_then(|w| w.get("shell"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let fullscreen_mode = focused
        .and_then(|w| w.get("fullscreen_mode"))
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let win_rect = focused.and_then(|w| {
        Some([
            w["rect"]["width"].as_u64()?,
            w["rect"]["height"].as_u64()?,
        ])
    });
    let win_geom = focused.and_then(|w| {
        Some([
            w["geometry"]["width"].as_u64()?,
            w["geometry"]["height"].as_u64()?,
        ])
    });

    let active_output = outputs.as_array().and_then(|arr| {
        arr.iter()
            .find(|o| o["name"] == "DSI-1" && o["active"] == true)
            .or_else(|| arr.iter().find(|o| o["active"] == true))
    });

    let mut plane_rows: Vec<serde_json::Value> = Vec::new();
    for line in planes_ndjson.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
            plane_rows.push(val);
        }
    }

    let panel_crtc = plane_rows
        .iter()
        .find_map(|p| p["panel_crtc"].as_u64().filter(|&c| c != 0));
    let on_panel: Vec<&serde_json::Value> = plane_rows
        .iter()
        .filter(|p| {
            let crtc = p["crtc"].as_u64().unwrap_or(0);
            let fb = p["fb"].as_u64().or_else(|| p["fb_id"].as_u64()).unwrap_or(0);
            crtc != 0 && fb != 0 && panel_crtc.is_none_or(|pc| crtc == pc)
        })
        .collect();

    let has_overlay = on_panel.iter().any(|p| p["type"] == "overlay");
    let primary = on_panel.iter().copied().find(|p| p["type"] == "primary");

    let primary_stable = primary
        .and_then(|p| p["stable"].as_bool())
        .unwrap_or(false);
    let rotation_mask = primary
        .and_then(|p| p["rotation_mask"].as_u64())
        .unwrap_or(0);
    let primary_buffer = primary.and_then(|p| {
        let arr = p["buffer"].as_array()?;
        Some([arr.first()?.as_u64()?, arr.get(1)?.as_u64()?])
    });
    let primary_dest = primary.and_then(|p| {
        let arr = p["destination"].as_array()?;
        Some([arr.first()?.as_u64()?, arr.get(1)?.as_u64()?])
    });
    let fourcc = primary.and_then(|p| p["fourcc"].as_str());
    let modifier = primary.and_then(|p| p["modifier"].as_str());
    let qcom_compressed = primary.and_then(|p| p["qcom_compressed"].as_bool());
    let alpha = primary.and_then(|p| p["alpha"].as_u64());

    let rotated_quarter_turn = matches!(rotation_mask, 2 | 8);
    let scanout_active = !has_overlay
        && primary_stable
        && rotated_quarter_turn
        && primary_buffer.is_some_and(|[bw, bh]| bw > 0 && bh > 0 && bw <= 1920 && bh <= 1088)
        && alpha.is_none_or(|a| a == 65535);

    let mut fallback_reasons: Vec<&'static str> = Vec::new();
    if !scanout_active {
        if shell == "xwayland" && fullscreen_mode != 1 {
            fallback_reasons.push("xwayland_non_fullscreen");
        }
        let geom_height_gt_1088 = win_geom
            .or(win_rect)
            .is_some_and(|[w, h]| w >= h && h > 1088);
        let buf_height_gt_1088 = primary_buffer
            .is_some_and(|[bw, bh]| bw >= bh && bh > 1088);
        if geom_height_gt_1088 || buf_height_gt_1088 {
            fallback_reasons.push("height_gt_1088");
        }
        if qcom_compressed == Some(false)
            || modifier.is_some_and(|m| !m.eq_ignore_ascii_case("0x0500000000000001"))
        {
            fallback_reasons.push("non_ubwc_modifier");
        }
        if has_overlay {
            fallback_reasons.push("overlay_surface_mapped");
        }
        if alpha.is_some_and(|a| a != 65535)
            || (rotation_mask == 1
                && fourcc.is_some_and(|f| f.starts_with('A')))
        {
            fallback_reasons.push("alpha_unpromoted");
        }
    }

    serde_json::json!({
        "schema": "odin3-scanout-diag-v1",
        "scanout_active": scanout_active,
        "shell": shell,
        "fullscreen_mode": fullscreen_mode,
        "window": {
            "pid": focused.and_then(|w| w["pid"].as_u64()),
            "app_id": focused.and_then(|w| w["app_id"].as_str()),
            "class": focused.and_then(|w| w["window_properties"]["class"].as_str()),
            "rect": win_rect,
            "geometry": win_geom,
        },
        "output": {
            "name": active_output.and_then(|o| o["name"].as_str()),
            "refresh_mhz": active_output.and_then(|o| o["current_mode"]["refresh"].as_u64()),
            "transform": active_output.and_then(|o| o["transform"].as_str()),
        },
        "primary_plane": {
            "plane": primary.and_then(|p| p["plane"].as_u64()),
            "fb": primary.and_then(|p| p["fb"].as_u64().or_else(|| p["fb_id"].as_u64())),
            "rotation_mask": rotation_mask,
            "buffer": primary_buffer,
            "destination": primary_dest,
            "fourcc": fourcc,
            "modifier": modifier,
            "qcom_compressed": qcom_compressed,
            "alpha": alpha,
            "stable": primary_stable,
        },
        "has_overlay": has_overlay,
        "fallback_reasons": fallback_reasons,
    })
}

async fn scanout_diag_cli(args: &[impl AsRef<OsStr>]) -> Result<()> {
    if !args.is_empty() {
        return Err("--odin-scanout-diag takes no extra arguments".into());
    }
    let sock = env::var("SWAYSOCK")
        .map_err(|_| "SWAYSOCK is not set; run --odin-scanout-diag inside a Sway session")?;
    let mut stream = timeout(Duration::from_secs(2), UnixStream::connect(&sock)).await??;
    let tree = timeout(Duration::from_secs(2), ipc::window_tree(&mut stream)).await??;
    let outputs = timeout(Duration::from_secs(2), ipc::outputs(&mut stream)).await??;

    let planes_ndjson = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|p| p.join("libexec/odin3-planes")))
        .filter(|bin| bin.is_file())
        .and_then(|bin| std::process::Command::new(bin).output().ok())
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .unwrap_or_default();

    let diag = classify_scanout_diag(&tree, &outputs, &planes_ndjson);
    println!("{}", serde_json::to_string(&diag)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_stamp_predates_child_entry() {
        let (at_entry, _, monotonic_since) = spawn_with_launch_stamp(|| Ok(Instant::now())).unwrap();
        assert!(monotonic_since <= at_entry);
        let ((wall_at_entry, _), wall_since, _) =
            spawn_with_launch_stamp(|| Ok((SystemTime::now(), Instant::now()))).unwrap();
        assert!(wall_since <= wall_at_entry);
    }

    #[test]
    fn repaint_tick_budget_throttles_boundaries_and_caps_failure_backoff() {
        let mut budget = RepaintTickBudget::default();
        let mut now = Instant::now();
        assert!(budget.begin(now));
        budget.finish(true);
        assert!(!budget.begin(now + Duration::from_millis(499)));
        now += Duration::from_millis(500);
        for delay in [1000, 2000, 4000, 4000] {
            assert!(budget.begin(now));
            budget.finish(false);
            assert_eq!(budget.interval(), Duration::from_millis(delay));
            assert!(!budget.begin(now + Duration::from_millis(delay - 1)));
            now += Duration::from_millis(delay);
        }
        assert!(budget.begin(now));
        budget.finish(true);
        assert_eq!(budget.interval(), MIN_REPAINT_TICK_INTERVAL);
        assert_eq!((budget.attempts, budget.acknowledged, budget.failed, budget.throttled), (6, 2, 4, 5));
    }

    #[test]
    fn only_the_explicit_pre_viewport_exit_gets_cold_recovery() {
        let marker = Some(crate::odin_session::VIEWPORT_NOT_READY_EXIT);
        assert!(retry_early_viewport(false, marker, Duration::from_secs(15)));
        assert!(!retry_early_viewport(false, marker, Duration::from_secs(16)));
        assert!(!retry_early_viewport(true, marker, Duration::ZERO));
        for code in [None, Some(0), Some(1), Some(75)] {
            assert!(!retry_early_viewport(false, code, Duration::ZERO));
        }
    }

    #[test]
    fn delayed_exit_repair_requires_the_selected_singleton_native_home() {
        use serde_json::json;
        let rect = json!({"x":0,"y":0,"width":1920,"height":1080});
        let home = json!({"id":7,"pid":57,"app_id":"SteamInRust","shell":"xdg_shell","type":"con",
            "visible":true,"focused":true,"fullscreen_mode":0,"sticky":false,"scratchpad_state":"none",
            "rect":{"x":0,"y":54,"width":1920,"height":1026},"nodes":[],"floating_nodes":[]});
        let tree = |node: serde_json::Value| {
            let id = node["id"].clone();
            json!({"type":"root","focus":[10],"nodes":[
                {"type":"output","id":10,"name":"DSI-1","active":true,"current_workspace":"1","focus":[11],"nodes":[
                    {"type":"workspace","id":11,"name":"1","output":"DSI-1","rect":rect,"layout":"stacked","focus":[id],"nodes":[node],"floating_nodes":[]}]}]})
        };
        let stack = |leaf: serde_json::Value| json!({"id":8,"type":"con","layout":"stacked","pid":null,
            "app_id":null,"shell":null,"window":null,"sticky":false,"scratchpad_state":"none",
            "focus":[7],"nodes":[leaf],"floating_nodes":[]});
        let view = focus::View { id: 7, pid: 57 };
        let direct = sole_active_home(&tree(home.clone()), 57).unwrap();
        assert_eq!(direct.view, view);
        assert!(!direct.shown());
        let nested = sole_active_home(&tree(stack(home.clone())), 57).unwrap();
        assert_eq!(nested.view, view);
        assert_eq!(nested.stacked_parent, Some(8));
        assert!(!nested.shown());
        assert!(!nested.same_target(direct)); // second read must match the path
        let mut ready = home.clone();
        ready["fullscreen_mode"] = json!(1);
        ready["rect"] = rect.clone();
        let shown = sole_active_home(&tree(stack(ready)), 57).unwrap();
        assert!(shown.shown() && nested.same_target(shown));
        let mut dialog = tree(home.clone());
        dialog["nodes"][0]["nodes"][0]["floating_nodes"] = json!([{"pid":58}]);
        assert_eq!(sole_active_home(&dialog, 57), None);
        for (key, value) in [("pid",json!(58)), ("visible",json!(false)), ("focused",json!(false)),
                              ("shell",json!("xwayland")), ("sticky",json!(true)), ("scratchpad_state",json!("fresh"))] {
            let mut changed = home.clone();
            changed[key] = value;
            assert_eq!(sole_active_home(&tree(stack(changed)), 57), None);
        }
        for (key, value) in [("pid",json!(57)), ("app_id",json!("SteamInRust")), ("shell",json!("xdg_shell")),
            ("layout",json!("splith")), ("sticky",json!(true)), ("scratchpad_state",json!("fresh")),
            ("focus",json!([9])), ("floating_nodes",json!([{"id":9}]))] {
            let mut changed = stack(home.clone());
            changed[key] = value;
            assert_eq!(sole_active_home(&tree(changed), 57), None);
        }
        let mut sibling = stack(home.clone());
        sibling["nodes"].as_array_mut().unwrap().push(json!({"id":9,"pid":58,"visible":false}));
        assert_eq!(sole_active_home(&tree(sibling), 57), None);
        let mut away = tree(stack(home.clone()));
        away["nodes"][0]["focus"] = json!([12]);
        assert_eq!(sole_active_home(&away, 57), None);
        let mut wrong_size = home.clone();
        wrong_size["rect"]["height"] = json!(500);
        assert_eq!(sole_active_home(&tree(stack(wrong_size)), 57), None);
    }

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
            assert!(check_prelaunch_kms::<()>(s, |_| panic!("unexpected headless KMS probe")).is_none());
        }
        for (args, expected_patched) in [
            (vec!["--drm"], false),
            (vec!["--drm", "--stock"], false),
            (vec!["--drm", "--lab-on"], true),
            (vec!["--drm", "--lab-off"], true),
        ] {
            let s = Settings::parse(&args).unwrap();
            assert_eq!(check_prelaunch_kms(s, |patched| patched), Some(expected_patched), "{args:?}");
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
            assert_eq!(cfg.contains("--switch-to-desktop"), args[0] == "--drm");
            for rule in cfg.lines().map(str::trim_start) {
                // Linux KEY_POWER=116; an XKB bindcode uses the evdev +8 offset.
                if rule.starts_with("bindsym") || rule.starts_with("bindcode") {
                    assert!(!rule.split_ascii_whitespace().any(|word| {
                        word.split('+').any(|key| key.eq_ignore_ascii_case("XF86PowerOff")
                            || key.eq_ignore_ascii_case("KEY_POWER") || key == "124")
                    }), "Sway consumed the physical power button: {rule}");
                }
            }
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
    fn drm_late_game_rules_only_strip_decorations() {
        let expected = [
            r#"for_window [shell="xwayland"] border none"#,
            r#"for_window [shell="xwayland" floating] border none"#,
            r#"for_window [shell="xwayland" window_type="normal"] border none"#,
            r#"for_window [class="^steam_app_"] border none"#,
            r#"for_window [app_id="^steam_app_"] border none"#,
            r#"for_window [class="(?i)\.exe$"] border none"#,
            r#"for_window [app_id="(?i)\.exe$"] border none"#,
        ];
        for mode in ["--drm", "--virtual"] {
            let cfg = Settings::parse(&[mode]).unwrap().config();
            let game_rules: Vec<_> = cfg.lines().filter(|rule| {
                rule.starts_with("for_window ") && (rule.contains("xwayland")
                    || rule.contains("steam_app_") || rule.contains(".exe"))
            }).collect();
            if mode == "--drm" {
                assert_eq!(game_rules.as_slice(), expected.as_slice());
            } else {
                assert!(game_rules.is_empty());
            }
            // Fullscreen is a window event/state, not a Sway 1.12 criterion.
            assert!(!cfg.contains(r#"[shell="xdg_shell" fullscreen]"#));
            assert!(cfg.lines().any(|line| line == "default_border none"));
            assert!(cfg.lines().any(|line| line == "default_floating_border none"));
            assert!(!cfg.contains("floating disable"));
            assert!(!command_toggles_dpms(&cfg));
        }
    }

    #[test]
    fn real_popup_can_leave_fullscreen_instead_of_being_hidden_behind_aurora() {
        for mode in ["--drm", "--virtual"] {
            let cfg = Settings::parse(&[mode]).unwrap().config();
            assert!(cfg.lines().any(|line| line == "workspace_layout stacking"), "{cfg}");
            assert!(cfg.lines().any(|line| line == "popup_during_fullscreen smart"), "{cfg}");
            assert!(!cfg.contains("popup_during_fullscreen leave_fullscreen"), "{cfg}");
        }
    }

    #[test]
    fn sway_global_config_disables_horizontal_split_and_preserves_direct_scanout_invariants() {
        for args in [
            vec!["--drm"],
            vec!["--drm", "--vulkan", "--lab-on"],
            vec!["--drm", "--reverse", "--60hz"],
            vec!["--virtual"],
        ] {
            let cfg = Settings::parse(&args).unwrap().config();
            assert!(cfg.lines().any(|line| line == "workspace_layout stacking"), "{cfg}");
            assert!(cfg.lines().any(|line| line == "popup_during_fullscreen smart"), "{cfg}");
            assert!(cfg.lines().any(|line| line == "for_window [tiling] fullscreen enable"), "{cfg}");
            assert!(cfg.lines().any(|line| line == "default_border none"), "{cfg}");
            assert!(cfg.lines().any(|line| line == "default_floating_border none"), "{cfg}");
            assert!(cfg.contains("scale 1\n"), "{cfg}");
            assert!(cfg.contains("seat * hide_cursor 150\n"), "{cfg}");
            assert!(cfg.contains("bindsym --no-repeat Mod4+x nop aurora-osk\n"), "{cfg}");
            assert!(!cfg.contains("splith"), "{cfg}");
            assert!(!cfg.contains("workspace_layout default"), "{cfg}");
            assert!(!cfg.contains("popup_during_fullscreen leave_fullscreen"), "{cfg}");
            assert!(!command_toggles_dpms(&cfg), "{cfg}");
        }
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
    fn hardware_level_bindings_are_locked_and_repeatable_in_both_configs() {
        for args in [vec!["--drm"], vec!["--virtual"]] {
            let cfg = Settings::parse(&args).unwrap().config();
            for (key, token) in [
                ("XF86AudioRaiseVolume", "aurora-vol-up"),
                ("XF86AudioLowerVolume", "aurora-vol-down"),
                ("XF86AudioMute", "aurora-vol-mute"),
                ("XF86MonBrightnessUp", "aurora-bright-up"),
                ("XF86MonBrightnessDown", "aurora-bright-down"),
            ] {
                let expected = format!("bindsym --locked {key} nop {token}");
                assert_eq!(cfg.lines().filter(|line| line.contains(key)).collect::<Vec<_>>(), vec![expected.as_str()]);
            }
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

    #[tokio::test]
    async fn a05_02_output_probe_uses_get_only_and_waits_for_a_lit_mode() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut client, mut server) = tokio::io::duplex(512);
        let peer = async {
            for power in [false, true, false, true, true] {
                let mut header = [0u8; 14];
                server.read_exact(&mut header).await.unwrap();
                assert_eq!(&header[..6], b"i3-ipc");
                assert_eq!(&header[6..10], &0u32.to_ne_bytes());
                assert_eq!(&header[10..], &3u32.to_ne_bytes()); // GET_OUTPUTS only
                let body = serde_json::to_vec(&serde_json::json!([{
                    "name":"DSI-1", "active":true, "power":power, "current_mode":{"width":1080,"height":1920}
                }])).unwrap();
                header[6..10].copy_from_slice(&(body.len() as u32).to_ne_bytes());
                server.write_all(&header).await.unwrap();
                server.write_all(&body).await.unwrap();
            }
        };
        let (result, ()) = tokio::join!(wait_for_lit_output(&mut client, Duration::from_secs(2)), peer);
        assert_eq!(result.unwrap(), "DSI-1");

        // An IPC peer that is up but cannot report a lit output cannot unlock launch.
        let (mut client, _silent_peer) = tokio::io::duplex(512);
        let err = wait_for_lit_output(&mut client, Duration::from_millis(10)).await.unwrap_err();
        assert!(err.to_string().contains("no active, powered output"));
    }

    #[tokio::test]
    async fn supervise_plan_retry_retries_planned_drm_four_times_before_stock_fallback() {
        use std::sync::{Arc, Mutex};

        let request = Settings::parse(&["--drm"]).unwrap();
        let mut plan = request;
        plan.vulkan = true;
        plan.lab = Some(true);

        let attempts = Arc::new(Mutex::new(Vec::<Settings>::new()));
        let sleeps = Arc::new(Mutex::new(Vec::<Duration>::new()));

        let attempts_c = Arc::clone(&attempts);
        let sleeps_c = Arc::clone(&sleeps);
        let (outcome, _started) = supervise_plan_retry_sequence(
            request,
            plan,
            &STARTUP_RETRY_BACKOFFS,
            move |s| {
                let attempts_c = Arc::clone(&attempts_c);
                async move {
                    attempts_c.lock().unwrap().push(s);
                    if s == request {
                        (Ok(()), false, Some(Instant::now()))
                    } else {
                        (Err("transient seatd busy".into()), true, None)
                    }
                }
            },
            move |d| {
                let sleeps_c = Arc::clone(&sleeps_c);
                async move {
                    sleeps_c.lock().unwrap().push(d);
                    true
                }
            },
        )
        .await;

        assert!(outcome.is_ok());
        assert_eq!(*attempts.lock().unwrap(), vec![plan, plan, plan, plan, plan, request]);
        assert_eq!(
            *sleeps.lock().unwrap(),
            [250, 500, 1000, 1500].map(Duration::from_millis).to_vec()
        );
    }

    // A third attempt (including a stock fallback) or a second backoff is a failure.
    async fn run_two_planned_attempts(
        second: (Result<()>, bool, Option<Instant>),
    ) -> (Result<()>, Option<Instant>) {
        let request = Settings::parse(&["--drm"]).unwrap();
        let mut plan = request;
        plan.vulkan = true;
        plan.lab = Some(true);
        assert_ne!(request, plan);
        let mut attempts = [(Err("transient".into()), true, None), second].into_iter();
        let mut sleeps = Vec::new();
        let result = supervise_plan_retry_sequence(
            request,
            plan,
            &STARTUP_RETRY_BACKOFFS,
            |settings| {
                assert_eq!(settings, plan);
                std::future::ready(attempts.next().expect("unexpected third attempt"))
            },
            |delay| {
                sleeps.push(delay);
                std::future::ready(true)
            },
        )
        .await;
        assert!(attempts.next().is_none());
        assert_eq!(sleeps, vec![STARTUP_RETRY_BACKOFFS[0]]);
        result
    }

    #[tokio::test]
    async fn second_attempt_success_clears_guard_history() {
        let marker = Instant::now();
        let (outcome, started) = run_two_planned_attempts((Ok(()), false, Some(marker))).await;
        assert!(outcome.is_ok());
        assert_eq!(started, Some(marker));

        let mut history = boot_guard::BootGuardState::default();
        boot_guard::record_failure(&mut history, boot_guard::now_epoch(), "previous");
        finish_boot_guard(&mut history, None, &outcome, started);
        assert_eq!(history, boot_guard::BootGuardState::default());
    }

    #[tokio::test]
    async fn retry_turning_nonretryable_records_prestart_error_without_fallback() {
        let (outcome, started) = run_two_planned_attempts((Err("fatal".into()), false, None)).await;
        assert_eq!(outcome.as_ref().unwrap_err().to_string(), "fatal");
        assert_eq!(started, None);

        let mut history = boot_guard::BootGuardState::default();
        finish_boot_guard(&mut history, None, &outcome, started);
        assert_eq!(history.consecutive_failures, 1);
        assert_eq!(history.last_error, "fatal");
    }

    #[tokio::test]
    async fn supervise_plan_retry_never_retries_non_retryable_and_aborts_on_signal() {
        use std::sync::{Arc, Mutex};

        let request = Settings::parse(&["--drm"]).unwrap();
        let mut plan = request;
        plan.vulkan = true;
        plan.lab = Some(true);

        // 1. retryable == false -> single attempt, zero sleeps, zero fallback.
        let attempts = Arc::new(Mutex::new(Vec::<Settings>::new()));
        let attempts_c = Arc::clone(&attempts);
        let (outcome, _) = supervise_plan_retry_sequence(
            request,
            plan,
            &STARTUP_RETRY_BACKOFFS,
            move |s| {
                let attempts_c = Arc::clone(&attempts_c);
                async move {
                    attempts_c.lock().unwrap().push(s);
                    (Err("post-launch crash".into()), false, Some(Instant::now()))
                }
            },
            |_| async { panic!("sleep must not run when retryable == false") },
        )
        .await;
        assert!(outcome.is_err());
        assert_eq!(*attempts.lock().unwrap(), vec![plan]);

        // 2. SIGTERM/SIGINT during backoff aborts immediately without retrying.
        let sig_attempts = Arc::new(Mutex::new(Vec::<Settings>::new()));
        let sig_attempts_c = Arc::clone(&sig_attempts);
        let (sig_outcome, sig_started) = supervise_plan_retry_sequence(
            request,
            plan,
            &STARTUP_RETRY_BACKOFFS,
            move |s| {
                let sig_attempts_c = Arc::clone(&sig_attempts_c);
                async move {
                    sig_attempts_c.lock().unwrap().push(s);
                    (Err("transient".into()), true, None)
                }
            },
            |_| async { false },
        )
        .await;
        assert!(sig_outcome.is_ok());
        assert_eq!(*sig_attempts.lock().unwrap(), vec![plan]);
        assert_eq!(sig_started, None);
        let mut history = boot_guard::BootGuardState::default();
        boot_guard::record_failure(&mut history, boot_guard::now_epoch(), "previous");
        let before = history.clone();
        finish_boot_guard(&mut history, None, &sig_outcome, sig_started);
        assert_eq!(history, before);
    }

    #[tokio::test]
    async fn a05_02_reentry_counts_failed_launches_not_attempts() {
        use std::future::ready;

        let request = Settings::parse(&["--drm"]).unwrap();
        let private = Settings { vulkan: true, lab: Some(true), ..request };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("aurora-odin").join("sway-boot-guard.json");

        let mut old = boot_guard::BootGuardState::default();
        boot_guard::record_failure(&mut old, boot_guard::now_epoch(), "earlier startup failure");
        boot_guard::save(&path, &old).unwrap();
        finish_boot_guard(&mut old, Some(&path), &Ok(()), Some(Instant::now()));
        assert_eq!(old, boot_guard::BootGuardState::default());
        assert!(!path.exists());

        // Each launch loads a fresh guard and selects from the original private
        // candidate. Only the final outcome consumes one persistent failure.
        for launch in 1_u32..=3 {
            let mut guard = boot_guard::load(&path);
            assert_eq!(guard.consecutive_failures, launch - 1);
            let now = guard.last_failure_epoch.saturating_add(1);
            let decision = boot_guard::evaluate(&guard, now, private != request);
            let (plan, expected_attempts) = if launch == 1 {
                assert_eq!(decision, boot_guard::BootDecision::Proceed);
                (private, vec![private, private, private, private, private, request])
            } else {
                assert_eq!(decision, boot_guard::BootDecision::FallbackToStock { failures: launch - 1 });
                (request, vec![request; 5])
            };

            let error = |attempt| format!("launch {launch} attempt {attempt}: Sway ready timeout");
            let mut attempts = Vec::new();
            let mut waits = Vec::new();
            let (outcome, started_at) = supervise_plan_retry_sequence(
                request,
                plan,
                &STARTUP_RETRY_BACKOFFS,
                |settings| {
                    attempts.push(settings);
                    ready((Err(error(attempts.len()).into()), true, None))
                },
                |delay| {
                    waits.push(delay);
                    ready(true)
                },
            )
            .await;

            let last_error = error(expected_attempts.len());
            assert_eq!(attempts, expected_attempts, "launch {launch}");
            assert_eq!(waits.as_slice(), STARTUP_RETRY_BACKOFFS.as_slice());
            assert_eq!(started_at, None);
            assert_eq!(outcome.as_ref().unwrap_err().to_string(), last_error);
            assert_eq!(finish_boot_guard(&mut guard, Some(&path), &outcome, started_at), launch == 3);

            let persisted = boot_guard::load(&path);
            assert_eq!(persisted, guard);
            assert_eq!(persisted.consecutive_failures, launch);
            assert_eq!(persisted.last_error, last_error);
            assert_eq!(persisted.fallback_triggered, launch == 3);
        }

        let guard = boot_guard::load(&path);
        assert_eq!(
            boot_guard::evaluate(
                &guard,
                guard.last_failure_epoch.saturating_add(1),
                private != request,
            ),
            boot_guard::BootDecision::FallbackToDesktop {
                failures: 3,
                last_error: "launch 3 attempt 5: Sway ready timeout".into(),
            },
        );
    }

    #[test]
    fn classify_scanout_diag_detects_direct_scanout_and_exact_fallback_reasons() {
        let outputs = serde_json::json!([
            {"name": "DSI-1", "active": true, "transform": "90", "current_mode": {"refresh": 120000}}
        ]);
        let direct_tree = serde_json::json!({
            "type": "root",
            "nodes": [{
                "type": "workspace",
                "nodes": [{
                    "pid": 4242, "focused": true, "shell": "xwayland", "fullscreen_mode": 1,
                    "window_properties": {"class": "steam_app_70300"},
                    "rect": {"width": 1920, "height": 1080},
                    "geometry": {"width": 1280, "height": 720}
                }]
            }]
        });
        let direct_planes = r#"{"t_ns":1000,"plane":47,"type":"primary","crtc":118,"panel_crtc":118,"fb":201,"stable":true,"rotation_mask":8,"buffer":[1280,720],"destination":[1080,1920],"fourcc":"XR24","modifier":"0x0500000000000001","qcom_compressed":true,"alpha":65535}"#;
        let ok = classify_scanout_diag(&direct_tree, &outputs, direct_planes);
        assert_eq!(ok["scanout_active"], true);
        assert_eq!(ok["shell"], "xwayland");
        assert_eq!(ok["fallback_reasons"], serde_json::json!([]));

        let fallback_tree = serde_json::json!({
            "type": "root",
            "nodes": [{
                "type": "workspace",
                "nodes": [{
                    "pid": 4242, "focused": true, "shell": "xwayland", "fullscreen_mode": 0,
                    "window_properties": {"class": "steam_app_70300"},
                    "rect": {"width": 1920, "height": 1200},
                    "geometry": {"width": 1920, "height": 1200}
                }]
            }]
        });
        let fallback_planes = concat!(
            r#"{"t_ns":1000,"plane":47,"type":"primary","crtc":118,"panel_crtc":118,"fb":201,"stable":true,"rotation_mask":1,"buffer":[1080,1920],"destination":[1080,1920],"fourcc":"AR24","modifier":"0x0000000000000000","qcom_compressed":false,"alpha":65535}"#,
            "\n",
            r#"{"t_ns":1001,"plane":53,"type":"overlay","crtc":118,"panel_crtc":118,"fb":202,"stable":true,"rotation_mask":1,"buffer":[400,200],"destination":[400,200]}"#,
        );
        let diag = classify_scanout_diag(&fallback_tree, &outputs, fallback_planes);
        assert_eq!(diag["scanout_active"], false);
        let reasons: Vec<&str> = diag["fallback_reasons"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert!(reasons.contains(&"xwayland_non_fullscreen"), "{reasons:?}");
        assert!(reasons.contains(&"height_gt_1088"), "{reasons:?}");
        assert!(reasons.contains(&"non_ubwc_modifier"), "{reasons:?}");
        assert!(reasons.contains(&"overlay_surface_mapped"), "{reasons:?}");
        assert!(reasons.contains(&"alpha_unpromoted"), "{reasons:?}");
    }
}
