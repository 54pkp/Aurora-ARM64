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
mod client_lifecycle;
pub(crate) mod output_mode;
pub(crate) mod color;
pub(crate) mod drm_probe;
pub(crate) mod feedback;
pub(crate) mod recording_scope;
pub(crate) mod game_capture;
pub(crate) mod game_input;
pub(crate) mod game_scaling;
mod focus;
mod headroom;
#[path = "odin_sway/ipc.rs"]
mod ipc;
pub(crate) use ipc::nested;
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

// Opt in only the private rotation Sway child. Older builds ignore this
// flag; never treat its presence as proof of a titleless layout.
const TITLELESS_STACKS: &str = "AURORA_ODIN_SWAY_TITLELESS_STACKS";

const HEADROOM_TARGET: &str = "AURORA_ODIN_HDR_HEADROOM_TARGET_RAW";
const HEADROOM_GATE: &str = "WLR_ODIN_DSI_HEADROOM";
const NATIVE_HDR: &str = "WLR_ODIN_DSI_NATIVE_HDR";
const UNTAGGED_APP: &str = "WLR_ODIN_DSI_UNTAGGED_SDR_APPID";
const G22_POLICY: &str = "WLR_ODIN_DSI_G22_POLICY";
const HDR_REQUEST_APP: &str = "AURORA_ODIN_UNTAGGED_SDR_REQUEST";

fn selected_sdr_app(raw: Option<&OsStr>) -> Option<u32> {
    positive_decimal(raw)
}

fn positive_decimal(raw: Option<&OsStr>) -> Option<u32> {
    let text = raw?.to_str()?;
    let app = text.parse::<u32>().ok()?;
    (app != 0 && app.to_string() == text).then_some(app)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum G22Policy {
    Native,
    NativePreview,
    // Explicit supervisor option. Never accepted from the policy environment.
    Native709,
}

impl G22Policy {
    fn as_str(self) -> &'static str {
        match self {
            Self::Native | Self::Native709 => "native",
            Self::NativePreview => "native-preview",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NativeHdrLab {
    selected_sdr_app: Option<u32>,
    g22_policy: Option<G22Policy>,
}

// Only identify our unreaped Aurora child to our already-verified private
// production compositor. This is not a game grant: only the original
// per-launch allow_tearing ticket can issue TEAR1 for one scoped native view.
// Native HDR retains its separate, unchanged OWNER/BIND and headroom path.
const MANAGED_TEARING: &str = "AURORA_ODIN_MANAGED_TEARING";

fn offers_sdr_tear_owner(settings: Settings, legacy_hdr: Option<&OsStr>) -> bool {
    settings.native_hdr.is_none() && legacy_hdr.is_none()
        && !settings.headless && !settings.stock && !settings.single_attempt
        && settings.lab.is_some() && settings.vulkan
}

// This opt-in belongs only to the private, supervised Sway process. Ignore
// any inherited value and explicitly scrub it from the managed launcher.
fn apply_managed_tearing_env(cmd: &mut Command, eligible_sway: bool) {
    cmd.env_remove(MANAGED_TEARING);
    if eligible_sway {
        cmd.env(MANAGED_TEARING, "1");
    }
}

// Check the requested CLI before plan::select can auto-enable a rotation lab.
// No environment-only opt-in, and no invalid native request reaching a retry path.
fn native_hdr_lab(
    requested: Settings, enabled: Option<&OsStr>, nits: Option<&OsStr>,
    pq: Option<&OsStr>, untagged: Option<&OsStr>, policy: Option<&OsStr>,
) -> Result<Option<NativeHdrLab>> {
    if enabled.is_none() || enabled == Some(OsStr::new("0")) {
        return Ok(None); // Do not change ordinary SDR or the separate legacy PQ path.
    }
    if enabled != Some(OsStr::new("1")) || nits != Some(OsStr::new("650")) || pq.is_some()
        || requested.headless || requested.stock || requested.lab != Some(true)
        || !requested.single_attempt || requested.hz != 120
    {
        return Err("native DSI HDR requires --drm --lab-on --single-attempt at 120Hz, the native gate, 650 nits and no PQ switch".into());
    }
    let selected_sdr_app = match untagged {
        None => None,
        Some(raw) => Some(selected_sdr_app(Some(raw)).ok_or("invalid untagged SDR app id")?),
    };
    // The policy cannot authorize a game. The existing OWNER/BIND checks
    // still decide whether the nominated game's frames may use it.
    let g22_policy = match policy {
        None => None,
        Some(raw) if selected_sdr_app.is_some() => Some(match raw.to_str() {
            Some("native") => G22Policy::Native,
            Some("native-preview") => G22Policy::NativePreview,
            _ => return Err("invalid native G22 policy".into()),
        }),
        Some(_) => return Err("native G22 policy requires one untagged SDR app id".into()),
    };
    Ok(Some(NativeHdrLab { selected_sdr_app, g22_policy }))
}

// The validated lab already requires explicit DSI DRM/lab/120/single-attempt.
fn authorized_headroom(lab: Option<NativeHdrLab>, raw: Option<&OsStr>) -> Option<u32> {
    let lab = lab?;
    if lab.selected_sdr_app != Some(1299360) || lab.g22_policy != Some(G22Policy::Native) {
        return None;
    }
    // This experiment authorizes one raw target, not a general brightness override.
    positive_decimal(raw).filter(|&target| target == 3123)
}

fn apply_headroom_env(cmd: &mut Command, sway_target: Option<u32>) {
    cmd.env_remove(HEADROOM_TARGET).env_remove(HEADROOM_GATE);
    if sway_target.is_some_and(|raw| raw != 0) {
        cmd.env(HEADROOM_GATE, "1");
    }
}

// The raw nomination never reaches either child; only the supervised Aurora
// gets the request hint, which cannot authorize BIND without the parent's OWNER.
fn apply_native_hdr_env(cmd: &mut Command, lab: Option<NativeHdrLab>, aurora: bool) {
    cmd.env_remove(NATIVE_HDR).env_remove(UNTAGGED_APP).env_remove(HDR_REQUEST_APP)
        .env_remove(G22_POLICY);
    if let Some(lab) = lab {
        cmd.env(NATIVE_HDR, "1").env("ARMADA_HDR_NITS", "650").env_remove("WLR_ODIN_DSI_HDR");
        if let Some(id) = lab.selected_sdr_app.filter(|_| aurora) {
            cmd.env(HDR_REQUEST_APP, id.to_string());
        }
        if let Some(policy) = lab.g22_policy.filter(|_| !aurora && lab.selected_sdr_app.is_some()) {
            cmd.env(G22_POLICY, policy.as_str());
        }
    }
}

fn apply_titleless_stacks(cmd: &mut Command, settings: Settings) {
    if settings.lab.is_some() {
        cmd.env(TITLELESS_STACKS, "1");
    } else {
        cmd.env_remove(TITLELESS_STACKS);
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
            let raw = env::var_os(HEADROOM_TARGET);
            // SAFETY: this dedicated main entry point runs before the runtime or
            // any worker thread. Helpers (including the journal reader) must
            // inherit neither input; only the verified Sway command gets a gate.
            unsafe {
                env::remove_var(HEADROOM_TARGET);
                env::remove_var(HEADROOM_GATE);
            }
            let (options, request_709) = split_g22_option(&args[1..]);
            let mut settings = Settings::read(options)?;
            if request_709 {
                select_g22_709(&mut settings, raw.as_deref())?;
            }
            settings.headroom_target = authorized_headroom(settings.native_hdr, raw.as_deref());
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
    single_attempt: bool,
    native_hdr: Option<NativeHdrLab>,
    headroom_target: Option<u32>,
    transform: u16,
    hz: u16,
}

// The extra preset requires the complete pre-existing native lab and one
// nominated app. No environment variable alone may opt in or change policy.
fn split_g22_option<T: AsRef<OsStr>>(args: &[T]) -> (&[T], bool) {
    match args.split_last() {
        Some((last, rest)) if last.as_ref() == OsStr::new("--g22-709-to-native") => (rest, true),
        _ => (args, false),
    }
}

fn select_g22_709(settings: &mut Settings, headroom: Option<&OsStr>) -> Result<()> {
    if headroom.is_none() && settings.headroom_target.is_none()
        && let Some(lab) = settings.native_hdr.as_mut()
        && lab.selected_sdr_app.is_some_and(|app| app != 0)
        && lab.g22_policy == Some(G22Policy::Native)
    {
        lab.g22_policy = Some(G22Policy::Native709);
        return Ok(());
    }
    Err("G22 709 requires one nominated native lab app without headroom or preview".into())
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
            single_attempt: false,
            native_hdr: None,
            headroom_target: None,
            transform: 90,
            hz: 120,
        };
        for flag in args {
            match flag {
                "--vulkan" => s.vulkan = true,
                "--stock" if s.lab.is_none() => s.stock = true,
                "--lab-on" if !s.stock && s.lab.is_none() => s.lab = Some(true),
                "--lab-off" if !s.stock && s.lab.is_none() => s.lab = Some(false),
                "--single-attempt" if !s.single_attempt => s.single_attempt = true,
                "--reverse" => s.transform = 270,
                "--60hz" => s.hz = 60,
                _ => return Err("unknown or conflicting Sway option".into()),
            }
        }
        if s.single_attempt && (s.headless || s.lab.is_none()) {
            return Err("--single-attempt requires dedicated DRM and explicit --lab-on or --lab-off".into());
        }
        Ok(s)
    }

    fn read(args: &[impl AsRef<OsStr>]) -> Result<Self> {
        let mut settings = Self::parse(args)?;
        settings.native_hdr = native_hdr_lab(settings,
            env::var_os(NATIVE_HDR).as_deref(), env::var_os("ARMADA_HDR_NITS").as_deref(),
            env::var_os("WLR_ODIN_DSI_HDR").as_deref(), env::var_os(UNTAGGED_APP).as_deref(),
            env::var_os(G22_POLICY).as_deref())?;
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
        if settings.single_attempt && (env::var_os("AURORA_SESSION_HANDOFF").is_some()
            || drm_probe::virtual_session())
        {
            return Err("single attempt requires an independent physical session".into());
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
        // The startup IPC owns the empty workspace layout. A stacked
        // default would wrap the first leaf in a second anonymous stack.
        let cfg = format!(
            "xwayland {xwayland}\n\
                 swaybg_command -\n\
                 default_border none\n\
                 default_floating_border none\n\
                 workspace_layout default\n\
                 hide_edge_borders --i3 none\n\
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

fn local_seat(properties: &str, uid: u32, seat: Option<&str>) -> bool {
    let field = |key: &str| properties.lines().find_map(|line| line.strip_prefix(key));
    field("Active=") == Some("yes") && field("Remote=") == Some("no")
        && field("LockedHint=") == Some("no")
        && field("User=").and_then(|s| s.parse::<u32>().ok()) == Some(uid)
        && field("Seat=").is_some_and(|s| !s.is_empty() && seat.is_none_or(|expected| s == expected))
}

// Reject existing compositors without inspecting anyone's open files.
// The DRM master check is on our own KMS descriptor in drm_probe.
fn check_display_owners(procfs: &Path) -> io::Result<()> {
    for entry in fs::read_dir(procfs)? {
        let entry = entry?;
        if !entry.file_name().as_encoded_bytes().iter().all(u8::is_ascii_digit) {
            continue;
        }
        let path = entry.path();
        let comm = match fs::read(path.join("comm")) {
            Ok(name) => name,
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) && !path.try_exists()? => continue,
            Err(e) => return Err(e),
        };
        if matches!(comm.trim_ascii(), b"sway" | b"gamescope" | b"gamescope-wl" | b"kwin_wayland"
            | b"gnome-shell" | b"weston" | b"Hyprland" | b"Xorg" | b"Xwayland") {
            return Err(io::Error::other("existing display owner; refusing single Sway attempt"));
        }
    }
    Ok(())
}

async fn require_free_seat() -> Result<()> {
    let session = env::var("XDG_SESSION_ID")?;
    if session.is_empty() || !session.bytes().all(|c| c.is_ascii_alphanumeric()) {
        return Err("invalid dedicated session".into());
    }
    let reply = timeout(Duration::from_secs(3), Command::new("/usr/bin/loginctl")
        .env_clear().args(["show-session", &session, "--all", "--no-pager", "-p", "Active", "-p", "Remote",
                          "-p", "LockedHint", "-p", "User", "-p", "Seat"])
        .output()).await??;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    if !reply.status.success() || !local_seat(std::str::from_utf8(&reply.stdout)?, uid, env::var("XDG_SEAT").ok().as_deref()) {
        return Err("no active, unlocked local login on this seat".into());
    }
    check_display_owners(Path::new("/proc"))?;
    Ok(())
}

// Sway decides both display names. Pass only these names, never the compositor
// environment, to the parent. This also keeps the private wlroots out of games.
// All potentially blocking backend reads/writes run on one worker. The
// compositor event/repaint loop never waits on sysfs or a full queue.
struct HeadroomActuator {
    tx: Option<std::sync::mpsc::SyncSender<(u64, ipc::HeadroomEdge)>>,
    receipts: Option<tokio::sync::mpsc::Receiver<(u64, bool)>>,
    revision: std::sync::Arc<std::sync::atomic::AtomicU64>,
    drained: Option<tokio::sync::oneshot::Receiver<()>>,
}

impl HeadroomActuator {
    fn new(target: u32) -> Option<Self> {
        use std::sync::{Arc, atomic::{AtomicU64, Ordering}, mpsc};
        let (tx, rx) = mpsc::sync_channel::<(u64, ipc::HeadroomEdge)>(4);
        let (report, receipts) = tokio::sync::mpsc::channel(4);
        let revision = Arc::new(AtomicU64::new(0));
        let latest = Arc::clone(&revision);
        let (done, drained) = tokio::sync::oneshot::channel();
        let _worker = std::thread::Builder::new().name("odin-headroom".into()).spawn(move || {
            let mut lease = headroom::Headroom::new(target);
            while let Ok((revision, edge)) = rx.recv() {
                match edge {
                    ipc::HeadroomEdge::Menu(serial) => {
                        let proven = lease.pause_readback();
                        if report.try_send((serial, proven)).is_err() { break; }
                    }
                    ipc::HeadroomEdge::Off => lease.off(),
                    ipc::HeadroomEdge::On => {
                        let valid = || revision == latest.load(Ordering::Acquire);
                        if valid() { lease.on(&valid); }
                    }
                }
            }
            drop(lease); // Restore before acknowledging shutdown.
            let _ = done.send(());
        }).ok()?;
        Some(Self { tx: Some(tx), revision, receipts: Some(receipts), drained: Some(drained) })
    }

    fn update(&self, edge: ipc::HeadroomEdge) -> bool {
        let revision = self.revision.fetch_add(1, std::sync::atomic::Ordering::AcqRel).wrapping_add(1);
        self.tx.as_ref().is_some_and(|tx| tx.try_send((revision, edge)).is_ok())
    }

    fn disable(&mut self) {
        self.revision.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.tx.take(); // Wake even an idle worker; never replay queued ON.
    }

    async fn finish(mut self) {
        self.disable();
        if let Some(drained) = self.drained.take() {
            let _ = drained.await;
        }
    }
}

impl Drop for HeadroomActuator {
    fn drop(&mut self) {
        self.disable();
    }
}

async fn follow_headroom(pair: Option<(&mut UnixStream, &mut HeadroomActuator)>) {
    if let Some((owner, actuator)) = pair {
        if let Some(mut receipts) = actuator.receipts.take() {
            let (mut reader, mut writer) = owner.split();
            let incoming = async {
                while let Ok(edge) = ipc::headroom_transition(&mut reader).await {
                    if !actuator.update(edge) { break; }
                }
            };
            let outgoing = async {
                while let Some((serial, proven)) = receipts.recv().await {
                    if ipc::menu_readback(&mut writer, serial, proven).await.is_err() { break; }
                }
            };
            // Independent halves: a slow rollback never prevents EOF or a newer
            // edge from cancelling an outstanding raise. No per-frame read restart.
            tokio::select! { _ = incoming => {}, _ = outgoing => {} }
        }
        // Fault, EOF, malformed/partial frame or overload retires only this
        // brightness lease; none of these proves that the LUT was withdrawn.
        actuator.disable();
    }
    std::future::pending::<()>().await
}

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

fn spawn(cmd: &mut Command, single_attempt: bool) -> io::Result<Child> {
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
    cmd.kill_on_drop(!single_attempt).spawn()
}

async fn stop(child: &mut Child, single_attempt: bool) -> io::Result<()> {
    if let Some(pid) = child.id() {
        // SAFETY: an unreaped direct child's PID cannot be recycled.
        unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        if single_attempt {
            // Retain supervision until the owner releases its resources.
            // Never escalate a slow display shutdown to SIGKILL.
            child.wait().await?;
            return Ok(());
        }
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
    if request.single_attempt {
        if request != plan {
            return (Err("refusing alternate Sway plan for single attempt".into()), None);
        }
        let (result, _, started) = run_attempt(request).await;
        return (result, started);
    }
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
            _ if request.single_attempt => return Err("boot guard refused single Sway attempt".into()),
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
    if request.single_attempt {
        // An occupied seat is not an attempted boot. Refuse it before the KMS probe.
        require_free_seat().await?;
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
    if !request.headless && finish_boot_guard(&mut guard_state, guard_path.as_deref(), &outcome, started_at)
        && !request.single_attempt
    {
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
    let first = run_drm_attempt(settings, retryable, started_at, !settings.single_attempt, &mut reload).await;
    if settings.single_attempt || first.is_err() || !reload { return first; }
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
    let stopped_gamescope = if !settings.headless && !settings.single_attempt {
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
        drm_probe::wait_for_panel_ready(caps, settings.single_attempt)
    }) {
        let report = tokio::select! {
            biased;
            _ = term.recv() => return Ok(()),
            _ = intr.recv() => return Ok(()),
            _ = hup.recv() => return Ok(()),
            report = probe => report?,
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
    // Native HDR apply/restore receipts use INFO, not debug.
    if settings.native_hdr.is_some() {
        cmd.arg("-V");
    }
    let offer_sdr_tear_owner =
        offers_sdr_tear_owner(settings, env::var_os("WLR_ODIN_DSI_HDR").as_deref());
    apply_managed_tearing_env(&mut cmd, offer_sdr_tear_owner);
    apply_native_hdr_env(&mut cmd, settings.native_hdr, false);
    apply_headroom_env(&mut cmd, settings.headroom_target);
    apply_titleless_stacks(&mut cmd, settings);
    // A private Sway extension, never a protocol offered by the desktop.
    cmd.env_remove("WLR_ODIN_MENU_NAV");
    if settings.lab.is_some() && !settings.headless && !settings.stock && exe.is_absolute() {
        cmd.env("WLR_ODIN_MENU_NAV", "1");
    }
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
    if settings.single_attempt {
        // KMS readiness can take seconds. Do not start after a seat change.
        tokio::select! {
            biased;
            _ = term.recv() => return Ok(()),
            _ = intr.recv() => return Ok(()),
            _ = hup.recv() => return Ok(()),
            ready = require_free_seat() => ready?,
        }
    }
    let (mut sway, launch_since, launch_at) = spawn_with_launch_stamp(|| spawn(&mut cmd, settings.single_attempt))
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
                if settings.single_attempt {
                    return Err(format!("DPU {fault:?}; stopping single Sway attempt without reload").into());
                }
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
        let mut restart_request = None;
        let mut next_request_id = 1;
        let mut managed_generation = false;
        loop {
            let events_result = tokio::select! {
                biased;
                _ = term.recv() => {
                    if let Some(req) = restart_request.take() { client_lifecycle::receipt(None, req, false, "SESSION_ENDED").await; }
                    return Ok(());
                },
                _ = intr.recv() => {
                    if let Some(req) = restart_request.take() { client_lifecycle::receipt(None, req, false, "SESSION_ENDED").await; }
                    return Ok(());
                },
                _ = hup.recv() => {
                    if let Some(req) = restart_request.take() { client_lifecycle::receipt(None, req, false, "SESSION_ENDED").await; }
                    return Ok(());
                },
                v = sway.wait() => match v {
                    Ok(status) => Err(format!("Sway exited connecting event socket: {status}").into()),
                    Err(err) => Err(err.into()),
                },
                v = timeout(Duration::from_secs(3), ipc::Events::connect_for_launch(&displays.ipc, pid)) => match v {
                    Ok(events) => events,
                    Err(err) => Err(err.into()),
                },
            };
            let events = match events_result {
                Ok(events) => events,
                Err(err) => {
                    if let Some(req) = restart_request.take() {
                        client_lifecycle::receipt(None, req, false, "SAME_SWAY_UNAVAILABLE").await;
                        eprintln!("aurora-sway: managed restart unavailable: {err}");
                        return Ok(());
                    }
                    return Err(err);
                }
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
                .env("SWAYSOCK", &displays.ipc)
                .env("WAYLAND_DISPLAY", &displays.wayland)
                .env_remove("WLR_ODIN_SCANOUT_ROTATION")
                .env_remove("WLR_ODIN_TRACE_FLIPS")
                .env_remove(TITLELESS_STACKS)
                .env_remove("WLR_ODIN_MENU_NAV")
                .env_remove(EXE)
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
            apply_managed_tearing_env(&mut client, false);
            apply_native_hdr_env(&mut client, settings.native_hdr, true);
            apply_headroom_env(&mut client, None);
            apply_menu_controller(&mut client, settings.headless, env::var_os(MENU_CONTROLLER_ENV).as_deref());
            apply_display_scale_handoff(&mut client, settings.headless, env::var_os(DISPLAY_PPI_ENV).as_deref());
            if let Some(x11) = displays.x11.as_deref() {
                client.env("DISPLAY", x11);
            }
            // Only ordinary managed native sessions advertise the protocol. Probe
            // and single-attempt startup gates must keep their existing behavior.
            let channel = match client_lifecycle::prepare(
                &mut client, !settings.headless && !settings.single_attempt, next_request_id,
            ) {
                Ok(channel) => channel,
                Err(err) => {
                    eprintln!("aurora-sway: lifecycle channel unavailable: {err}");
                    client.env_remove(client_lifecycle::FD_ENV).env_remove(client_lifecycle::NEXT_ENV)
                        .env(client_lifecycle::UNAVAILABLE_ENV, "CHANNEL_SETUP_FAILED");
                    None
                }
            };
            let (mut control, child_end) = match channel {
                Some((control, end)) => (Some(control), Some(end)),
                None => (None, None),
            };
            if managed_generation && control.is_none() {
                if let Some(req) = restart_request.take() {
                    client_lifecycle::receipt(None, req, false, "CHANNEL_SETUP_FAILED").await;
                }
                return Ok(());
            }
            if let Some(req) = restart_request {
                client.env(client_lifecycle::RESTART_ENV, req.id.to_string());
            }
            let output_channel = match output_mode::prepare(
                &mut client, !settings.headless && !settings.single_attempt,
            ) {
                Ok(pair) => pair,
                Err(err) => {
                    eprintln!("aurora-sway: output guardian channel unavailable: {err}");
                    None
                }
            };
            let (output_parent, output_child) = match output_channel {
                Some((parent, child)) => (Some(parent), Some(child)),
                None => (None, None),
            };
            let child = spawn(&mut client, settings.single_attempt);
            drop(output_child);
            drop(child_end); // no supervisor copy of the client's inherited descriptor
            let mut app = match child {
                Ok(app) => app,
                Err(err) => {
                    if managed_generation {
                        if let Some(req) = restart_request.take() {
                            client_lifecycle::receipt(None, req, false, "SPAWN_FAILED").await;
                        }
                        eprintln!("aurora-sway: managed replacement spawn failed: {err}");
                        return Ok(());
                    }
                    // Preserve the existing early startup retry guard.
                    started = !matches!(err.kind(), io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted | io::ErrorKind::OutOfMemory);
                    return Err(err.into());
                }
            };
            started = true;
            let app_pid = app.id().ok_or("no Aurora pid")?;
            let output_guardian = output_parent.and_then(|fd| output_mode::Guardian::start(
                fd, app_pid, pid, runtime.join(&displays.wayland), displays.ipc.clone(),
            ));
            let launched = Instant::now();
            if !managed_generation { *started_at = Some(launched); }
            let ready_deadline = restart_request.as_ref()
                .map(|_| tokio::time::Instant::now() + client_lifecycle::READY_TIMEOUT);
            let mut lifecycle = client_lifecycle::State::new(next_request_id);
            eprintln!("aurora-sway: display ownership verified");
            // This stream belongs to exactly this pair of unreaped children.
            // A missing lab extension must not tear down a healthy SDR session.
            let mut hdr_owner = if let Some(lab) = settings.native_hdr {
                match ipc::register_hdr_owner(&displays.ipc, pid, app_pid, lab).await {
                    Ok(socket) => Some(socket),
                    Err(err) => {
                        eprintln!("aurora-sway: native HDR ownership unavailable: {err}");
                        None
                    }
                }
            } else { None };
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
            let mut actuator = settings.headroom_target.filter(|_| hdr_owner.is_some())
                .and_then(HeadroomActuator::new);
            // A single reader per verified OWNER. Neither redraws nor unrelated IPC
            // events restart it or cancel a partial frame. No reconnect on failure.
            let monitor_headroom = actuator.is_some();
            enum End {
                App(io::Result<ExitStatus>, Option<client_lifecycle::Request>),
                Session(Result<()>),
            }
            let end = tokio::select! {
                _ = follow_headroom(hdr_owner.as_mut().zip(actuator.as_mut())), if monitor_headroom => unreachable!(),
                // An optional OWNER exchange sleeps beside (never ahead of)
                // startup/quit. Dropping this select closes its exact socket
                // before any managed replacement can inherit the nomination.
                _ = ipc::hold_sdr_tear_owner(&displays.ipc, pid, app_pid),
                    if offer_sdr_tear_owner => unreachable!(),
                _ = clear_after_uptime => unreachable!(),
                // A managed request is acted upon only after this exact Child is
                // reaped; it never changes the surrounding compositor ownership.
                (result, req) = client_lifecycle::monitor(
                    &mut app, app_pid, &mut control, &mut lifecycle, &mut restart_request, ready_deadline,
                ) => End::App(result, req),
                v = sway.wait() => End::Session(match v {
                    Ok(status) => Err(format!("Sway ended before Aurora: {status}").into()),
                    Err(err) => Err(err.into()),
                }),
                _ = events.follow(app_pid, settings.headless) => unreachable!(),
                _ = term.recv() => End::Session(Ok(())),
                _ = intr.recv() => End::Session(Ok(())),
                _ = hup.recv() => End::Session(Ok(())),
            };
            // Retire the private trial before replacing/closing this child.
            // The guardian owns its independent deadline and original output,
            // and joins after attempting exact rollback while Sway is still alive.
            if let Some(guardian) = output_guardian { guardian.finish().await; }
            let mut restart_next = None;
            let outcome = match end {
                End::App(Ok(status), Some(req)) if status.success() => {
                    match req.action {
                        client_lifecycle::Action::Quit => {
                            client_lifecycle::receipt(None, req, true, "QUIT").await;
                        },
                        client_lifecycle::Action::Restart => {
                            restart_next = Some(req);
                        },
                    }
                    Ok(())
                },
                End::App(_, Some(req)) => {
                    client_lifecycle::receipt(None, req, false, "CLIENT_EXIT_FAILED").await;
                    // An explicit (failed) operation is not a boot failure, and must
                    // neither retry Sway nor bounce to another desktop.
                    Ok(())
                },
                End::App(status, None) if managed_generation && !lifecycle.ready => {
                    eprintln!("aurora-sway: replacement never completed ready: {status:?}");
                    // The monitor has already emitted the failure receipt. Never
                    // count a failed user-requested replacement as a new boot.
                    Ok(())
                },
                End::App(Ok(status), None) => {
                    if !managed_generation && retry_early_viewport(settings.headless, status.code(), launched.elapsed()) {
                        started = false;
                        *started_at = None;
                    }
                    finished("Aurora", status)
                },
                End::App(Err(err), None) => Err(err.into()),
                End::Session(outcome) => {
                    if let Some(req) = lifecycle.take_pending() {
                        client_lifecycle::receipt(control.as_ref(), req, false, "SESSION_ENDED").await;
                    }
                    if let Some(req) = restart_request.take() {
                        client_lifecycle::receipt(control.as_ref(), req, false, "SESSION_ENDED").await;
                    }
                    outcome
                },
            };
            if let Some(actuator) = actuator {
                actuator.finish().await;
            }
            drop(hdr_owner); // Revoke before asking either verified child to exit.
            stop(&mut app, settings.single_attempt).await?;
            if let Some(req) = restart_next {
                // This is an explicit transition, never generic viewport recovery.
                // The original Sway and its verified display addresses stay fixed.
                managed_generation = true;
                next_request_id = lifecycle.next_id;
                restart_request = Some(req);
                continue;
            }
            return outcome;
        }
    }
    .await;
    stop(&mut sway, settings.single_attempt).await?;
    *retryable = !started && !suppress_retries;
    result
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
    fn untagged_sdr_requires_one_canonical_nonzero_app() {
        assert_eq!(selected_sdr_app(None), None);
        for raw in ["", "0", "01", "-1", "+1", " 7", "7 ", "1 2", "1,2", "4294967296"] {
            assert_eq!(selected_sdr_app(Some(OsStr::new(raw))), None);
        }
        assert_eq!(selected_sdr_app(Some(OsStr::new("1299360"))), Some(1299360));
    }

    #[test]
    fn native_hdr_needs_explicit_drm_lab_120_and_no_pq_switch() {
        let settings = Settings::parse(&["--drm", "--lab-on", "--single-attempt"]).unwrap();
        let on = Some(OsStr::new("1"));
        let nits = Some(OsStr::new("650"));
        let apply = |s| native_hdr_lab(s, on, nits, None, None, None);
        assert_eq!(apply(settings).unwrap(), Some(NativeHdrLab { selected_sdr_app: None, g22_policy: None }));
        for argv in [vec!["--drm"], vec!["--drm", "--lab-on"], vec!["--drm", "--stock"],
            vec!["--drm", "--lab-off", "--single-attempt"], vec!["--drm", "--lab-on", "--60hz", "--single-attempt"],
            vec!["--virtual", "--lab-on"]] {
            assert!(apply(Settings::parse(&argv).unwrap()).is_err(), "{argv:?}");
        }
        for bad in [Some(OsStr::new("")), Some(OsStr::new("yes")), Some(OsStr::new("01"))] {
            assert!(native_hdr_lab(settings, bad, nits, None, None, None).is_err());
        }
        assert!(native_hdr_lab(settings, on, None, None, None, None).is_err());
        assert!(native_hdr_lab(settings, on, Some(OsStr::new("649")), None, None, None).is_err());
        for pq in [OsStr::new("1"), OsStr::new("0")] {
            assert!(native_hdr_lab(settings, on, nits, Some(pq), None, None).is_err());
        }
        assert!(native_hdr_lab(settings, on, nits, None, Some(OsStr::new("01")), None).is_err());
        assert_eq!(native_hdr_lab(settings, on, nits, None, Some(OsStr::new("42")), None).unwrap(),
            Some(NativeHdrLab { selected_sdr_app: Some(42), g22_policy: None }));
        for off in [None, Some(OsStr::new("0"))] {
            assert_eq!(native_hdr_lab(settings, off, None, on, None, None).unwrap(), None);
        }
    }

    #[test]
    fn g22_policy_is_explicit_and_requires_the_native_lab_and_one_app() {
        use std::os::unix::ffi::OsStrExt;

        let settings = Settings::parse(&["--drm", "--lab-on", "--single-attempt"]).unwrap();
        let on = Some(OsStr::new("1"));
        let nits = Some(OsStr::new("650"));
        let app = Some(OsStr::new("42"));
        for (raw, expected) in [
            ("native", G22Policy::Native),
            ("native-preview", G22Policy::NativePreview),
        ] {
            let policy = Some(OsStr::new(raw));
            assert_eq!(native_hdr_lab(settings, on, nits, None, app, policy).unwrap(),
                Some(NativeHdrLab { selected_sdr_app: Some(42), g22_policy: Some(expected) }));
            for bad_app in [None, Some(OsStr::new("")), Some(OsStr::new("0")),
                Some(OsStr::new("01")), Some(OsStr::new("42,43"))] {
                assert!(native_hdr_lab(settings, on, nits, None, bad_app, policy).is_err());
            }
            for argv in [vec!["--drm"], vec!["--drm", "--lab-on"], vec!["--drm", "--stock"],
                vec!["--drm", "--lab-off", "--single-attempt"],
                vec!["--drm", "--lab-on", "--60hz", "--single-attempt"],
                vec!["--virtual", "--lab-on"]] {
                assert!(native_hdr_lab(Settings::parse(&argv).unwrap(),
                    on, nits, None, app, policy).is_err(), "{argv:?}");
            }
            assert!(native_hdr_lab(settings, on, nits, on, app, policy).is_err());
            assert!(native_hdr_lab(settings, on, None, None, app, policy).is_err());
        }
        for bad in [OsStr::new(""), OsStr::new("Native"), OsStr::new("native "),
            OsStr::new("native-preview,native"), OsStr::new("0"), OsStr::from_bytes(b"\xff")] {
            assert!(native_hdr_lab(settings, on, nits, None, app, Some(bad)).is_err());
        }
        let ordinary = Settings::parse(&["--drm"]).unwrap();
        for off in [None, Some(OsStr::new("0"))] {
            for raw in ["native", "native-preview", "", "invalid"] {
                assert_eq!(native_hdr_lab(ordinary, off, None, on, app, Some(OsStr::new(raw))).unwrap(),
                    None);
            }
        }
    }

    #[test]
    fn w52_g22_709_requires_explicit_native_owner_and_no_brightness_target() {
        let flags = ["--drm", "--lab-on", "--single-attempt", "--g22-709-to-native"];
        let (ordinary, requested) = split_g22_option(&flags);
        assert!(requested && !split_g22_option(ordinary).1);
        let mut settings = Settings::parse(ordinary).unwrap();
        assert!(select_g22_709(&mut settings, None).is_err());
        let lab = NativeHdrLab { selected_sdr_app: Some(42), g22_policy: Some(G22Policy::Native) };
        for invalid in [NativeHdrLab { selected_sdr_app: None, ..lab },
            NativeHdrLab { g22_policy: Some(G22Policy::NativePreview), ..lab },
            NativeHdrLab { g22_policy: None, ..lab }] {
            settings.native_hdr = Some(invalid);
            assert!(select_g22_709(&mut settings, None).is_err());
            assert_eq!(settings.native_hdr, Some(invalid));
        }
        settings.native_hdr = Some(lab);
        assert!(select_g22_709(&mut settings, Some(OsStr::new("3123"))).is_err());
        assert_eq!(settings.native_hdr, Some(lab));
        select_g22_709(&mut settings, None).unwrap();
        assert_eq!(settings.native_hdr.unwrap().g22_policy, Some(G22Policy::Native709));
        assert!(select_g22_709(&mut settings, None).is_err());
    }

    #[test]
    fn w38_only_verified_private_managed_sdr_mode_offers_parent_identity() {
        let ordinary = Settings::parse(&["--drm", "--lab-on", "--vulkan"]).unwrap();
        assert!(offers_sdr_tear_owner(ordinary, None));
        for legacy_hdr in ["", "0", "1"] {
            assert!(!offers_sdr_tear_owner(ordinary, Some(OsStr::new(legacy_hdr))));
        }
        let mut cmd = Command::new("unused");
        cmd.env(MANAGED_TEARING, "untrusted");
        apply_managed_tearing_env(&mut cmd, true);
        let entry = |cmd: &Command| cmd.as_std().get_envs()
            .find(|(key, _)| *key == OsStr::new(MANAGED_TEARING))
            .map(|(_, v)| v.map(OsStr::to_owned));
        assert_eq!(entry(&cmd), Some(Some("1".into())));
        apply_managed_tearing_env(&mut cmd, false);
        assert_eq!(entry(&cmd), Some(None));
        assert!(!cmd.as_std().get_envs().any(|(key, _)| key == OsStr::new(NATIVE_HDR)
            || key == OsStr::new(HEADROOM_GATE) || key == OsStr::new("WLR_ODIN_DSI_HDR")));
        // The normal supported plan selects lab + Vulkan; unselected/stock
        // and diagnostics cannot enlarge the authority of another Sway.
        for disabled in [
            Settings { headless: true, ..ordinary },
            Settings { native_hdr: Some(NativeHdrLab { selected_sdr_app: None,
                g22_policy: None }), ..ordinary },
            Settings { lab: None, ..ordinary },
            Settings { stock: true, ..ordinary },
            Settings { vulkan: false, ..ordinary },
            Settings { single_attempt: true, ..ordinary },
        ] {
            assert!(!offers_sdr_tear_owner(disabled, None));
        }
    }

    #[test]
    fn headroom_requires_exact_lab_app_and_canonical_target_and_is_sway_only() {
        let lab = NativeHdrLab { selected_sdr_app: Some(1299360), g22_policy: Some(G22Policy::Native) };
        let raw = Some(OsStr::new("3123"));
        assert_eq!(authorized_headroom(Some(lab), raw), Some(3123));
        assert_eq!(authorized_headroom(None, raw), None);
        for other in [NativeHdrLab { selected_sdr_app: None, ..lab },
            NativeHdrLab { selected_sdr_app: Some(42), ..lab },
            NativeHdrLab { g22_policy: None, ..lab },
            NativeHdrLab { g22_policy: Some(G22Policy::NativePreview), ..lab }] {
            assert_eq!(authorized_headroom(Some(other), raw), None);
        }
        for invalid in [None, Some("0"), Some("+3123"), Some("03123"), Some("4.5"),
            Some("3122"), Some("3124"), Some("1041"), Some("4096"), Some("4294967296")] {
            assert_eq!(authorized_headroom(Some(lab), invalid.map(OsStr::new)), None);
        }
        for target in [Some(3123), None] {
            let mut cmd = Command::new("unused");
            cmd.env(HEADROOM_TARGET, "999").env(HEADROOM_GATE, "inherited");
            apply_headroom_env(&mut cmd, target);
            for (k, want) in [(HEADROOM_TARGET, None), (HEADROOM_GATE, target.map(|_| OsStr::new("1")))] {
                assert_eq!(cmd.as_std().get_envs().find(|(name, _)| *name == OsStr::new(k))
                    .map(|(_, value)| value), Some(want));
            }
        }
    }

    #[test]
    fn native_hdr_clears_inherited_nomination_and_scopes_the_request_hint() {
        let make = |lab, client| {
            let mut cmd = Command::new("unused");
            cmd.env(UNTAGGED_APP, "999").env(HDR_REQUEST_APP, "999")
                .env(G22_POLICY, "inherited");
            apply_native_hdr_env(&mut cmd, lab, client);
            cmd
        };
        fn entry<'a>(cmd: &'a Command, key: &str) -> Option<Option<&'a OsStr>> {
            cmd.as_std().get_envs().find(|(k, _)| *k == OsStr::new(key)).map(|(_, v)| v)
        }
        for client in [false, true] {
            let off = make(None, client);
            for key in [UNTAGGED_APP, HDR_REQUEST_APP, NATIVE_HDR, G22_POLICY] {
                assert_eq!(entry(&off, key), Some(None));
            }
            // No override for the existing PQ path or its brightness environment.
            assert_eq!(entry(&off, "WLR_ODIN_DSI_HDR"), None);
            assert_eq!(entry(&off, "ARMADA_HDR_NITS"), None);
            for selected_sdr_app in [None, Some(42)] {
                for (policy, raw) in [(None, None),
                    (Some(G22Policy::Native), Some("native")),
                    (Some(G22Policy::NativePreview), Some("native-preview"))] {
                    let cmd = make(Some(NativeHdrLab { selected_sdr_app, g22_policy: policy }), client);
                    assert_eq!(entry(&cmd, UNTAGGED_APP), Some(None));
                    assert_eq!(entry(&cmd, HDR_REQUEST_APP),
                        Some(if client && selected_sdr_app.is_some() { Some(OsStr::new("42")) } else { None }));
                    assert_eq!(entry(&cmd, G22_POLICY),
                        Some(if !client && selected_sdr_app.is_some() { raw.map(OsStr::new) } else { None }));
                    assert_eq!(entry(&cmd, NATIVE_HDR), Some(Some(OsStr::new("1"))));
                    assert_eq!(entry(&cmd, "ARMADA_HDR_NITS"), Some(Some(OsStr::new("650"))));
                    assert_eq!(entry(&cmd, "WLR_ODIN_DSI_HDR"), Some(None));
                }
            }
        }
    }

    #[test]
    fn single_attempt_requires_explicit_private_drm() {
        for args in [
            vec!["--drm", "--single-attempt"],
            vec!["--drm", "--stock", "--single-attempt"],
            vec!["--virtual", "--lab-on", "--single-attempt"],
            vec!["--drm", "--lab-off", "--single-attempt", "--single-attempt"],
        ] {
            assert!(Settings::parse(&args).is_err(), "{args:?}");
        }
        for lab in ["--lab-off", "--lab-on"] {
            let ordinary = Settings::parse(&["--drm", "--vulkan", lab]).unwrap();
            let once = Settings::parse(&["--drm", "--vulkan", lab, "--single-attempt"]).unwrap();
            assert!(!ordinary.single_attempt);
            assert!(once.single_attempt);
            assert_eq!(once.config(), ordinary.config());
        }
    }

    #[test]
    fn single_attempt_refuses_busy_or_foreign_seat() {
        let dir = tempfile::tempdir().unwrap();
        let uid = dir.path().metadata().unwrap().uid();
        let properties = format!("Active=yes\nRemote=no\nLockedHint=no\nUser={uid}\nSeat=local\n");
        assert!(local_seat(&properties, uid, Some("local")));
        assert!(!local_seat(&properties, uid, Some("other")));
        assert!(!local_seat(&properties, uid ^ 1, None));
        for key in ["Active=yes", "Remote=no", "LockedHint=no", "Seat=local"] {
            assert!(!local_seat(&properties.replace(key, ""), uid, None));
        }
        let process = dir.path().join("42");
        fs::create_dir(&process).unwrap();
        assert!(check_display_owners(dir.path()).is_err());
        for name in ["sway", "gamescope", "kwin_wayland", "Xwayland"] {
            fs::write(process.join("comm"), name).unwrap();
            assert!(check_display_owners(dir.path()).is_err());
        }
        fs::write(process.join("comm"), "other\n").unwrap();
        check_display_owners(dir.path()).unwrap();
    }

    #[tokio::test]
    async fn single_attempt_never_retries_or_falls_back() {
        let request = Settings::parse(&["--drm", "--lab-off", "--single-attempt"]).unwrap();
        for plan in [request, Settings::parse(&["--drm"]).unwrap()] {
            let mut calls = 0;
            let (outcome, _) = supervise_plan_retry_sequence(
                request, plan, &STARTUP_RETRY_BACKOFFS,
                |s| {
                    calls += 1;
                    assert_eq!(s, request);
                    async { (Err("retryable".into()), true, None) }
                },
                |_| async { panic!("single attempt must not sleep") },
            ).await;
            assert!(outcome.is_err());
            assert_eq!(calls, if plan == request { 1 } else { 0 });
        }
    }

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
    fn w130_titleless_stacks_opt_in_is_limited_to_the_bundled_rotation_compositor() {
        for (args, enabled) in [
            (vec!["--drm"], false), (vec!["--virtual"], false),
            (vec!["--drm", "--lab-on"], true), (vec!["--drm", "--lab-off"], true),
        ] {
            let settings = Settings::parse(&args).unwrap();
            let mut cmd = Command::new("sway");
            cmd.env(TITLELESS_STACKS, "inherited");
            apply_titleless_stacks(&mut cmd, settings);
            let flag = cmd.as_std().get_envs().find(|(k, _)| *k == OsStr::new(TITLELESS_STACKS));
            assert_eq!(flag, Some((OsStr::new(TITLELESS_STACKS), enabled.then_some(OsStr::new("1")))));
            let cfg = settings.config();
            assert!(cfg.lines().any(|l| l == "workspace_layout default"));
            assert!(cfg.lines().any(|l| l == "hide_edge_borders --i3 none"));
            assert!(!cfg.contains("workspace_layout stacking"));
        }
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
            assert!(cfg.lines().any(|line| line == "workspace_layout default"), "{cfg}");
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
            assert!(cfg.lines().any(|line| line == "workspace_layout default"), "{cfg}");
            assert!(cfg.lines().any(|line| line == "popup_during_fullscreen smart"), "{cfg}");
            assert!(cfg.lines().any(|line| line == "for_window [tiling] fullscreen enable"), "{cfg}");
            assert!(cfg.lines().any(|line| line == "default_border none"), "{cfg}");
            assert!(cfg.lines().any(|line| line == "default_floating_border none"), "{cfg}");
            assert!(cfg.contains("scale 1\n"), "{cfg}");
            assert!(cfg.contains("seat * hide_cursor 150\n"), "{cfg}");
            assert!(cfg.contains("bindsym --no-repeat Mod4+x nop aurora-osk\n"), "{cfg}");
            assert!(!cfg.contains("splith"), "{cfg}");
            assert!(!cfg.contains("workspace_layout stacking"), "{cfg}");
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
