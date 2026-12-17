//! Portable suspend/resume recovery coordinator for Odin 3 (Armada Linux ARM64).
//!
//! Tracks pre-sleep activity (game vs Big Picture UI), pauses transient network
//! error popups across sleep and a bounded post-wake reconnect grace window
//! (reusing the transient boot/DNS retry discipline), reconciles game survival
//! vs exit after wake, schedules safe pad enumeration refreshes, and enforces
//! a strict zero-DPMS-toggle guarantee for Qualcomm SM8750 DSI
//! (`panel-chipone-icna35xx` wedges with `-110` if userland toggles DPMS).

#![allow(dead_code)]

type AppId = u32;
use std::time::{Duration, Instant};

/// Bounded post-wake reconnect grace budget (matches `session::INITIAL_CONNECT_BUDGET`).
pub(crate) const RECONNECT_GRACE_BUDGET: Duration = Duration::from_secs(15);

/// Short post-wake backoff steps once a default route has settled
/// (matches `session::INITIAL_CONNECT_BACKOFFS`).
pub(crate) const RECONNECT_BACKOFFS: &[Duration] = &[
    Duration::from_millis(1500),
    Duration::from_millis(2000),
    Duration::from_millis(3000),
];

/// Cap on automatic post-wake reconnect triggers (matches `session::MAX_INITIAL_CONNECT_RETRIES`).
pub(crate) const MAX_RECONNECT_RETRIES: usize = 5;

/// Non-blocking route poll cadence (matches `odin_boot_net::CHECK`).
pub(crate) const ROUTE_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Fast initial post-wake probe cadence (`100 ms × 3`) immediately following
/// the `t = 0` probe on `PrepareForSleep(false)` before stepping to 250 ms.
pub(crate) const FAST_PROBE_INTERVAL: Duration = Duration::from_millis(100);

/// Number of fast `100 ms` probe intervals before stepping to the steady 250 ms cadence.
pub(crate) const FAST_PROBE_COUNT: usize = 3;

/// Compute the next post-wake probe wait after `completed_probes` probes have run:
/// probes 1..=3 wait `100 ms`, then subsequent probes step to `steady` (`250 ms`).
pub(crate) const fn fast_then_steady_interval(
    completed_probes: usize,
    steady: Duration,
) -> Duration {
    if completed_probes <= FAST_PROBE_COUNT {
        FAST_PROBE_INTERVAL
    } else {
        steady
    }
}

/// Quiet settle window when Steam still reports `Link::Online` immediately on wake
/// (gives a stale TCP socket a brief window to drop without firing an error toast).
pub(crate) const ONLINE_SETTLE_GRACE: Duration = Duration::from_secs(4);

/// Post-wake window to catch delayed `GameStopped` / child-exit notices after
/// kernel task thaw before concluding the pre-sleep game survived suspend.
pub(crate) const GAME_RECONCILE_WINDOW: Duration = Duration::from_secs(2);

/// Post-wake input settle window during which destructive actions are suppressed
/// so rapid sleep-wake cycles or held buttons never falsely trigger destructive UI.
pub(crate) const POST_WAKE_INPUT_SETTLE: Duration = Duration::from_millis(300);

/// Bounded read-only display/compositor verification budget after wake.
pub(crate) const DISPLAY_VERIFY_BUDGET: Duration = Duration::from_secs(5);

/// Non-blocking display/compositor verification cadence (never busy-loops).
pub(crate) const DISPLAY_VERIFY_INTERVAL: Duration = Duration::from_millis(250);

/// Cap on read-only display/compositor wake verification probes per cycle.
pub(crate) const MAX_DISPLAY_VERIFY_PROBES: usize = 12;

/// Bounded PipeWire sink re-enumeration settle budget after wake.
pub(crate) const AUDIO_SETTLE_BUDGET: Duration = Duration::from_secs(6);

/// Brief grace window for a pre-sleep external sink (BT/USB/HDMI) to re-appear
/// before falling back cleanly to the best available real hardware sink.
pub(crate) const AUDIO_EXTERNAL_RECONNECT_GRACE: Duration = Duration::from_secs(2);

/// Non-blocking PipeWire audio wake poll cadence.
pub(crate) const AUDIO_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Cap on automatic PipeWire default-sink recovery switches per wake cycle.
pub(crate) const MAX_AUDIO_RECOVERY_ATTEMPTS: usize = 4;

/// Bounded InputPlumber / USB / Bluetooth pad re-bind budget after wake.
pub(crate) const PAD_REBIND_BUDGET: Duration = Duration::from_secs(8);

/// Non-blocking controller re-enumeration poll cadence.
pub(crate) const PAD_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Cap on post-wake controller rescan triggers per wake cycle.
pub(crate) const MAX_PAD_RESCAN_ATTEMPTS: usize = 4;

/// Logical controller button bitmask constants used by the sleep-boundary
/// release barrier to guarantee zero stuck buttons and zero phantom chords.
pub(crate) const BTN_A: u32 = 1 << 0;
pub(crate) const BTN_B: u32 = 1 << 1;
pub(crate) const BTN_X: u32 = 1 << 2;
pub(crate) const BTN_Y: u32 = 1 << 3;
pub(crate) const BTN_LB: u32 = 1 << 4;
pub(crate) const BTN_RB: u32 = 1 << 5;
pub(crate) const BTN_DPAD_UP: u32 = 1 << 6;
pub(crate) const BTN_DPAD_DOWN: u32 = 1 << 7;
pub(crate) const BTN_DPAD_LEFT: u32 = 1 << 8;
pub(crate) const BTN_DPAD_RIGHT: u32 = 1 << 9;
pub(crate) const BTN_GUIDE: u32 = 1 << 10;
pub(crate) const BTN_QUICK_ACCESS: u32 = 1 << 11;

/// Structural invariant: Aurora never toggles DPMS or output power on Odin 3 DSI.
pub(crate) const ALLOW_USERLAND_DPMS_TOGGLE: bool = false;

/// What the handheld was doing right before `PrepareForSleep(true)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreSleepActivity {
    GameRunning {
        app_id: Option<AppId>,
        shortcut: bool,
    },
    BigPictureUi,
    DesktopUi,
}

impl PreSleepActivity {
    #[allow(dead_code)]
    pub(crate) fn game_running(self) -> bool {
        matches!(self, Self::GameRunning { .. })
    }

    pub(crate) fn app_id(self) -> Option<AppId> {
        match self {
            Self::GameRunning { app_id, .. } => app_id,
            Self::BigPictureUi | Self::DesktopUi => None,
        }
    }
}

/// Snapshot captured before sleep (or from the last awake frame if wake
/// overtook `PrepareForSleep(true)` before the GUI thread could poll).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PreSleepSnapshot {
    pub activity: PreSleepActivity,
    pub bigpicture_active: bool,
    pub launcher_hidden: bool,
    pub was_online: bool,
    pub wants_offline: bool,
}

impl PreSleepSnapshot {
    pub(crate) fn capture(
        playing_app: Option<AppId>,
        shortcut_running: bool,
        shortcut_profile: Option<AppId>,
        bigpicture_active: bool,
        launcher_hidden: bool,
        was_online: bool,
        wants_offline: bool,
    ) -> Self {
        let activity = if let Some(app_id) = playing_app.filter(|&id| id != 0) {
            PreSleepActivity::GameRunning {
                app_id: Some(app_id),
                shortcut: false,
            }
        } else if shortcut_running {
            PreSleepActivity::GameRunning {
                app_id: shortcut_profile.filter(|&id| id != 0),
                shortcut: true,
            }
        } else if bigpicture_active {
            PreSleepActivity::BigPictureUi
        } else {
            PreSleepActivity::DesktopUi
        };
        Self {
            activity,
            bigpicture_active,
            launcher_hidden,
            was_online,
            wants_offline,
        }
    }
}

/// Live launcher/game/network state observed at a wake or reconnect boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CurrentState {
    pub playing_app: Option<AppId>,
    pub shortcut_running: bool,
    pub shortcut_profile: Option<AppId>,
    pub bigpicture_active: bool,
    pub launcher_hidden: bool,
    pub is_online: bool,
    pub is_reconnecting: bool,
    pub wants_offline: bool,
    pub demo: bool,
}

impl CurrentState {
    pub(crate) fn game_running(self) -> bool {
        self.playing_app.is_some_and(|id| id != 0) || self.shortcut_running
    }

    pub(crate) fn as_snapshot(self) -> PreSleepSnapshot {
        PreSleepSnapshot::capture(
            self.playing_app,
            self.shortcut_running,
            self.shortcut_profile,
            self.bigpicture_active,
            self.launcher_hidden,
            self.is_online || self.is_reconnecting,
            self.wants_offline,
        )
    }
}

/// Display recovery discipline across suspend/resume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DisplayRecoveryMode {
    /// Inspect DRM sysfs and Sway `GET_OUTPUTS` read-only. Never write DPMS
    /// or output power/disable/enable commands.
    ReadOnlyVerifyOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DisplayRecoveryPlan {
    pub mode: DisplayRecoveryMode,
    pub allow_dpms_toggle: bool,
    pub verify_drm_readonly: bool,
    pub verify_sway_outputs_readonly: bool,
}

impl DisplayRecoveryPlan {
    pub(crate) const fn before_sleep() -> Self {
        Self {
            mode: DisplayRecoveryMode::ReadOnlyVerifyOnly,
            allow_dpms_toggle: ALLOW_USERLAND_DPMS_TOGGLE,
            verify_drm_readonly: false,
            verify_sway_outputs_readonly: false,
        }
    }

    pub(crate) const fn after_wake() -> Self {
        Self {
            mode: DisplayRecoveryMode::ReadOnlyVerifyOnly,
            allow_dpms_toggle: ALLOW_USERLAND_DPMS_TOGGLE,
            verify_drm_readonly: true,
            verify_sway_outputs_readonly: true,
        }
    }
}

fn clean_display_cmd_token(raw: &str) -> String {
    raw.trim_matches(|c: char| matches!(c, '"' | '\'' | '(' | ')' | '[' | ']' | '`'))
        .to_ascii_lowercase()
}

/// Returns `true` if a Sway configuration snippet, IPC command, or display
/// helper invocation attempts to toggle DPMS or output power/enable state.
/// Qualcomm SM8750 DSI (`panel-chipone-icna35xx`) wedges with `-110` if
/// userland toggles DPMS.
pub(crate) fn command_toggles_dpms(text: &str) -> bool {
    for segment in text.split(['\n', ';', ',']) {
        let mut iter = segment.split_whitespace();
        let Some(first) = iter.next() else {
            continue;
        };
        if first.starts_with('#') {
            continue;
        }
        let tokens: Vec<String> = std::iter::once(first)
            .chain(iter)
            .map(clean_display_cmd_token)
            .collect();
        if tokens.iter().any(|t| {
            t == "dpms"
                || t == "--dpms"
                || t.starts_with("dpms=")
                || t.ends_with("/dpms")
                || t.ends_with("_dpms")
        }) {
            return true;
        }
        if let Some(pos) = tokens
            .iter()
            .position(|t| t == "output" || t == "--output")
        {
            let rest = &tokens[pos + 1..];
            if rest.iter().any(|t| {
                matches!(
                    t.as_str(),
                    "power" | "disable" | "enable" | "--off" | "--on"
                ) || t.starts_with("power=")
            }) {
                return true;
            }
        }
    }
    false
}

/// Rejects any display/compositor command that would mutate DPMS or output
/// power state on Qualcomm SM8750 DSI.
pub(crate) fn validate_zero_dpms_command(cmd: &str) -> Result<(), &'static str> {
    if command_toggles_dpms(cmd) {
        Err("blocked userland DPMS/output-power mutation on SM8750 DSI")
    } else {
        Ok(())
    }
}

/// High-level handheld activity mode across suspend/wake cycles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SuspendActivityKind {
    Home,
    InGame { app_id: Option<AppId> },
    Downloading { active_app: AppId },
}

/// Expected fullscreen / display ownership after wake.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DisplayOwnership {
    GameFullscreen {
        app_id: Option<AppId>,
        preserve_direct_scanout: bool,
    },
    AuroraBigPicture {
        preserve_fullscreen: bool,
    },
    #[default]
    AuroraDesktop,
}

/// Strictly read-only compositor / DRM health sample taken during wake recovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CompositorWakeProbe {
    pub compositor_connected: bool,
    pub drm_connector_ready: bool,
    pub active_output_powered: bool,
    pub direct_scanout_eligible: bool,
    pub aurora_focused: bool,
    pub aurora_fullscreen: bool,
    pub duplicate_fullscreen_windows: bool,
}

/// Bounded post-wake display reconciliation step (strictly zero-DPMS).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DisplayWakeStep {
    Wait(Duration),
    RestoreAuroraFocus {
        restore_fullscreen: bool,
        deduplicate_fullscreen: bool,
    },
    PreserveGameFocus {
        app_id: Option<AppId>,
        direct_scanout_eligible: bool,
    },
    Settled {
        ownership: DisplayOwnership,
        direct_scanout_eligible: bool,
    },
    ExhaustedAdvisoryOnly,
}

/// Classification of a PipeWire output sink for deterministic post-wake recovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AudioSinkClass {
    InternalSpeaker,
    HeadphoneJack,
    UsbOrDock,
    HdmiOrDp,
    Bluetooth,
    NullOrDummy,
}

impl AudioSinkClass {
    pub(crate) const fn is_real_output(self) -> bool {
        !matches!(self, Self::NullOrDummy)
    }

    pub(crate) const fn is_external(self) -> bool {
        matches!(self, Self::UsbOrDock | Self::HdmiOrDp | Self::Bluetooth)
    }

    const fn fallback_priority(self) -> u8 {
        match self {
            Self::HeadphoneJack => 5,
            Self::UsbOrDock => 4,
            Self::HdmiOrDp => 3,
            Self::Bluetooth => 2,
            Self::InternalSpeaker => 1,
            Self::NullOrDummy => 0,
        }
    }
}

/// Snapshot of a single PipeWire audio sink.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AudioSinkInfo {
    pub node_id: u32,
    pub name: String,
    pub class: AudioSinkClass,
    pub available: bool,
}

/// Read-only PipeWire sink inventory observed during post-wake audio recovery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AudioWakeProbe {
    pub pipewire_connected: bool,
    pub enumeration_epoch: u64,
    pub default_sink: Option<AudioSinkInfo>,
    pub available_sinks: Vec<AudioSinkInfo>,
}

/// Why post-wake PipeWire recovery requested a default-sink switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AudioSwitchReason {
    PreferredSinkReenumerated,
    FallbackFromNullOrMissingSink,
}

/// Bounded post-wake PipeWire reconciliation step (never stalls wake).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AudioWakeStep {
    Wait(Duration),
    SelectDefaultSink {
        node_id: u32,
        name: String,
        reason: AudioSwitchReason,
        next_wait: Duration,
    },
    Settled {
        node_id: u32,
        name: String,
    },
    ExhaustedNoStall,
}

/// Summary of held buttons and chord latches cleared at a sleep/wake boundary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ControllerSleepReset {
    pub cleared_buttons_mask: u32,
    pub disarmed_chord: bool,
    pub awaiting_release_mask: u32,
}

/// Post-sleep filtered controller state guaranteeing zero stuck keys and zero
/// phantom Guide chords across suspend/wake boundaries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FilteredControllerInput {
    pub effective_held_mask: u32,
    pub fresh_presses_mask: u32,
    pub guide_chord_buttons: u32,
    pub suppressed_mask: u32,
}

/// Physical/virtual transport of a connected controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PadTransport {
    BuiltIn,
    InputPlumber,
    Usb,
    Bluetooth,
}

/// One controller observed during post-wake re-enumeration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PadDeviceSnapshot {
    pub device_id: String,
    pub transport: PadTransport,
    pub connected: bool,
}

/// Deterministic slot binding preserved across suspend/wake reconnection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PadSlotBinding {
    pub slot: u8,
    pub device_id: String,
    pub transport: PadTransport,
}

/// Bounded post-wake controller re-bind step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PadRebindStep {
    Wait(Duration),
    Rebind {
        refresh: PadRefreshAction,
        bindings: Vec<PadSlotBinding>,
        next_wait: Duration,
    },
    Settled {
        bindings: Vec<PadSlotBinding>,
    },
    Exhausted {
        bindings: Vec<PadSlotBinding>,
    },
}

/// Lifecycle state of a tracked download across suspend/wake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DownloadTransferState {
    Active,
    PausedByUser,
    SuspendedForSleep,
    Queued,
    Done,
    Failed,
}

/// Download checkpoint tracked across sleep/wake so verified chunks and queue
/// order are never corrupted or duplicated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DownloadEntry {
    pub app_id: AppId,
    pub state: DownloadTransferState,
    pub verified_chunks: u64,
    pub verified_bytes: u64,
    pub total_bytes: u64,
    pub in_flight_unverified_chunks: u64,
}

/// Deterministic download recovery action after post-wake Wi-Fi/Steam reconnect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DownloadWakeAction {
    WaitForNetwork,
    ResumeDownload {
        app_id: AppId,
        verified_chunks: u64,
        verified_bytes: u64,
        queue_order: Vec<AppId>,
    },
    DeferredOffline {
        interrupted_apps: Vec<AppId>,
        queue_order: Vec<AppId>,
    },
    NoOp,
}

/// Why a game launch request is blocked by the running-game guard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaunchBlockReason {
    SystemSleeping,
    ReconciliationPending,
    GameSurvivedSuspend,
    AlreadyRunning,
}

/// Guard decision preventing duplicate game launches across wake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GameLaunchDecision {
    Allow,
    Block {
        active_app: Option<AppId>,
        reason: LaunchBlockReason,
    },
}

/// Save/Cloud sync eligibility guard preventing active save corruption across wake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SaveSyncEligibility {
    BlockedWhileSleeping,
    BlockedWhileGameActive { app_id: Option<AppId> },
    SafeToSync,
}

/// Target Aurora view/focus after reconciling a pre-sleep game on wake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RestoreDestination {
    KeepGameFocused { app_id: Option<AppId> },
    AuroraGameDetail { app_id: AppId },
    AuroraHome,
    AuroraDesktop,
}

/// How to refresh InputPlumber / SDL gamepad enumeration after wake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PadRefreshAction {
    None,
    /// No game is running: safe to trigger a full SDL3 gamepad subsystem rescan
    /// + InputPlumber inventory refresh without tearing down active virtual pads.
    FullRescan,
    /// A game survived suspend: keep virtual pads intact, rely on InputPlumber
    /// bridge `RESYNC` and read-only live pad inventory updates.
    LiveResyncOnly,
}

/// Result of reconciling pre-sleep activity against post-wake reality.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GameReconciliation {
    BigPictureActive,
    DesktopActive,
    GameSurvived { app_id: Option<AppId> },
    GameExitedRestoreBigPicture { app_id: Option<AppId> },
    GameExitedRestoreDesktop { app_id: Option<AppId> },
}

/// Effects returned when entering `PrepareForSleep(true)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SleepEffects {
    pub snapshot: PreSleepSnapshot,
    pub pause_network_popups: bool,
    pub display: DisplayRecoveryPlan,
}

/// Effects returned on `PrepareForSleep(false)` (or post-gap reconnect).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WakeEffects {
    pub snapshot: PreSleepSnapshot,
    pub reconciliation: GameReconciliation,
    pub display: DisplayRecoveryPlan,
    pub pad_refresh: PadRefreshAction,
    pub restore_bigpicture_focus: bool,
    pub reconnect_grace_started: bool,
    pub overtook_prepare: bool,
}

/// Emitted when a game that was still reported alive right at wake exits
/// cleanly during the bounded post-wake reconciliation window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DelayedGameExit {
    pub app_id: Option<AppId>,
    pub restore_bigpicture_focus: bool,
    pub pad_refresh: PadRefreshAction,
}

/// A saved-login `ConnectionError` held back while transient network error
/// popups are paused during sleep / post-wake reconnect grace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DeferredConnectionError {
    pub account: String,
    pub message: String,
    pub offline_ready: bool,
}

/// Non-blocking step returned by [`Recovery::tick_reconnect`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReconnectTick {
    /// Still inside the grace window; schedule a repaint after this delay.
    Wait(Duration),
    /// Default route settled; trigger a non-blocking reconnect (`Command::GoOnline`
    /// or `auto_login_saved`) and schedule the next check after `next_wait`.
    TriggerReconnect { attempt: usize, next_wait: Duration },
    /// Steam link is healthy (or user prefers offline mode); grace window ended.
    Resolved,
    /// Grace window budget or retry cap exhausted; unpause error popups and
    /// surface any deferred `ConnectionError`.
    Exhausted {
        deferred_connection_error: Option<DeferredConnectionError>,
    },
}

/// Auth rejections, credential errors, and local file/game errors are never
/// treated as transient, even inside the boot / post-wake grace windows.
fn is_non_transient_error(lower: &str) -> bool {
    [
        "access denied",
        "invalid password",
        "steam guard",
        "account logon denied",
        "permission denied",
        "no saved sign-in",
        "no saved login",
        "revoked",
        "close the game",
        "already running",
        "not enough",
    ]
    .into_iter()
    .any(|non_transient| lower.contains(non_transient))
}

/// TLS certificate time-validity / verification failures caused by a stale
/// pre-NTP RTC on cold boot or shortly after wake. Certificate validation stays
/// strict; callers only retry the whole connection inside their bounded grace.
fn is_tls_clock_skew_lower(lower: &str) -> bool {
    if !(lower.contains("tls") || lower.contains("certificate")) {
        return false;
    }
    [
        "tlsfailure",
        "tls failure",
        "tls error: certificate",
        "certificate verify failed",
        "certificate is not valid",
        "certificate not valid",
        "certificate has expired",
        "certificate expired",
        "certificate is not yet valid",
        "certificate not yet valid",
        "invalid peer certificate: expired",
        "invalid peer certificate: notvalidyet",
        "notvalidyet",
        "not yet valid",
    ]
    .into_iter()
    .any(|needle| lower.contains(needle))
}

/// True only for TLS certificate clock-skew / verify failures (never auth or
/// credential errors), so callers may retry them inside their bounded grace.
pub(crate) fn is_transient_tls_clock_skew_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    !is_non_transient_error(&lower) && is_tls_clock_skew_lower(&lower)
}

/// Transient network / DNS error classification reusing the same discipline as
/// `client::session::is_transient_dns_or_network_message`, plus bounded
/// cold-boot / post-wake TLS certificate clock-skew failures.
///
/// Auth rejections, credential errors, and local file/game errors return `false`
/// so they are never silently swallowed.
pub(crate) fn is_transient_network_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    if is_non_transient_error(&lower) {
        return false;
    }
    if is_tls_clock_skew_lower(&lower) {
        return true;
    }
    [
        "failed to lookup address information",
        "no address associated with hostname",
        "temporary failure in name resolution",
        "name or service not known",
        "nodename nor servname provided",
        "no such host is known",
        "dns error",
        "network is unreachable",
        "network is down",
        "host is unreachable",
        "no route to host",
        "cannot assign requested address",
        "connection reset",
        "connection refused",
        "connection aborted",
        "timed out",
        "timeout",
        "disconnected",
        "broken pipe",
        "steam is offline",
        "couldn't connect to steam",
        "connection to steam lost",
        "server closed the connection",
        "no servers",
        "service unavailable",
    ]
    .into_iter()
    .any(|needle| lower.contains(needle))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Awake,
    Sleeping,
    WakeGrace,
}

#[derive(Clone, Copy, Debug)]
struct PendingReconcile {
    snapshot: PreSleepSnapshot,
    deadline: Instant,
}

#[derive(Clone, Debug)]
struct ReconnectGrace {
    deadline: Instant,
    settle_deadline: Instant,
    next_action_at: Instant,
    route_probes: usize,
    seen_route: bool,
    route_settled: bool,
    saw_disconnect: bool,
    attempt: usize,
    backoffs: &'static [Duration],
    max_retries: usize,
}

impl ReconnectGrace {
    fn new(now: Instant, already_disconnected: bool) -> Self {
        Self::with_schedule(
            now,
            already_disconnected,
            RECONNECT_GRACE_BUDGET,
            ONLINE_SETTLE_GRACE,
            RECONNECT_BACKOFFS,
            MAX_RECONNECT_RETRIES,
        )
    }

    fn with_schedule(
        now: Instant,
        already_disconnected: bool,
        budget: Duration,
        settle_grace: Duration,
        backoffs: &'static [Duration],
        max_retries: usize,
    ) -> Self {
        Self {
            deadline: now + budget,
            settle_deadline: now + settle_grace.min(budget),
            next_action_at: now,
            route_probes: 0,
            seen_route: false,
            route_settled: false,
            saw_disconnect: already_disconnected,
            attempt: 0,
            backoffs,
            max_retries,
        }
    }

    fn note_disconnect(&mut self) {
        self.saw_disconnect = true;
    }

    fn step(
        &mut self,
        now: Instant,
        route_ready: impl FnOnce() -> bool,
        is_online: bool,
        is_reconnecting: bool,
        wants_offline: bool,
    ) -> ReconnectStep {
        if wants_offline {
            return ReconnectStep::Resolved;
        }
        if is_reconnecting {
            self.saw_disconnect = true;
        }
        if is_online {
            if self.saw_disconnect || self.attempt > 0 {
                return ReconnectStep::Resolved;
            }
            let settle_end = self.settle_deadline.min(self.deadline);
            if now >= settle_end {
                return ReconnectStep::Resolved;
            }
            return ReconnectStep::Wait(
                settle_end
                    .saturating_duration_since(now)
                    .min(ROUTE_POLL_INTERVAL * 2),
            );
        }

        // Not online: wait for route settling, then run bounded reconnect triggers.
        self.saw_disconnect = true;
        if now >= self.deadline {
            return ReconnectStep::Exhausted;
        }
        if now < self.next_action_at {
            return ReconnectStep::Wait(
                self.next_action_at
                    .min(self.deadline)
                    .saturating_duration_since(now),
            );
        }

        if !self.route_settled {
            let ready = route_ready();
            self.route_probes += 1;
            if ready && self.seen_route {
                self.route_settled = true;
            } else {
                self.seen_route = ready;
                self.next_action_at =
                    now + fast_then_steady_interval(self.route_probes, ROUTE_POLL_INTERVAL);
                return ReconnectStep::Wait(
                    self.next_action_at
                        .min(self.deadline)
                        .saturating_duration_since(now),
                );
            }
        } else if !route_ready() {
            // Route disappeared again between retries; wait for it to re-settle
            // without burning a retry slot (still bounded by `self.deadline`).
            self.route_probes += 1;
            self.route_settled = false;
            self.seen_route = false;
            self.next_action_at =
                now + fast_then_steady_interval(self.route_probes, ROUTE_POLL_INTERVAL);
            return ReconnectStep::Wait(
                self.next_action_at
                    .min(self.deadline)
                    .saturating_duration_since(now),
            );
        }

        if self.attempt >= self.max_retries {
            return ReconnectStep::Exhausted;
        }
        let step = self
            .backoffs
            .get(self.attempt)
            .or_else(|| self.backoffs.last())
            .copied()
            .unwrap_or(Duration::from_secs(2));
        self.attempt += 1;
        let next = (now + step).min(self.deadline);
        self.next_action_at = next;
        ReconnectStep::TriggerReconnect {
            attempt: self.attempt,
            next_wait: next.saturating_duration_since(now),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReconnectStep {
    Wait(Duration),
    TriggerReconnect { attempt: usize, next_wait: Duration },
    Resolved,
    Exhausted,
}

#[derive(Clone, Copy, Debug)]
struct DisplayWakeReconciler {
    ownership: DisplayOwnership,
    deadline: Instant,
    next_probe_at: Instant,
    probes: usize,
    focus_restore_emitted: bool,
}

impl DisplayWakeReconciler {
    fn new(now: Instant, ownership: DisplayOwnership) -> Self {
        Self {
            ownership,
            deadline: now + DISPLAY_VERIFY_BUDGET,
            next_probe_at: now,
            probes: 0,
            focus_restore_emitted: false,
        }
    }

    fn step(
        &mut self,
        now: Instant,
        probe: impl FnOnce() -> CompositorWakeProbe,
    ) -> DisplayWakeStep {
        if now >= self.deadline || self.probes >= MAX_DISPLAY_VERIFY_PROBES {
            return DisplayWakeStep::ExhaustedAdvisoryOnly;
        }
        if now < self.next_probe_at {
            return DisplayWakeStep::Wait(
                self.next_probe_at
                    .min(self.deadline)
                    .saturating_duration_since(now),
            );
        }

        let sample = probe();
        self.probes += 1;
        self.next_probe_at =
            now + fast_then_steady_interval(self.probes, DISPLAY_VERIFY_INTERVAL);

        if !sample.compositor_connected
            || !sample.drm_connector_ready
            || !sample.active_output_powered
        {
            if self.probes >= MAX_DISPLAY_VERIFY_PROBES || now >= self.deadline {
                return DisplayWakeStep::ExhaustedAdvisoryOnly;
            }
            return DisplayWakeStep::Wait(
                self.next_probe_at
                    .min(self.deadline)
                    .saturating_duration_since(now),
            );
        }

        match self.ownership {
            DisplayOwnership::GameFullscreen { app_id, .. } => {
                DisplayWakeStep::PreserveGameFocus {
                    app_id,
                    direct_scanout_eligible: sample.direct_scanout_eligible,
                }
            }
            DisplayOwnership::AuroraBigPicture {
                preserve_fullscreen,
            } => {
                let need_fullscreen = preserve_fullscreen && !sample.aurora_fullscreen;
                let need_restore =
                    !sample.aurora_focused || need_fullscreen || sample.duplicate_fullscreen_windows;
                if need_restore && !self.focus_restore_emitted {
                    self.focus_restore_emitted = true;
                    DisplayWakeStep::RestoreAuroraFocus {
                        restore_fullscreen: need_fullscreen,
                        deduplicate_fullscreen: sample.duplicate_fullscreen_windows,
                    }
                } else if need_restore {
                    if self.probes >= MAX_DISPLAY_VERIFY_PROBES || now >= self.deadline {
                        DisplayWakeStep::ExhaustedAdvisoryOnly
                    } else {
                        DisplayWakeStep::Wait(
                            self.next_probe_at
                                .min(self.deadline)
                                .saturating_duration_since(now),
                        )
                    }
                } else {
                    DisplayWakeStep::Settled {
                        ownership: self.ownership,
                        direct_scanout_eligible: sample.direct_scanout_eligible,
                    }
                }
            }
            DisplayOwnership::AuroraDesktop => {
                let need_restore = !sample.aurora_focused || sample.duplicate_fullscreen_windows;
                if need_restore && !self.focus_restore_emitted {
                    self.focus_restore_emitted = true;
                    DisplayWakeStep::RestoreAuroraFocus {
                        restore_fullscreen: false,
                        deduplicate_fullscreen: sample.duplicate_fullscreen_windows,
                    }
                } else if need_restore {
                    if self.probes >= MAX_DISPLAY_VERIFY_PROBES || now >= self.deadline {
                        DisplayWakeStep::ExhaustedAdvisoryOnly
                    } else {
                        DisplayWakeStep::Wait(
                            self.next_probe_at
                                .min(self.deadline)
                                .saturating_duration_since(now),
                        )
                    }
                } else {
                    DisplayWakeStep::Settled {
                        ownership: self.ownership,
                        direct_scanout_eligible: sample.direct_scanout_eligible,
                    }
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
struct AudioWakeReconciler {
    preferred_sink: Option<AudioSinkInfo>,
    pre_sleep_epoch: u64,
    reenumeration_detected: bool,
    external_grace_until: Instant,
    deadline: Instant,
    next_probe_at: Instant,
    probes: usize,
    attempts: usize,
}

impl AudioWakeReconciler {
    fn new(now: Instant, preferred_sink: Option<AudioSinkInfo>, pre_sleep_epoch: u64) -> Self {
        Self {
            preferred_sink,
            pre_sleep_epoch,
            reenumeration_detected: false,
            external_grace_until: now + AUDIO_EXTERNAL_RECONNECT_GRACE.min(AUDIO_SETTLE_BUDGET),
            deadline: now + AUDIO_SETTLE_BUDGET,
            next_probe_at: now,
            probes: 0,
            attempts: 0,
        }
    }

    fn best_real_sink(sinks: &[AudioSinkInfo]) -> Option<&AudioSinkInfo> {
        sinks
            .iter()
            .filter(|s| s.available && s.class.is_real_output())
            .max_by(|a, b| {
                a.class
                    .fallback_priority()
                    .cmp(&b.class.fallback_priority())
                    .then_with(|| b.node_id.cmp(&a.node_id))
            })
    }

    fn step(&mut self, now: Instant, probe: impl FnOnce() -> AudioWakeProbe) -> (AudioWakeStep, Option<u64>) {
        if now >= self.deadline {
            return (AudioWakeStep::ExhaustedNoStall, None);
        }
        if now < self.next_probe_at {
            return (
                AudioWakeStep::Wait(
                    self.next_probe_at
                        .min(self.deadline)
                        .saturating_duration_since(now),
                ),
                None,
            );
        }

        let sample = probe();
        let observed_epoch = sample.enumeration_epoch;
        if observed_epoch != self.pre_sleep_epoch {
            self.reenumeration_detected = true;
        }
        self.probes += 1;
        self.next_probe_at = now + fast_then_steady_interval(self.probes, AUDIO_POLL_INTERVAL);
        if !sample.pipewire_connected {
            return (
                AudioWakeStep::Wait(
                    self.next_probe_at
                        .min(self.deadline)
                        .saturating_duration_since(now),
                ),
                Some(observed_epoch),
            );
        }

        if let Some(pref) = self
            .preferred_sink
            .as_ref()
            .filter(|s| s.class.is_real_output())
        {
            if let Some(live_pref) = sample
                .available_sinks
                .iter()
                .find(|s| s.available && s.class.is_real_output() && s.name == pref.name)
            {
                if live_pref.node_id != pref.node_id {
                    self.reenumeration_detected = true;
                }
                let already_default = sample.default_sink.as_ref().is_some_and(|d| {
                    d.available
                        && d.class.is_real_output()
                        && d.name == live_pref.name
                        && d.node_id == live_pref.node_id
                });
                if already_default {
                    return (
                        AudioWakeStep::Settled {
                            node_id: live_pref.node_id,
                            name: live_pref.name.clone(),
                        },
                        Some(observed_epoch),
                    );
                }
                if self.attempts >= MAX_AUDIO_RECOVERY_ATTEMPTS {
                    return (AudioWakeStep::ExhaustedNoStall, Some(observed_epoch));
                }
                self.attempts += 1;
                let next_wait = self
                    .next_probe_at
                    .min(self.deadline)
                    .saturating_duration_since(now);
                return (
                    AudioWakeStep::SelectDefaultSink {
                        node_id: live_pref.node_id,
                        name: live_pref.name.clone(),
                        reason: AudioSwitchReason::PreferredSinkReenumerated,
                        next_wait,
                    },
                    Some(observed_epoch),
                );
            }
            if pref.class.is_external() && now < self.external_grace_until {
                return (
                    AudioWakeStep::Wait(
                        self.next_probe_at
                            .min(self.external_grace_until)
                            .min(self.deadline)
                            .saturating_duration_since(now),
                    ),
                    Some(observed_epoch),
                );
            }
        }

        if let Some(default) = sample
            .default_sink
            .as_ref()
            .filter(|d| d.available && d.class.is_real_output())
        {
            if let Some(reenumerated) = sample.available_sinks.iter().find(|s| {
                s.available
                    && s.class.is_real_output()
                    && s.name == default.name
                    && s.node_id != default.node_id
            }) {
                self.reenumeration_detected = true;
                if self.attempts >= MAX_AUDIO_RECOVERY_ATTEMPTS {
                    return (AudioWakeStep::ExhaustedNoStall, Some(observed_epoch));
                }
                self.attempts += 1;
                let next_wait = self
                    .next_probe_at
                    .min(self.deadline)
                    .saturating_duration_since(now);
                return (
                    AudioWakeStep::SelectDefaultSink {
                        node_id: reenumerated.node_id,
                        name: reenumerated.name.clone(),
                        reason: AudioSwitchReason::PreferredSinkReenumerated,
                        next_wait,
                    },
                    Some(observed_epoch),
                );
            }
            return (
                AudioWakeStep::Settled {
                    node_id: default.node_id,
                    name: default.name.clone(),
                },
                Some(observed_epoch),
            );
        }

        if let Some(best) = Self::best_real_sink(&sample.available_sinks) {
            if self.attempts >= MAX_AUDIO_RECOVERY_ATTEMPTS {
                return (AudioWakeStep::ExhaustedNoStall, Some(observed_epoch));
            }
            self.attempts += 1;
            let next_wait = self
                .next_probe_at
                .min(self.deadline)
                .saturating_duration_since(now);
            return (
                AudioWakeStep::SelectDefaultSink {
                    node_id: best.node_id,
                    name: best.name.clone(),
                    reason: AudioSwitchReason::FallbackFromNullOrMissingSink,
                    next_wait,
                },
                Some(observed_epoch),
            );
        }

        (
            AudioWakeStep::Wait(
                self.next_probe_at
                    .min(self.deadline)
                    .saturating_duration_since(now),
            ),
            Some(observed_epoch),
        )
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct ControllerGuard {
    effective_held_mask: u32,
    awaiting_release_mask: u32,
    guide_chord_armed: bool,
    last_reset: ControllerSleepReset,
}

impl ControllerGuard {
    fn clear_for_sleep_entry(&mut self) -> ControllerSleepReset {
        let cleared = self.effective_held_mask;
        let disarmed = self.guide_chord_armed;
        self.awaiting_release_mask |= cleared;
        self.effective_held_mask = 0;
        self.guide_chord_armed = false;
        let reset = ControllerSleepReset {
            cleared_buttons_mask: cleared,
            disarmed_chord: disarmed,
            awaiting_release_mask: self.awaiting_release_mask,
        };
        self.last_reset = reset;
        reset
    }

    fn clear_for_wake_boundary(&mut self, fresh_cycle: bool) -> ControllerSleepReset {
        let cleared = self.effective_held_mask;
        let disarmed = self.guide_chord_armed;
        self.awaiting_release_mask |= cleared;
        self.effective_held_mask = 0;
        self.guide_chord_armed = false;
        let reset = if fresh_cycle {
            ControllerSleepReset {
                cleared_buttons_mask: cleared,
                disarmed_chord: disarmed,
                awaiting_release_mask: self.awaiting_release_mask,
            }
        } else {
            ControllerSleepReset {
                cleared_buttons_mask: self.last_reset.cleared_buttons_mask | cleared,
                disarmed_chord: self.last_reset.disarmed_chord || disarmed,
                awaiting_release_mask: self.awaiting_release_mask,
            }
        };
        self.last_reset = reset;
        reset
    }

    fn observe(&mut self, raw_held_mask: u32, sleeping: bool) -> FilteredControllerInput {
        if sleeping {
            self.awaiting_release_mask |= raw_held_mask | self.effective_held_mask;
            self.effective_held_mask = 0;
            self.guide_chord_armed = false;
            return FilteredControllerInput {
                effective_held_mask: 0,
                fresh_presses_mask: 0,
                guide_chord_buttons: 0,
                suppressed_mask: raw_held_mask & self.awaiting_release_mask,
            };
        }

        // Release barrier lifts per-button only after a clean physical release.
        self.awaiting_release_mask &= raw_held_mask;
        let suppressed = raw_held_mask & self.awaiting_release_mask;
        let allowed = raw_held_mask & !self.awaiting_release_mask;
        let fresh_presses = allowed & !self.effective_held_mask;
        self.effective_held_mask = allowed;

        if fresh_presses & BTN_GUIDE != 0 {
            self.guide_chord_armed = true;
        }
        if allowed & BTN_GUIDE == 0 {
            self.guide_chord_armed = false;
        }
        let guide_chord_buttons = if self.guide_chord_armed && (allowed & BTN_GUIDE != 0) {
            fresh_presses & !BTN_GUIDE
        } else {
            0
        };

        FilteredControllerInput {
            effective_held_mask: allowed,
            fresh_presses_mask: fresh_presses,
            guide_chord_buttons,
            suppressed_mask: suppressed,
        }
    }
}

fn assign_pad_slots(
    previous: &[PadSlotBinding],
    observed: &[PadDeviceSnapshot],
) -> Vec<PadSlotBinding> {
    let mut connected: Vec<&PadDeviceSnapshot> = Vec::new();
    for pad in observed {
        if pad.connected && !connected.iter().any(|p| p.device_id == pad.device_id) {
            connected.push(pad);
        }
    }
    let mut bindings: Vec<PadSlotBinding> = Vec::new();
    let mut unmatched: Vec<&PadDeviceSnapshot> = Vec::new();
    for pad in connected {
        if let Some(prev) = previous.iter().find(|b| b.device_id == pad.device_id) {
            bindings.push(PadSlotBinding {
                slot: prev.slot,
                device_id: pad.device_id.clone(),
                transport: pad.transport,
            });
        } else {
            unmatched.push(pad);
        }
    }
    for pad in unmatched {
        let slot = (0u8..=u8::MAX)
            .find(|candidate| !bindings.iter().any(|b| b.slot == *candidate))
            .unwrap_or(u8::MAX);
        bindings.push(PadSlotBinding {
            slot,
            device_id: pad.device_id.clone(),
            transport: pad.transport,
        });
    }
    bindings.sort_by_key(|b| b.slot);
    bindings
}

#[derive(Clone, Debug)]
struct PadRebindReconciler {
    pre_sleep_bindings: Vec<PadSlotBinding>,
    last_bindings: Vec<PadSlotBinding>,
    deadline: Instant,
    next_probe_at: Instant,
    probes: usize,
    attempts: usize,
}

impl PadRebindReconciler {
    fn new(now: Instant, pre_sleep_bindings: Vec<PadSlotBinding>) -> Self {
        Self {
            pre_sleep_bindings,
            last_bindings: Vec::new(),
            deadline: now + PAD_REBIND_BUDGET,
            next_probe_at: now,
            probes: 0,
            attempts: 0,
        }
    }

    fn step(
        &mut self,
        now: Instant,
        game_running: bool,
        demo: bool,
        observed: impl FnOnce() -> Vec<PadDeviceSnapshot>,
    ) -> PadRebindStep {
        if now >= self.deadline {
            return PadRebindStep::Exhausted {
                bindings: self.last_bindings.clone(),
            };
        }
        if now < self.next_probe_at {
            return PadRebindStep::Wait(
                self.next_probe_at
                    .min(self.deadline)
                    .saturating_duration_since(now),
            );
        }

        let sample = observed();
        self.probes += 1;
        self.next_probe_at = now + fast_then_steady_interval(self.probes, PAD_POLL_INTERVAL);
        let bindings = assign_pad_slots(&self.pre_sleep_bindings, &sample);
        self.last_bindings = bindings.clone();

        let all_expected_present = self
            .pre_sleep_bindings
            .iter()
            .all(|prev| bindings.iter().any(|cur| cur.device_id == prev.device_id));
        if all_expected_present {
            return PadRebindStep::Settled { bindings };
        }

        let refresh = if demo {
            PadRefreshAction::None
        } else if game_running {
            PadRefreshAction::LiveResyncOnly
        } else {
            PadRefreshAction::FullRescan
        };

        let next_wait = self
            .next_probe_at
            .min(self.deadline)
            .saturating_duration_since(now);
        if self.attempts < MAX_PAD_RESCAN_ATTEMPTS {
            self.attempts += 1;
            PadRebindStep::Rebind {
                refresh,
                bindings,
                next_wait,
            }
        } else {
            PadRebindStep::Wait(next_wait)
        }
    }
}

/// Stateful suspend/resume recovery coordinator owned by `SteamApp`.
#[derive(Default, Debug)]
pub(crate) struct Recovery {
    phase: Phase,
    last_awake: Option<PreSleepSnapshot>,
    pre_sleep: Option<PreSleepSnapshot>,
    pending_reconcile: Option<PendingReconcile>,
    reconnect: Option<ReconnectGrace>,
    deferred_connection_error: Option<DeferredConnectionError>,
    suppressed_network_popups: usize,
    dpms_toggles: usize,
    blocked_dpms_attempts: usize,
    display_ownership: DisplayOwnership,
    display_wake: Option<DisplayWakeReconciler>,
    preferred_audio_sink: Option<AudioSinkInfo>,
    last_audio_epoch: u64,
    audio_reenumeration_detected: bool,
    audio_wake: Option<AudioWakeReconciler>,
    controller: ControllerGuard,
    pad_bindings: Vec<PadSlotBinding>,
    pad_rebind: Option<PadRebindReconciler>,
    downloads: Vec<DownloadEntry>,
    downloads_resume_dispatched: bool,
    game_survived_suspend: bool,
    survived_app_id: Option<AppId>,
    wake_epoch: u64,
    last_wake_at: Option<Instant>,
}

impl Recovery {
    /// Keep the latest awake activity fresh so that even if the kernel freezes
    /// the UI thread across a `PrepareForSleep(true)` -> `PrepareForSleep(false)`
    /// pair, wake reconciliation still knows whether a game was running.
    pub(crate) fn observe_awake(&mut self, snapshot: PreSleepSnapshot) {
        if self.phase != Phase::Sleeping && self.pending_reconcile.is_none() {
            self.last_awake = Some(snapshot);
            if !snapshot.activity.game_running() {
                self.game_survived_suspend = false;
                self.survived_app_id = None;
            }
        }
    }

    /// Record the current preferred PipeWire default sink while awake.
    pub(crate) fn observe_audio_sink(&mut self, sink: AudioSinkInfo, enumeration_epoch: u64) {
        if self.phase != Phase::Sleeping {
            if sink.available && sink.class.is_real_output() {
                self.preferred_audio_sink = Some(sink);
            }
            self.last_audio_epoch = enumeration_epoch;
        }
    }

    /// Record currently connected controller inventory while awake so post-wake
    /// reconnection preserves slot bindings cleanly.
    pub(crate) fn observe_connected_pads(&mut self, pads: &[PadDeviceSnapshot]) {
        if self.phase != Phase::Sleeping {
            self.pad_bindings = assign_pad_slots(&self.pad_bindings, pads);
        }
    }

    /// Filter controller button state across sleep boundaries to guarantee zero
    /// stuck held buttons and zero phantom Guide chords on wake.
    pub(crate) fn observe_controller_input(
        &mut self,
        raw_held_mask: u32,
    ) -> FilteredControllerInput {
        self.controller
            .observe(raw_held_mask, self.phase == Phase::Sleeping)
    }

    /// Track active/queued downloads while awake, deduplicating by `app_id`,
    /// preserving queue order, and never regressing verified chunk progress.
    pub(crate) fn observe_downloads(&mut self, entries: Vec<DownloadEntry>) {
        if self.phase == Phase::Sleeping {
            return;
        }
        let mut next: Vec<DownloadEntry> = Vec::with_capacity(entries.len());
        for mut entry in entries {
            if next.iter().any(|existing| existing.app_id == entry.app_id) {
                continue;
            }
            if let Some(prev) = self.downloads.iter().find(|d| d.app_id == entry.app_id) {
                entry.verified_chunks = entry.verified_chunks.max(prev.verified_chunks);
                entry.verified_bytes = entry.verified_bytes.max(prev.verified_bytes);
            }
            next.push(entry);
        }
        self.downloads = next;
        self.downloads_resume_dispatched = false;
    }

    fn suspend_active_downloads(&mut self) {
        for entry in &mut self.downloads {
            entry.in_flight_unverified_chunks = 0;
            if entry.state == DownloadTransferState::Active {
                entry.state = DownloadTransferState::SuspendedForSleep;
            }
        }
        self.downloads_resume_dispatched = false;
    }

    /// Handle `logind` `PrepareForSleep(true)`.
    pub(crate) fn on_prepare_for_sleep(&mut self, current: PreSleepSnapshot) -> SleepEffects {
        self.phase = Phase::Sleeping;
        self.pre_sleep = Some(current);
        self.last_awake = Some(current);
        self.pending_reconcile = None;
        self.reconnect = None;
        self.deferred_connection_error = None;
        self.display_wake = None;
        self.audio_wake = None;
        self.pad_rebind = None;
        self.last_wake_at = None;
        self.game_survived_suspend = false;
        self.survived_app_id = None;
        self.audio_reenumeration_detected = false;
        self.controller.clear_for_sleep_entry();
        self.suspend_active_downloads();
        SleepEffects {
            snapshot: current,
            pause_network_popups: true,
            display: DisplayRecoveryPlan::before_sleep(),
        }
    }

    /// Handle `logind` `PrepareForSleep(false)`.
    pub(crate) fn on_wake(
        &mut self,
        now: Instant,
        current: CurrentState,
        overtook_prepare: bool,
    ) -> WakeEffects {
        self.finish_wake(now, current, overtook_prepare)
    }

    /// Handle `Action::Reconnected` after a `logind` observation gap.
    pub(crate) fn on_reconnected(&mut self, now: Instant, current: CurrentState) -> WakeEffects {
        self.finish_wake(now, current, false)
    }

    /// Handle `Action::MonitorLost`. Never leaves popups paused indefinitely,
    /// always clears held input latches, and never infers a wake-up or DPMS change.
    pub(crate) fn on_monitor_lost(&mut self) {
        self.controller.clear_for_sleep_entry();
        if self.phase == Phase::Sleeping {
            self.phase = Phase::Awake;
        }
    }

    fn finish_wake(
        &mut self,
        now: Instant,
        current: CurrentState,
        overtook_prepare: bool,
    ) -> WakeEffects {
        let had_prepare = self.pre_sleep.is_some();
        self.wake_epoch = self.wake_epoch.saturating_add(1);
        self.last_wake_at = Some(now);
        self.controller
            .clear_for_wake_boundary(overtook_prepare || !had_prepare);
        self.suspend_active_downloads();

        let snapshot = self
            .pre_sleep
            .take()
            .or(self.last_awake)
            .unwrap_or_else(|| current.as_snapshot());
        let game_running_now = current.game_running();

        let (reconciliation, pad_refresh, restore_bigpicture_focus) = match snapshot.activity {
            PreSleepActivity::GameRunning { app_id, .. } => {
                if game_running_now {
                    self.pending_reconcile = Some(PendingReconcile {
                        snapshot,
                        deadline: now + GAME_RECONCILE_WINDOW,
                    });
                    self.game_survived_suspend = true;
                    self.survived_app_id = app_id;
                    (
                        GameReconciliation::GameSurvived { app_id },
                        PadRefreshAction::LiveResyncOnly,
                        false,
                    )
                } else {
                    self.pending_reconcile = None;
                    self.game_survived_suspend = false;
                    self.survived_app_id = None;
                    let rec = if snapshot.bigpicture_active {
                        GameReconciliation::GameExitedRestoreBigPicture { app_id }
                    } else {
                        GameReconciliation::GameExitedRestoreDesktop { app_id }
                    };
                    (
                        rec,
                        if current.demo {
                            PadRefreshAction::None
                        } else {
                            PadRefreshAction::FullRescan
                        },
                        snapshot.bigpicture_active,
                    )
                }
            }
            PreSleepActivity::BigPictureUi => {
                self.pending_reconcile = None;
                self.game_survived_suspend = false;
                self.survived_app_id = None;
                let pad_refresh = if current.demo {
                    PadRefreshAction::None
                } else if game_running_now {
                    PadRefreshAction::LiveResyncOnly
                } else {
                    PadRefreshAction::FullRescan
                };
                (
                    GameReconciliation::BigPictureActive,
                    pad_refresh,
                    !game_running_now && snapshot.bigpicture_active && current.launcher_hidden,
                )
            }
            PreSleepActivity::DesktopUi => {
                self.pending_reconcile = None;
                self.game_survived_suspend = false;
                self.survived_app_id = None;
                let pad_refresh = if current.demo {
                    PadRefreshAction::None
                } else if game_running_now {
                    PadRefreshAction::LiveResyncOnly
                } else {
                    PadRefreshAction::FullRescan
                };
                (GameReconciliation::DesktopActive, pad_refresh, false)
            }
        };

        self.display_ownership = match reconciliation {
            GameReconciliation::GameSurvived { app_id } => DisplayOwnership::GameFullscreen {
                app_id,
                preserve_direct_scanout: true,
            },
            GameReconciliation::BigPictureActive
            | GameReconciliation::GameExitedRestoreBigPicture { .. } => {
                if game_running_now {
                    DisplayOwnership::GameFullscreen {
                        app_id: current.playing_app.filter(|&id| id != 0),
                        preserve_direct_scanout: true,
                    }
                } else {
                    DisplayOwnership::AuroraBigPicture {
                        preserve_fullscreen: true,
                    }
                }
            }
            GameReconciliation::DesktopActive
            | GameReconciliation::GameExitedRestoreDesktop { .. } => {
                if game_running_now {
                    DisplayOwnership::GameFullscreen {
                        app_id: current.playing_app.filter(|&id| id != 0),
                        preserve_direct_scanout: true,
                    }
                } else {
                    DisplayOwnership::AuroraDesktop
                }
            }
        };
        self.display_wake = Some(DisplayWakeReconciler::new(now, self.display_ownership));
        self.audio_reenumeration_detected = false;
        self.audio_wake = Some(AudioWakeReconciler::new(
            now,
            self.preferred_audio_sink.clone(),
            self.last_audio_epoch,
        ));
        self.pad_rebind = Some(PadRebindReconciler::new(now, self.pad_bindings.clone()));

        let has_interrupted_download = self
            .downloads
            .iter()
            .any(|d| d.state == DownloadTransferState::SuspendedForSleep);
        let want_reconnect_grace = !current.demo
            && !current.wants_offline
            && !snapshot.wants_offline
            && (snapshot.was_online
                || current.is_reconnecting
                || has_interrupted_download
                || self.deferred_connection_error.is_some());
        if want_reconnect_grace {
            let already_disconnected = current.is_reconnecting
                || !current.is_online
                || self.deferred_connection_error.is_some();
            self.reconnect = Some(ReconnectGrace::new(now, already_disconnected));
            self.phase = Phase::WakeGrace;
        } else {
            self.reconnect = None;
            self.deferred_connection_error = None;
            self.phase = Phase::Awake;
        }

        // Sync `last_awake` with the post-wake reality when no game is running so a
        // rapid follow-up sleep-wake cycle cannot replay a stale `GameRunning` snapshot.
        if !game_running_now {
            self.last_awake = Some(current.as_snapshot());
        }

        WakeEffects {
            snapshot,
            reconciliation,
            display: DisplayRecoveryPlan::after_wake(),
            pad_refresh,
            restore_bigpicture_focus,
            reconnect_grace_started: want_reconnect_grace,
            overtook_prepare,
        }
    }

    /// Check whether a pre-sleep running game exited shortly after wake.
    pub(crate) fn tick_game_reconciliation(
        &mut self,
        now: Instant,
        current_game_running: bool,
        demo: bool,
    ) -> Option<DelayedGameExit> {
        let pending = self.pending_reconcile?;
        if !current_game_running {
            self.pending_reconcile = None;
            self.game_survived_suspend = false;
            self.survived_app_id = None;
            self.display_ownership = if pending.snapshot.bigpicture_active {
                DisplayOwnership::AuroraBigPicture {
                    preserve_fullscreen: true,
                }
            } else {
                DisplayOwnership::AuroraDesktop
            };
            self.display_wake = Some(DisplayWakeReconciler::new(now, self.display_ownership));
            return Some(DelayedGameExit {
                app_id: pending.snapshot.activity.app_id(),
                restore_bigpicture_focus: pending.snapshot.bigpicture_active,
                pad_refresh: if demo {
                    PadRefreshAction::None
                } else {
                    PadRefreshAction::FullRescan
                },
            });
        }
        if now >= pending.deadline {
            self.pending_reconcile = None;
        }
        None
    }

    /// Drive bounded read-only display/compositor wake verification (strictly zero-DPMS).
    pub(crate) fn tick_display_reconciliation(
        &mut self,
        now: Instant,
        probe: impl FnOnce() -> CompositorWakeProbe,
    ) -> Option<DisplayWakeStep> {
        let reconciler = self.display_wake.as_mut()?;
        let step = reconciler.step(now, probe);
        if matches!(
            step,
            DisplayWakeStep::PreserveGameFocus { .. }
                | DisplayWakeStep::Settled { .. }
                | DisplayWakeStep::ExhaustedAdvisoryOnly
        ) {
            self.display_wake = None;
        }
        Some(step)
    }

    /// Drive bounded post-wake PipeWire sink re-enumeration & default output recovery.
    pub(crate) fn tick_audio_reconciliation(
        &mut self,
        now: Instant,
        probe: impl FnOnce() -> AudioWakeProbe,
    ) -> Option<AudioWakeStep> {
        let reconciler = self.audio_wake.as_mut()?;
        let (step, observed_epoch) = reconciler.step(now, probe);
        if reconciler.reenumeration_detected {
            self.audio_reenumeration_detected = true;
        }
        if let Some(epoch) = observed_epoch {
            self.last_audio_epoch = epoch;
        }
        match &step {
            AudioWakeStep::Settled { .. } | AudioWakeStep::ExhaustedNoStall => {
                self.audio_wake = None;
            }
            AudioWakeStep::Wait(_) | AudioWakeStep::SelectDefaultSink { .. } => {}
        }
        Some(step)
    }

    pub(crate) fn audio_reenumeration_detected(&self) -> bool {
        self.audio_reenumeration_detected
    }

    /// Drive bounded post-wake InputPlumber / USB / Bluetooth controller re-bind.
    pub(crate) fn tick_pad_rebind(
        &mut self,
        now: Instant,
        game_running: bool,
        demo: bool,
        observed: impl FnOnce() -> Vec<PadDeviceSnapshot>,
    ) -> Option<PadRebindStep> {
        let reconciler = self.pad_rebind.as_mut()?;
        let step = reconciler.step(now, game_running, demo, observed);
        match &step {
            PadRebindStep::Settled { bindings } | PadRebindStep::Exhausted { bindings } => {
                self.pad_bindings = bindings.clone();
                self.pad_rebind = None;
            }
            PadRebindStep::Wait(_) | PadRebindStep::Rebind { .. } => {}
        }
        Some(step)
    }

    /// Reconcile downloads that were interrupted by suspend/network-drop once
    /// Wi-Fi/Steam connectivity settles or bounded reconnect grace expires.
    pub(crate) fn reconcile_downloads_after_reconnect(
        &mut self,
        is_online: bool,
        wants_offline: bool,
        grace_exhausted: bool,
    ) -> DownloadWakeAction {
        let queue_order: Vec<AppId> = self.downloads.iter().map(|d| d.app_id).collect();
        let interrupted: Vec<AppId> = self
            .downloads
            .iter()
            .filter(|d| d.state == DownloadTransferState::SuspendedForSleep)
            .map(|d| d.app_id)
            .collect();
        if interrupted.is_empty() {
            return DownloadWakeAction::NoOp;
        }
        if wants_offline || (!is_online && grace_exhausted) {
            if self.downloads_resume_dispatched {
                return DownloadWakeAction::NoOp;
            }
            self.downloads_resume_dispatched = true;
            return DownloadWakeAction::DeferredOffline {
                interrupted_apps: interrupted,
                queue_order,
            };
        }
        if !is_online {
            return DownloadWakeAction::WaitForNetwork;
        }
        // Never spawn a duplicate transfer when one is already active.
        if self
            .downloads
            .iter()
            .any(|d| d.state == DownloadTransferState::Active)
        {
            return DownloadWakeAction::NoOp;
        }
        if let Some(entry) = self
            .downloads
            .iter_mut()
            .find(|d| d.state == DownloadTransferState::SuspendedForSleep)
        {
            entry.state = DownloadTransferState::Active;
            entry.in_flight_unverified_chunks = 0;
            self.downloads_resume_dispatched = true;
            return DownloadWakeAction::ResumeDownload {
                app_id: entry.app_id,
                verified_chunks: entry.verified_chunks,
                verified_bytes: entry.verified_bytes,
                queue_order,
            };
        }
        DownloadWakeAction::NoOp
    }

    /// Running-game guard: NEVER double-launch a game on wake or during sleep/reconciliation.
    pub(crate) fn guard_game_launch(
        &self,
        _requested_app: AppId,
        current: CurrentState,
    ) -> GameLaunchDecision {
        if self.phase == Phase::Sleeping {
            return GameLaunchDecision::Block {
                active_app: self
                    .pre_sleep
                    .and_then(|s| s.activity.app_id())
                    .or(current.playing_app.filter(|&id| id != 0)),
                reason: LaunchBlockReason::SystemSleeping,
            };
        }
        if let Some(pending) = self.pending_reconcile {
            return GameLaunchDecision::Block {
                active_app: pending
                    .snapshot
                    .activity
                    .app_id()
                    .or(current.playing_app.filter(|&id| id != 0)),
                reason: LaunchBlockReason::ReconciliationPending,
            };
        }
        if current.game_running() {
            return GameLaunchDecision::Block {
                active_app: current
                    .playing_app
                    .filter(|&id| id != 0)
                    .or(current.shortcut_profile.filter(|&id| id != 0))
                    .or(self.survived_app_id),
                reason: if self.game_survived_suspend {
                    LaunchBlockReason::GameSurvivedSuspend
                } else {
                    LaunchBlockReason::AlreadyRunning
                },
            };
        }
        GameLaunchDecision::Allow
    }

    /// Save integrity guard: cloud save writes/syncs are blocked while sleeping,
    /// while a pre-sleep game is still running, or while post-wake exit
    /// reconciliation is pending.
    pub(crate) fn save_sync_eligibility(&self, current: CurrentState) -> SaveSyncEligibility {
        if self.phase == Phase::Sleeping {
            return SaveSyncEligibility::BlockedWhileSleeping;
        }
        if let Some(pending) = self.pending_reconcile {
            return SaveSyncEligibility::BlockedWhileGameActive {
                app_id: pending
                    .snapshot
                    .activity
                    .app_id()
                    .or(current.playing_app.filter(|&id| id != 0)),
            };
        }
        if current.game_running() {
            return SaveSyncEligibility::BlockedWhileGameActive {
                app_id: current
                    .playing_app
                    .filter(|&id| id != 0)
                    .or(current.shortcut_profile.filter(|&id| id != 0)),
            };
        }
        SaveSyncEligibility::SafeToSync
    }

    /// Determine which Aurora view should hold focus after game reconciliation.
    pub(crate) fn restore_destination(
        &self,
        reconciliation: GameReconciliation,
    ) -> RestoreDestination {
        let _ = self;
        match reconciliation {
            GameReconciliation::GameSurvived { app_id } => {
                RestoreDestination::KeepGameFocused { app_id }
            }
            GameReconciliation::GameExitedRestoreBigPicture { app_id: Some(id) } => {
                RestoreDestination::AuroraGameDetail { app_id: id }
            }
            GameReconciliation::GameExitedRestoreBigPicture { app_id: None }
            | GameReconciliation::BigPictureActive => RestoreDestination::AuroraHome,
            GameReconciliation::GameExitedRestoreDesktop { .. }
            | GameReconciliation::DesktopActive => RestoreDestination::AuroraDesktop,
        }
    }

    /// Classify current handheld activity (`Home`, `InGame`, or `Downloading`).
    pub(crate) fn activity_kind(&self, current: CurrentState) -> SuspendActivityKind {
        if current.game_running() {
            return SuspendActivityKind::InGame {
                app_id: current
                    .playing_app
                    .filter(|&id| id != 0)
                    .or(current.shortcut_profile.filter(|&id| id != 0)),
            };
        }
        if let Some(active) = self.downloads.iter().find(|d| {
            matches!(
                d.state,
                DownloadTransferState::Active | DownloadTransferState::SuspendedForSleep
            )
        }) {
            return SuspendActivityKind::Downloading {
                active_app: active.app_id,
            };
        }
        SuspendActivityKind::Home
    }

    /// Guard a proposed display/compositor command against the Odin 3 zero-DPMS
    /// rule, counting blocked attempts while keeping `dpms_toggles == 0`.
    pub(crate) fn guard_display_command(&mut self, cmd: &str) -> Result<(), &'static str> {
        if let Err(err) = validate_zero_dpms_command(cmd) {
            self.blocked_dpms_attempts = self.blocked_dpms_attempts.saturating_add(1);
            return Err(err);
        }
        Ok(())
    }

    pub(crate) fn blocked_dpms_attempts(&self) -> usize {
        self.blocked_dpms_attempts
    }

    pub(crate) fn display_ownership(&self) -> DisplayOwnership {
        self.display_ownership
    }

    pub(crate) fn last_controller_reset(&self) -> ControllerSleepReset {
        self.controller.last_reset
    }

    pub(crate) fn held_buttons_mask(&self) -> u32 {
        self.controller.effective_held_mask
    }

    pub(crate) fn download_queue(&self) -> &[DownloadEntry] {
        &self.downloads
    }

    pub(crate) fn is_downloading(&self) -> bool {
        self.downloads.iter().any(|d| {
            matches!(
                d.state,
                DownloadTransferState::Active
                    | DownloadTransferState::SuspendedForSleep
                    | DownloadTransferState::Queued
            )
        })
    }

    pub(crate) fn next_reconcile_wait(&self, now: Instant) -> Option<Duration> {
        let pending = self.pending_reconcile?;
        Some(
            pending
                .deadline
                .saturating_duration_since(now)
                .min(ROUTE_POLL_INTERVAL),
        )
    }

    /// Drive the bounded non-blocking post-wake Steam reconnect grace window.
    pub(crate) fn tick_reconnect(
        &mut self,
        now: Instant,
        route_ready: impl FnOnce() -> bool,
        is_online: bool,
        is_reconnecting: bool,
        wants_offline: bool,
    ) -> Option<ReconnectTick> {
        let grace = self.reconnect.as_mut()?;
        match grace.step(now, route_ready, is_online, is_reconnecting, wants_offline) {
            ReconnectStep::Wait(delay) => Some(ReconnectTick::Wait(delay)),
            ReconnectStep::TriggerReconnect { attempt, next_wait } => {
                Some(ReconnectTick::TriggerReconnect { attempt, next_wait })
            }
            ReconnectStep::Resolved => {
                self.reconnect = None;
                self.deferred_connection_error = None;
                self.phase = Phase::Awake;
                Some(ReconnectTick::Resolved)
            }
            ReconnectStep::Exhausted => {
                self.reconnect = None;
                self.phase = Phase::Awake;
                let deferred_connection_error = self.deferred_connection_error.take();
                Some(ReconnectTick::Exhausted {
                    deferred_connection_error,
                })
            }
        }
    }

    pub(crate) fn network_popups_paused(&self) -> bool {
        matches!(self.phase, Phase::Sleeping | Phase::WakeGrace)
    }

    pub(crate) fn should_suppress_reconnecting_toast(&mut self) -> bool {
        if !self.network_popups_paused() {
            return false;
        }
        if let Some(grace) = &mut self.reconnect {
            grace.note_disconnect();
        }
        self.suppressed_network_popups = self.suppressed_network_popups.saturating_add(1);
        true
    }

    pub(crate) fn should_suppress_network_error(&mut self, message: &str) -> bool {
        if self.network_popups_paused() && is_transient_network_error(message) {
            self.suppressed_network_popups = self.suppressed_network_popups.saturating_add(1);
            return true;
        }
        false
    }

    pub(crate) fn defer_connection_error(
        &mut self,
        account: String,
        message: String,
        offline_ready: bool,
    ) -> bool {
        if self.network_popups_paused() && is_transient_network_error(&message) {
            self.deferred_connection_error = Some(DeferredConnectionError {
                account,
                message,
                offline_ready,
            });
            self.suppressed_network_popups = self.suppressed_network_popups.saturating_add(1);
            return true;
        }
        false
    }

    pub(crate) fn deferred_account(&self) -> Option<&str> {
        self.deferred_connection_error
            .as_ref()
            .map(|e| e.account.as_str())
    }

    /// Returns `true` if `Link::Online` resolved a wake grace window where the
    /// disconnect toast had been suppressed (so the UI can stay quiet).
    pub(crate) fn on_link_online(&mut self) -> bool {
        let was_grace = self.phase == Phase::WakeGrace;
        let had_suppressed = self.suppressed_network_popups > 0;
        if was_grace {
            self.reconnect = None;
            self.deferred_connection_error = None;
            self.phase = Phase::Awake;
        }
        was_grace && had_suppressed
    }

    pub(crate) fn on_logged_in(&mut self) {
        self.deferred_connection_error = None;
        if self.phase == Phase::WakeGrace {
            self.reconnect = None;
            self.phase = Phase::Awake;
        }
    }

    pub(crate) fn suppressed_network_popups(&self) -> usize {
        self.suppressed_network_popups
    }

    /// Always `0`: Aurora never issues userland DPMS toggles on Odin 3 DSI.
    pub(crate) fn dpms_toggles(&self) -> usize {
        self.dpms_toggles
    }

    /// Monotonically incremented on every completed wake cycle so callers can
    /// reject stale pre-suspend timers or callbacks.
    pub(crate) fn wake_epoch(&self) -> u64 {
        self.wake_epoch
    }

    /// Returns `true` while sleeping, while any pre-sleep held controller button
    /// is still awaiting physical release, or during the bounded post-wake input
    /// settle window (`POST_WAKE_INPUT_SETTLE`), preventing rapid sleep-wake cycles
    /// from falsely triggering destructive actions.
    pub(crate) fn is_destructive_input_suppressed(&self, now: Instant) -> bool {
        if self.phase == Phase::Sleeping || self.controller.awaiting_release_mask != 0 {
            return true;
        }
        self.last_wake_at.is_some_and(|wake_at| {
            now.checked_duration_since(wake_at)
                .is_none_or(|elapsed| elapsed < POST_WAKE_INPUT_SETTLE)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn big_picture_state(playing: Option<AppId>, online: bool) -> CurrentState {
        CurrentState {
            playing_app: playing,
            shortcut_running: false,
            shortcut_profile: None,
            bigpicture_active: true,
            launcher_hidden: playing.is_some(),
            is_online: online,
            is_reconnecting: false,
            wants_offline: false,
            demo: false,
        }
    }

    #[test]
    fn pre_sleep_snapshot_distinguishes_game_vs_big_picture_vs_desktop_and_pauses_popups() {
        let mut recovery = Recovery::default();
        assert!(!recovery.network_popups_paused());

        let game_snap = PreSleepSnapshot::capture(Some(1145360), false, None, true, true, true, false);
        assert_eq!(
            game_snap.activity,
            PreSleepActivity::GameRunning {
                app_id: Some(1145360),
                shortcut: false
            }
        );
        let sleep = recovery.on_prepare_for_sleep(game_snap);
        assert!(sleep.pause_network_popups);
        assert!(recovery.network_popups_paused());
        assert!(!sleep.display.allow_dpms_toggle);
        assert_eq!(sleep.display.mode, DisplayRecoveryMode::ReadOnlyVerifyOnly);
        assert_eq!(recovery.dpms_toggles(), 0);

        // Transient network errors and reconnecting toasts are paused while sleeping.
        assert!(recovery.should_suppress_reconnecting_toast());
        assert!(recovery.should_suppress_network_error(
            "IO error: failed to lookup address information: Temporary failure in name resolution"
        ));
        assert!(recovery.should_suppress_network_error("Network is unreachable"));
        assert!(recovery.should_suppress_network_error("Steam is offline"));
        // Non-transient auth or local errors are never suppressed.
        assert!(!recovery.should_suppress_network_error("Access denied (saved login may have been revoked)"));
        assert!(!recovery.should_suppress_network_error("Close the game before moving it."));

        let shortcut_snap = PreSleepSnapshot::capture(None, true, Some(99), true, true, true, false);
        assert_eq!(
            shortcut_snap.activity,
            PreSleepActivity::GameRunning {
                app_id: Some(99),
                shortcut: true
            }
        );

        let bp_snap = PreSleepSnapshot::capture(None, false, None, true, false, true, false);
        assert_eq!(bp_snap.activity, PreSleepActivity::BigPictureUi);

        let desktop_snap = PreSleepSnapshot::capture(None, false, None, false, false, true, false);
        assert_eq!(desktop_snap.activity, PreSleepActivity::DesktopUi);
    }

    #[test]
    fn post_wake_game_alive_keeps_game_focus_and_avoids_destructive_pad_teardown() {
        let now = Instant::now();
        let mut recovery = Recovery::default();
        let before = big_picture_state(Some(620), true);
        recovery.on_prepare_for_sleep(before.as_snapshot());

        // Wake while game 620 is still running.
        let wake = recovery.on_wake(now, before, false);
        assert_eq!(
            wake.reconciliation,
            GameReconciliation::GameSurvived { app_id: Some(620) }
        );
        assert!(!wake.restore_bigpicture_focus);
        assert_eq!(wake.pad_refresh, PadRefreshAction::LiveResyncOnly);
        assert!(wake.display.verify_drm_readonly);
        assert!(wake.display.verify_sway_outputs_readonly);
        assert!(!wake.display.allow_dpms_toggle);
        assert_eq!(recovery.dpms_toggles(), 0);

        // Stays alive past the reconciliation window -> no focus steal, no delayed exit.
        assert!(
            recovery
                .tick_game_reconciliation(now + Duration::from_secs(1), true, false)
                .is_none()
        );
        assert!(
            recovery
                .tick_game_reconciliation(now + GAME_RECONCILE_WINDOW, true, false)
                .is_none()
        );
        assert!(recovery.next_reconcile_wait(now + GAME_RECONCILE_WINDOW).is_none());
    }

    #[test]
    fn post_wake_game_exited_immediately_or_shortly_after_wake_restores_big_picture_focus() {
        let now = Instant::now();

        // Case 1: Game already exited before wake was processed.
        let mut immediate = Recovery::default();
        let before = big_picture_state(Some(620), true);
        immediate.on_prepare_for_sleep(before.as_snapshot());
        let after = big_picture_state(None, true);
        let wake = immediate.on_wake(now, after, false);
        assert_eq!(
            wake.reconciliation,
            GameReconciliation::GameExitedRestoreBigPicture { app_id: Some(620) }
        );
        assert!(wake.restore_bigpicture_focus);
        assert_eq!(wake.pad_refresh, PadRefreshAction::FullRescan);
        assert!(!wake.display.allow_dpms_toggle);
        assert_eq!(immediate.dpms_toggles(), 0);

        // Case 2: Game exit arrives 400ms after wake (delayed waitpid/cgroup after thaw).
        let mut delayed = Recovery::default();
        delayed.on_prepare_for_sleep(before.as_snapshot());
        let wake = delayed.on_wake(now, before, false);
        assert_eq!(
            wake.reconciliation,
            GameReconciliation::GameSurvived { app_id: Some(620) }
        );
        assert!(!wake.restore_bigpicture_focus);
        let exit = delayed
            .tick_game_reconciliation(now + Duration::from_millis(400), false, false)
            .expect("delayed game exit must trigger Big Picture restoration");
        assert_eq!(exit.app_id, Some(620));
        assert!(exit.restore_bigpicture_focus);
        assert_eq!(exit.pad_refresh, PadRefreshAction::FullRescan);

        // Case 3: Wake overtook PrepareForSleep(true) before GUI polled, using last_awake snapshot.
        let mut overtaken = Recovery::default();
        overtaken.observe_awake(before.as_snapshot());
        let wake = overtaken.on_wake(now, after, true);
        assert!(wake.overtook_prepare);
        assert_eq!(
            wake.reconciliation,
            GameReconciliation::GameExitedRestoreBigPicture { app_id: Some(620) }
        );
        assert!(wake.restore_bigpicture_focus);
        assert_eq!(wake.pad_refresh, PadRefreshAction::FullRescan);
    }

    #[test]
    fn bounded_network_reconnect_grace_waits_for_route_retries_and_resolves_or_exhausts() {
        let start = Instant::now();
        let mut recovery = Recovery::default();
        let before = big_picture_state(None, true);
        recovery.on_prepare_for_sleep(before.as_snapshot());

        // Wake while Steam link is reconnecting and Wi-Fi route is still down.
        let mut after = before;
        after.is_online = false;
        after.is_reconnecting = true;
        let wake = recovery.on_wake(start, after, false);
        assert!(wake.reconnect_grace_started);
        assert!(recovery.network_popups_paused());

        // Immediate t = 0 probe: route still down -> waits 100ms fast cadence.
        assert_eq!(
            recovery.tick_reconnect(start, || false, false, true, false),
            Some(ReconnectTick::Wait(FAST_PROBE_INTERVAL))
        );

        // Early tick before 100ms fast interval must not invoke route probe.
        assert_eq!(
            recovery.tick_reconnect(
                start + Duration::from_millis(50),
                || panic!("early route probe"),
                false,
                true,
                false,
            ),
            Some(ReconnectTick::Wait(Duration::from_millis(50)))
        );

        // Route comes up at +100ms -> requires two consecutive ready ticks to settle.
        assert_eq!(
            recovery.tick_reconnect(start + FAST_PROBE_INTERVAL, || true, false, true, false),
            Some(ReconnectTick::Wait(FAST_PROBE_INTERVAL))
        );

        // Route settled at +200ms -> triggers attempt 1 with 1500ms backoff.
        assert_eq!(
            recovery.tick_reconnect(start + FAST_PROBE_INTERVAL * 2, || true, false, true, false),
            Some(ReconnectTick::TriggerReconnect {
                attempt: 1,
                next_wait: Duration::from_millis(1500),
            })
        );

        // Steam reconnects online at +1200ms -> grace resolves early and unpauses popups.
        assert_eq!(
            recovery.tick_reconnect(
                start + Duration::from_millis(1200),
                || panic!("online should not probe route"),
                true,
                false,
                false,
            ),
            Some(ReconnectTick::Resolved)
        );
        assert!(!recovery.network_popups_paused());

        // Exhaustion path: defer a transient ConnectionError, run bounded retries, then surface it.
        let mut exhausted = Recovery::default();
        exhausted.on_prepare_for_sleep(before.as_snapshot());
        assert!(exhausted.defer_connection_error(
            "alice".into(),
            "failed to lookup address information: No address associated with hostname".into(),
            true,
        ));
        let wake = exhausted.on_wake(start, after, false);
        assert!(wake.reconnect_grace_started);
        assert_eq!(exhausted.deferred_account(), Some("alice"));

        let mut t = start;
        let mut triggers = Vec::new();
        let mut final_tick = None;
        for _ in 0..32 {
            match exhausted.tick_reconnect(t, || true, false, true, false) {
                Some(ReconnectTick::Wait(d)) => t += d.max(Duration::from_millis(1)),
                Some(ReconnectTick::TriggerReconnect { attempt, next_wait }) => {
                    triggers.push((attempt, next_wait));
                    t += next_wait.max(Duration::from_millis(1));
                }
                Some(tick @ ReconnectTick::Exhausted { .. }) => {
                    final_tick = Some(tick);
                    break;
                }
                other => panic!("unexpected tick: {other:?}"),
            }
        }
        assert_eq!(triggers.len(), MAX_RECONNECT_RETRIES);
        assert_eq!(triggers[0], (1, Duration::from_millis(1500)));
        assert_eq!(triggers[1], (2, Duration::from_millis(2000)));
        assert_eq!(triggers[2], (3, Duration::from_millis(3000)));
        assert!(t.saturating_duration_since(start) <= RECONNECT_GRACE_BUDGET);
        assert!(!exhausted.network_popups_paused());
        assert_eq!(
            final_tick,
            Some(ReconnectTick::Exhausted {
                deferred_connection_error: Some(DeferredConnectionError {
                    account: "alice".into(),
                    message: "failed to lookup address information: No address associated with hostname".into(),
                    offline_ready: true,
                }),
            })
        );
    }

    #[test]
    fn offline_preference_skips_reconnect_grace_and_never_forces_online() {
        let start = Instant::now();
        let mut recovery = Recovery::default();
        let offline = CurrentState {
            playing_app: None,
            shortcut_running: false,
            shortcut_profile: None,
            bigpicture_active: true,
            launcher_hidden: false,
            is_online: false,
            is_reconnecting: false,
            wants_offline: true,
            demo: false,
        };
        recovery.on_prepare_for_sleep(offline.as_snapshot());
        let wake = recovery.on_wake(start, offline, false);
        assert!(!wake.reconnect_grace_started);
        assert!(!recovery.network_popups_paused());
        assert_eq!(
            recovery.tick_reconnect(start, || true, false, false, true),
            None
        );
    }

    #[test]
    fn zero_dpms_toggle_guarantee_blocks_all_dpms_and_output_power_mutations() {
        assert!(!ALLOW_USERLAND_DPMS_TOGGLE);
        assert!(!DisplayRecoveryPlan::before_sleep().allow_dpms_toggle);
        assert!(!DisplayRecoveryPlan::after_wake().allow_dpms_toggle);

        // Forbidden Sway commands / configs that wedge Qualcomm SM8750 DSI (-110).
        for forbidden in [
            "output DSI-1 dpms off",
            "output DSI-1 dpms on",
            "output * DPMS toggle",
            "output DSI-1 power off",
            "output DSI-1 power on",
            "output * power toggle",
            "output DSI-1 disable",
            "output DSI-1 enable",
            "fullscreen enable; output DSI-1 dpms off",
            "output DSI-1 mode 1080x1920@120Hz\noutput DSI-1 power off\n",
        ] {
            assert!(
                command_toggles_dpms(forbidden),
                "expected DPMS/power command to be rejected: {forbidden:?}"
            );
        }

        // Safe Sway commands and Aurora session configs must pass cleanly.
        for allowed in [
            "xwayland enable\noutput DSI-1 mode 1080x1920@120Hz transform 90 scale 1\n",
            "xwayland disable\nfor_window [tiling] fullscreen enable\n",
            "[con_id=7 pid=99 tiling] fullscreen enable",
            r#"[con_id=7 pid=99 app_id="^SteamInRust$" workspace="^1$" tiling] move container to workspace number 9001"#,
            r#"[con_id=7 pid=99 app_id="^SteamInRust$" workspace="^9001$" tiling] move container to workspace 1"#,
            "# comment mentioning output DSI-1 dpms off",
        ] {
            assert!(
                !command_toggles_dpms(allowed),
                "expected safe Sway command to be allowed: {allowed:?}"
            );
        }

        // Full sleep/wake/reconnect/monitor-loss cycle must keep dpms_toggles == 0.
        let now = Instant::now();
        let mut recovery = Recovery::default();
        let state = big_picture_state(Some(440), true);
        let sleep = recovery.on_prepare_for_sleep(state.as_snapshot());
        assert!(!sleep.display.allow_dpms_toggle);
        let wake = recovery.on_wake(now, big_picture_state(None, false), false);
        assert!(!wake.display.allow_dpms_toggle);
        recovery.on_monitor_lost();
        let reconnected = recovery.on_reconnected(now + Duration::from_secs(1), state);
        assert!(!reconnected.display.allow_dpms_toggle);
        assert_eq!(recovery.dpms_toggles(), 0);
    }

    #[test]
    fn missing_route_bounds_grace_without_spurious_reconnect_and_monitor_loss_unpauses() {
        let start = Instant::now();
        let mut recovery = Recovery::default();
        let before = big_picture_state(None, true);
        recovery.on_prepare_for_sleep(before.as_snapshot());
        assert!(recovery.network_popups_paused());

        // Losing logind while sleeping must not leave network popups paused forever.
        recovery.on_monitor_lost();
        assert!(!recovery.network_popups_paused());

        // Full sleep/wake where Wi-Fi never comes back before deadline.
        recovery.on_prepare_for_sleep(before.as_snapshot());
        let mut disconnected = before;
        disconnected.is_online = false;
        disconnected.is_reconnecting = true;
        let wake = recovery.on_wake(start, disconnected, false);
        assert!(wake.reconnect_grace_started);
        assert!(recovery.network_popups_paused());

        let mut t = start;
        let mut triggered = 0usize;
        let mut exhausted = false;
        for _ in 0..80 {
            match recovery.tick_reconnect(t, || false, false, true, false) {
                Some(ReconnectTick::Wait(d)) => t += d.max(Duration::from_millis(1)),
                Some(ReconnectTick::TriggerReconnect { .. }) => triggered += 1,
                Some(ReconnectTick::Exhausted { .. }) => {
                    exhausted = true;
                    break;
                }
                other => panic!("unexpected tick when route stays down: {other:?}"),
            }
        }
        assert!(exhausted);
        assert_eq!(triggered, 0);
        assert_eq!(t.saturating_duration_since(start), RECONNECT_GRACE_BUDGET);
        assert!(!recovery.network_popups_paused());
        assert_eq!(recovery.dpms_toggles(), 0);
    }

    #[test]
    fn back_to_back_sleep_cancels_previous_pending_reconciliation_cleanly() {
        let start = Instant::now();
        let mut recovery = Recovery::default();
        let game = big_picture_state(Some(570), true);
        recovery.on_prepare_for_sleep(game.as_snapshot());
        let wake1 = recovery.on_wake(start, game, false);
        assert_eq!(
            wake1.reconciliation,
            GameReconciliation::GameSurvived { app_id: Some(570) }
        );
        assert!(recovery.next_reconcile_wait(start).is_some());

        // User immediately sleeps again from Big Picture after game exited.
        let bp = big_picture_state(None, true);
        recovery.on_prepare_for_sleep(bp.as_snapshot());
        assert!(recovery.next_reconcile_wait(start + Duration::from_millis(100)).is_none());

        let wake2 = recovery.on_wake(start + Duration::from_secs(1), bp, false);
        assert_eq!(wake2.reconciliation, GameReconciliation::BigPictureActive);
        assert_eq!(wake2.pad_refresh, PadRefreshAction::FullRescan);
        assert_eq!(recovery.dpms_toggles(), 0);
    }

    #[test]
    fn tls_cert_clock_skew_errors_are_transient_only_inside_grace_and_never_auth() {
        for msg in [
            "TLS error: certificate verify failed",
            "websocket: TLS error: invalid peer certificate: Expired",
            "certificate is not valid",
            "TlsFailure",
        ] {
            assert!(is_transient_network_error(msg), "expected transient: {msg:?}");
            assert!(is_transient_tls_clock_skew_error(msg), "expected tls clock skew: {msg:?}");
        }
        for msg in [
            "Access denied (saved login may have been revoked)",
            "Invalid password",
            "Steam Guard code required",
            "Account logon denied",
            "permission denied",
        ] {
            assert!(!is_transient_network_error(msg), "expected non-transient: {msg:?}");
            assert!(!is_transient_tls_clock_skew_error(msg), "expected non-tls/non-transient: {msg:?}");
        }

        // Awake (outside the bounded post-wake grace) must never suppress/defer.
        let mut awake = Recovery::default();
        let msg = "TLS error: certificate verify failed";
        assert!(!awake.should_suppress_network_error(msg));
        assert!(!awake.defer_connection_error("alice".into(), msg.into(), true));
        assert!(awake.deferred_account().is_none());
    }

    #[test]
    fn tls_cert_clock_skew_retries_inside_grace_and_exhaustion_surfaces_real_error() {
        let start = Instant::now();
        let mut recovery = Recovery::default();
        let before = big_picture_state(None, true);
        recovery.on_prepare_for_sleep(before.as_snapshot());
        let mut after = before;
        after.is_online = false;
        after.is_reconnecting = true;
        let wake = recovery.on_wake(start, after, false);
        assert!(wake.reconnect_grace_started);

        let msg = "TLS error: certificate verify failed";
        assert!(recovery.defer_connection_error("alice".into(), msg.into(), true));
        assert_eq!(recovery.deferred_account(), Some("alice"));
        // Auth failures inside the same grace window must not be deferred.
        assert!(!recovery.defer_connection_error(
            "alice".into(),
            "Access denied (saved login may have been revoked)".into(),
            true,
        ));
        assert_eq!(recovery.deferred_account(), Some("alice"));

        let mut t = start;
        let mut triggers = Vec::new();
        let mut final_tick = None;
        for _ in 0..32 {
            match recovery.tick_reconnect(t, || true, false, true, false) {
                Some(ReconnectTick::Wait(d)) => t += d.max(Duration::from_millis(1)),
                Some(ReconnectTick::TriggerReconnect { attempt, next_wait }) => {
                    triggers.push(attempt);
                    t += next_wait.max(Duration::from_millis(1));
                }
                Some(tick @ ReconnectTick::Exhausted { .. }) => {
                    final_tick = Some(tick);
                    break;
                }
                other => panic!("unexpected tick: {other:?}"),
            }
        }
        assert!(!triggers.is_empty());
        assert!(t.saturating_duration_since(start) <= RECONNECT_GRACE_BUDGET);
        assert!(!recovery.network_popups_paused());
        assert_eq!(
            final_tick,
            Some(ReconnectTick::Exhausted {
                deferred_connection_error: Some(DeferredConnectionError {
                    account: "alice".into(),
                    message: msg.into(),
                    offline_ready: true,
                }),
            })
        );
    }

    #[test]
    fn repeated_suspend_wake_cycles_across_home_ingame_and_downloading_emit_zero_dpms() {
        let start = Instant::now();
        let mut recovery = Recovery::default();

        // Extended zero-DPMS command guard coverage (quoted swaymsg, wlr-randr, sysfs dpms).
        for forbidden in [
            r#"swaymsg "output * power off""#,
            "swaymsg 'output DSI-1 dpms on'",
            "wlr-randr --output DSI-1 --off",
            "wlr-randr --output DSI-1 --on",
            "echo off > /sys/class/drm/card1-DSI-1/dpms",
            "output DSI-1 power=off",
            "drm_dpms off",
        ] {
            assert!(
                recovery.guard_display_command(forbidden).is_err(),
                "expected DPMS mutation to be blocked: {forbidden:?}"
            );
        }
        assert_eq!(recovery.blocked_dpms_attempts(), 7);
        assert_eq!(recovery.dpms_toggles(), 0);
        assert!(
            recovery
                .guard_display_command("[con_id=7 pid=99 tiling] fullscreen enable")
                .is_ok()
        );

        let ready_aurora = CompositorWakeProbe {
            compositor_connected: true,
            drm_connector_ready: true,
            active_output_powered: true,
            direct_scanout_eligible: true,
            aurora_focused: true,
            aurora_fullscreen: true,
            duplicate_fullscreen_windows: false,
        };

        // Cycle 1: Home (compositor briefly settling, then loses focus & has duplicate fullscreen).
        let home = big_picture_state(None, true);
        assert_eq!(recovery.activity_kind(home), SuspendActivityKind::Home);
        let sleep1 = recovery.on_prepare_for_sleep(home.as_snapshot());
        assert!(!sleep1.display.allow_dpms_toggle);

        let t1 = start + Duration::from_secs(1);
        let wake1 = recovery.on_wake(t1, home, false);
        assert_eq!(wake1.reconciliation, GameReconciliation::BigPictureActive);
        assert!(!wake1.display.allow_dpms_toggle);
        assert_eq!(
            recovery.display_ownership(),
            DisplayOwnership::AuroraBigPicture {
                preserve_fullscreen: true
            }
        );

        // Compositor still reconnecting at t1 -> immediate t=0 probe + 100ms fast wait, no busy loop, no DPMS.
        assert_eq!(
            recovery.tick_display_reconciliation(t1, || CompositorWakeProbe {
                compositor_connected: false,
                ..ready_aurora
            }),
            Some(DisplayWakeStep::Wait(FAST_PROBE_INTERVAL))
        );
        // Too-early tick before 100ms must not probe again.
        assert_eq!(
            recovery.tick_display_reconciliation(
                t1 + Duration::from_millis(50),
                || panic!("display probe must not busy-loop"),
            ),
            Some(DisplayWakeStep::Wait(Duration::from_millis(50)))
        );
        // At +100ms compositor is up, but Aurora lost fullscreen and has a duplicate -> single restore.
        assert_eq!(
            recovery.tick_display_reconciliation(t1 + FAST_PROBE_INTERVAL, || CompositorWakeProbe {
                aurora_focused: false,
                aurora_fullscreen: false,
                duplicate_fullscreen_windows: true,
                ..ready_aurora
            }),
            Some(DisplayWakeStep::RestoreAuroraFocus {
                restore_fullscreen: true,
                deduplicate_fullscreen: true,
            })
        );
        // At +200ms Aurora is focused & fullscreen cleanly -> settled.
        assert_eq!(
            recovery.tick_display_reconciliation(t1 + FAST_PROBE_INTERVAL * 2, || ready_aurora),
            Some(DisplayWakeStep::Settled {
                ownership: DisplayOwnership::AuroraBigPicture {
                    preserve_fullscreen: true,
                },
                direct_scanout_eligible: true,
            })
        );
        assert!(recovery.tick_display_reconciliation(t1 + Duration::from_secs(1), || ready_aurora).is_none());

        // Cycle 2: InGame (game 1145360 survives suspend with direct scanout intact).
        let ingame = big_picture_state(Some(1145360), true);
        assert_eq!(
            recovery.activity_kind(ingame),
            SuspendActivityKind::InGame {
                app_id: Some(1145360)
            }
        );
        let sleep2 = recovery.on_prepare_for_sleep(ingame.as_snapshot());
        assert!(!sleep2.display.allow_dpms_toggle);

        let t2 = start + Duration::from_secs(10);
        let wake2 = recovery.on_wake(t2, ingame, false);
        assert_eq!(
            wake2.reconciliation,
            GameReconciliation::GameSurvived {
                app_id: Some(1145360)
            }
        );
        assert!(!wake2.restore_bigpicture_focus);
        assert!(!wake2.display.allow_dpms_toggle);
        assert_eq!(
            recovery.tick_display_reconciliation(t2, || CompositorWakeProbe {
                aurora_focused: false,
                aurora_fullscreen: false,
                ..ready_aurora
            }),
            Some(DisplayWakeStep::PreserveGameFocus {
                app_id: Some(1145360),
                direct_scanout_eligible: true,
            })
        );

        // Cycle 3: Downloading (no game running, active download in progress).
        recovery.observe_awake(home.as_snapshot());
        recovery.observe_downloads(vec![DownloadEntry {
            app_id: 1091500,
            state: DownloadTransferState::Active,
            verified_chunks: 64,
            verified_bytes: 64_000_000,
            total_bytes: 500_000_000,
            in_flight_unverified_chunks: 2,
        }]);
        assert_eq!(
            recovery.activity_kind(home),
            SuspendActivityKind::Downloading {
                active_app: 1091500
            }
        );
        let sleep3 = recovery.on_prepare_for_sleep(home.as_snapshot());
        assert!(!sleep3.display.allow_dpms_toggle);

        let t3 = start + Duration::from_secs(20);
        let wake3 = recovery.on_wake(t3, home, false);
        assert_eq!(wake3.reconciliation, GameReconciliation::BigPictureActive);
        assert!(!wake3.display.allow_dpms_toggle);
        assert_eq!(
            recovery.tick_display_reconciliation(t3, || ready_aurora),
            Some(DisplayWakeStep::Settled {
                ownership: DisplayOwnership::AuroraBigPicture {
                    preserve_fullscreen: true,
                },
                direct_scanout_eligible: true,
            })
        );
        assert_eq!(recovery.dpms_toggles(), 0);
    }

    #[test]
    fn held_controller_buttons_and_guide_chords_are_cleared_across_sleep_and_pads_rebind_cleanly() {
        let start = Instant::now();
        let mut recovery = Recovery::default();
        let home = big_picture_state(None, true);

        // Register built-in InputPlumber + USB + Bluetooth pads while awake.
        recovery.observe_connected_pads(&[
            PadDeviceSnapshot {
                device_id: "inputplumber-virtual-0".into(),
                transport: PadTransport::InputPlumber,
                connected: true,
            },
            PadDeviceSnapshot {
                device_id: "usb-xbox-1".into(),
                transport: PadTransport::Usb,
                connected: true,
            },
            PadDeviceSnapshot {
                device_id: "bt-dualsense-2".into(),
                transport: PadTransport::Bluetooth,
                connected: true,
            },
        ]);

        // Hold Guide + A right before suspend (arming Guide chord).
        let pre = recovery.observe_controller_input(BTN_GUIDE);
        assert_eq!(pre.effective_held_mask, BTN_GUIDE);
        assert_eq!(pre.fresh_presses_mask, BTN_GUIDE);
        let pre2 = recovery.observe_controller_input(BTN_GUIDE | BTN_A);
        assert_eq!(pre2.effective_held_mask, BTN_GUIDE | BTN_A);
        assert_eq!(pre2.guide_chord_buttons, BTN_A);

        // Enter sleep: held buttons and Guide chord latch are cleared immediately.
        recovery.on_prepare_for_sleep(home.as_snapshot());
        assert_eq!(recovery.held_buttons_mask(), 0);
        let reset = recovery.last_controller_reset();
        assert_eq!(reset.cleared_buttons_mask, BTN_GUIDE | BTN_A);
        assert!(reset.disarmed_chord);
        assert_eq!(reset.awaiting_release_mask, BTN_GUIDE | BTN_A);

        // Wake while hardware still reports Guide + A stuck held.
        let wake = recovery.on_wake(start, home, false);
        assert_eq!(wake.pad_refresh, PadRefreshAction::FullRescan);
        assert_eq!(recovery.last_controller_reset().cleared_buttons_mask, BTN_GUIDE | BTN_A);

        let stuck = recovery.observe_controller_input(BTN_GUIDE | BTN_A);
        assert_eq!(stuck.effective_held_mask, 0);
        assert_eq!(stuck.fresh_presses_mask, 0);
        assert_eq!(stuck.guide_chord_buttons, 0);
        assert_eq!(stuck.suppressed_mask, BTN_GUIDE | BTN_A);

        // Pressing X while pre-sleep Guide is still unreleased must NOT misfire a Guide+X chord.
        let no_chord = recovery.observe_controller_input(BTN_GUIDE | BTN_X);
        assert_eq!(no_chord.effective_held_mask, BTN_X);
        assert_eq!(no_chord.fresh_presses_mask, BTN_X);
        assert_eq!(no_chord.guide_chord_buttons, 0);
        assert_eq!(no_chord.suppressed_mask, BTN_GUIDE);

        // Clean physical release clears the barrier; subsequent fresh Guide + X chord works.
        let released = recovery.observe_controller_input(0);
        assert_eq!(released.effective_held_mask, 0);
        assert_eq!(released.suppressed_mask, 0);

        let fresh_guide = recovery.observe_controller_input(BTN_GUIDE);
        assert_eq!(fresh_guide.fresh_presses_mask, BTN_GUIDE);
        let fresh_chord = recovery.observe_controller_input(BTN_GUIDE | BTN_X);
        assert_eq!(fresh_chord.fresh_presses_mask, BTN_X);
        assert_eq!(fresh_chord.guide_chord_buttons, BTN_X);

        // Overtaken sleep (PrepareForSleep missed before GUI polled) still clears held Guide + X.
        let _ = recovery.on_wake(start + Duration::from_secs(1), home, true);
        assert_eq!(recovery.held_buttons_mask(), 0);
        let after_overtaken = recovery.observe_controller_input(BTN_GUIDE | BTN_X);
        assert_eq!(after_overtaken.effective_held_mask, 0);
        assert_eq!(after_overtaken.guide_chord_buttons, 0);
        assert_eq!(after_overtaken.suppressed_mask, BTN_GUIDE | BTN_X);
        let _ = recovery.observe_controller_input(0);

        // Post-wake InputPlumber / USB / BT pad re-bind preserves slots cleanly.
        let t_pad = start + Duration::from_secs(1);
        // Immediately on wake, only InputPlumber is back; USB & BT are still re-enumerating.
        let step1 = recovery
            .tick_pad_rebind(t_pad, false, false, || {
                vec![PadDeviceSnapshot {
                    device_id: "inputplumber-virtual-0".into(),
                    transport: PadTransport::InputPlumber,
                    connected: true,
                }]
            })
            .expect("expected rebind step");
        assert!(matches!(
            step1,
            PadRebindStep::Rebind {
                refresh: PadRefreshAction::FullRescan,
                ..
            }
        ));
        // At +250ms, USB and BT pads reconnect -> original slots 0, 1, 2 preserved and settled.
        let step2 = recovery
            .tick_pad_rebind(t_pad + PAD_POLL_INTERVAL, false, false, || {
                vec![
                    PadDeviceSnapshot {
                        device_id: "bt-dualsense-2".into(),
                        transport: PadTransport::Bluetooth,
                        connected: true,
                    },
                    PadDeviceSnapshot {
                        device_id: "inputplumber-virtual-0".into(),
                        transport: PadTransport::InputPlumber,
                        connected: true,
                    },
                    PadDeviceSnapshot {
                        device_id: "usb-xbox-1".into(),
                        transport: PadTransport::Usb,
                        connected: true,
                    },
                ]
            })
            .expect("expected settled bindings");
        assert_eq!(
            step2,
            PadRebindStep::Settled {
                bindings: vec![
                    PadSlotBinding {
                        slot: 0,
                        device_id: "inputplumber-virtual-0".into(),
                        transport: PadTransport::InputPlumber,
                    },
                    PadSlotBinding {
                        slot: 1,
                        device_id: "usb-xbox-1".into(),
                        transport: PadTransport::Usb,
                    },
                    PadSlotBinding {
                        slot: 2,
                        device_id: "bt-dualsense-2".into(),
                        transport: PadTransport::Bluetooth,
                    },
                ],
            }
        );

        // While a game is running, pad rebind MUST stay LiveResyncOnly (never FullRescan).
        let ingame = big_picture_state(Some(620), true);
        recovery.on_prepare_for_sleep(ingame.as_snapshot());
        let t_game = start + Duration::from_secs(5);
        let _ = recovery.on_wake(t_game, ingame, false);
        let step_ingame = recovery
            .tick_pad_rebind(t_game, true, false, || {
                vec![PadDeviceSnapshot {
                    device_id: "inputplumber-virtual-0".into(),
                    transport: PadTransport::InputPlumber,
                    connected: true,
                }]
            })
            .expect("expected live resync step while in-game");
        assert!(matches!(
            step_ingame,
            PadRebindStep::Rebind {
                refresh: PadRefreshAction::LiveResyncOnly,
                ..
            }
        ));
    }

    #[test]
    fn pipewire_audio_reenumeration_recovers_preferred_sink_or_falls_back_without_stalling() {
        let start = Instant::now();
        let speaker = |id| AudioSinkInfo {
            node_id: id,
            name: "alsa_output.sm8750.speaker".into(),
            class: AudioSinkClass::InternalSpeaker,
            available: true,
        };
        let bt = |id| AudioSinkInfo {
            node_id: id,
            name: "bluez_output.AA_BB_CC".into(),
            class: AudioSinkClass::Bluetooth,
            available: true,
        };
        let dummy = AudioSinkInfo {
            node_id: 999,
            name: "auto_null".into(),
            class: AudioSinkClass::NullOrDummy,
            available: true,
        };

        // Case 1: Pre-sleep Bluetooth sink re-enumerates with a new PipeWire node_id after wake.
        let mut recovery = Recovery::default();
        let home = big_picture_state(None, true);
        recovery.observe_audio_sink(bt(42), 10);
        recovery.on_prepare_for_sleep(home.as_snapshot());
        let _ = recovery.on_wake(start, home, false);

        // Right on wake: PipeWire briefly shows only auto_null + internal speaker while BT reconnects.
        assert_eq!(
            recovery.tick_audio_reconciliation(start, || AudioWakeProbe {
                pipewire_connected: true,
                enumeration_epoch: 11,
                default_sink: Some(dummy.clone()),
                available_sinks: vec![dummy.clone(), speaker(12)],
            }),
            Some(AudioWakeStep::Wait(FAST_PROBE_INTERVAL))
        );
        assert!(recovery.audio_reenumeration_detected());

        // At +100ms BT sink re-appears with new node_id 77 while default is still internal speaker.
        assert_eq!(
            recovery.tick_audio_reconciliation(start + FAST_PROBE_INTERVAL, || AudioWakeProbe {
                pipewire_connected: true,
                enumeration_epoch: 12,
                default_sink: Some(speaker(12)),
                available_sinks: vec![speaker(12), bt(77)],
            }),
            Some(AudioWakeStep::SelectDefaultSink {
                node_id: 77,
                name: "bluez_output.AA_BB_CC".into(),
                reason: AudioSwitchReason::PreferredSinkReenumerated,
                next_wait: FAST_PROBE_INTERVAL,
            })
        );

        // At +200ms default sink is confirmed on node 77 -> settled cleanly.
        assert_eq!(
            recovery.tick_audio_reconciliation(start + FAST_PROBE_INTERVAL * 2, || AudioWakeProbe {
                pipewire_connected: true,
                enumeration_epoch: 12,
                default_sink: Some(bt(77)),
                available_sinks: vec![speaker(12), bt(77)],
            }),
            Some(AudioWakeStep::Settled {
                node_id: 77,
                name: "bluez_output.AA_BB_CC".into(),
            })
        );
        assert!(recovery.tick_audio_reconciliation(start + Duration::from_secs(1), || panic!("already settled")).is_none());

        // Case 2: BT headset powered off during sleep -> falls back cleanly to real speaker after external grace.
        let mut fallback = Recovery::default();
        fallback.observe_audio_sink(bt(42), 10);
        fallback.on_prepare_for_sleep(home.as_snapshot());
        let _ = fallback.on_wake(start, home, false);
        assert_eq!(
            fallback.tick_audio_reconciliation(start + AUDIO_EXTERNAL_RECONNECT_GRACE, || AudioWakeProbe {
                pipewire_connected: true,
                enumeration_epoch: 15,
                default_sink: Some(dummy.clone()),
                available_sinks: vec![dummy.clone(), speaker(14)],
            }),
            Some(AudioWakeStep::SelectDefaultSink {
                node_id: 14,
                name: "alsa_output.sm8750.speaker".into(),
                reason: AudioSwitchReason::FallbackFromNullOrMissingSink,
                next_wait: FAST_PROBE_INTERVAL,
            })
        );

        // Case 3: PipeWire unavailable across entire settle budget -> exhausts without stalling.
        let mut stalled = Recovery::default();
        stalled.on_prepare_for_sleep(home.as_snapshot());
        let _ = stalled.on_wake(start, home, false);
        let mut t = start;
        let mut ended = false;
        for _ in 0..40 {
            match stalled.tick_audio_reconciliation(t, || AudioWakeProbe {
                pipewire_connected: false,
                enumeration_epoch: 0,
                default_sink: None,
                available_sinks: Vec::new(),
            }) {
                Some(AudioWakeStep::Wait(d)) => t += d.max(Duration::from_millis(1)),
                Some(AudioWakeStep::ExhaustedNoStall) => {
                    ended = true;
                    break;
                }
                other => panic!("unexpected audio step: {other:?}"),
            }
        }
        assert!(ended);
        assert_eq!(t.saturating_duration_since(start), AUDIO_SETTLE_BUDGET);
    }

    #[test]
    fn running_game_guard_prevents_double_launch_protects_saves_and_restores_aurora_on_exit() {
        let start = Instant::now();
        let mut recovery = Recovery::default();
        let ingame = big_picture_state(Some(1145360), true);
        let home = big_picture_state(None, true);

        // Sleep while game 1145360 is running: launch and cloud save writes are blocked.
        recovery.on_prepare_for_sleep(ingame.as_snapshot());
        assert_eq!(
            recovery.guard_game_launch(1145360, ingame),
            GameLaunchDecision::Block {
                active_app: Some(1145360),
                reason: LaunchBlockReason::SystemSleeping,
            }
        );
        assert_eq!(
            recovery.save_sync_eligibility(ingame),
            SaveSyncEligibility::BlockedWhileSleeping
        );

        // Wake while game survived: NEVER double-launch and NEVER touch active saves.
        let wake = recovery.on_wake(start, ingame, false);
        assert_eq!(
            wake.reconciliation,
            GameReconciliation::GameSurvived {
                app_id: Some(1145360)
            }
        );
        assert_eq!(
            recovery.restore_destination(wake.reconciliation),
            RestoreDestination::KeepGameFocused {
                app_id: Some(1145360)
            }
        );
        assert_eq!(
            recovery.guard_game_launch(1145360, ingame),
            GameLaunchDecision::Block {
                active_app: Some(1145360),
                reason: LaunchBlockReason::ReconciliationPending,
            }
        );
        assert_eq!(
            recovery.save_sync_eligibility(ingame),
            SaveSyncEligibility::BlockedWhileGameActive {
                app_id: Some(1145360),
            }
        );

        // Past the 2s reconciliation window with game still alive -> still blocked as GameSurvivedSuspend.
        assert!(
            recovery
                .tick_game_reconciliation(start + GAME_RECONCILE_WINDOW, true, false)
                .is_none()
        );
        assert_eq!(
            recovery.guard_game_launch(1145360, ingame),
            GameLaunchDecision::Block {
                active_app: Some(1145360),
                reason: LaunchBlockReason::GameSurvivedSuspend,
            }
        );
        assert_eq!(
            recovery.save_sync_eligibility(ingame),
            SaveSyncEligibility::BlockedWhileGameActive {
                app_id: Some(1145360),
            }
        );

        // Next sleep: game dies during suspend -> wake restores Aurora Game Detail cleanly and unlocks saves.
        recovery.on_prepare_for_sleep(ingame.as_snapshot());
        let wake_dead = recovery.on_wake(start + Duration::from_secs(10), home, false);
        assert_eq!(
            wake_dead.reconciliation,
            GameReconciliation::GameExitedRestoreBigPicture {
                app_id: Some(1145360),
            }
        );
        assert!(wake_dead.restore_bigpicture_focus);
        assert_eq!(wake_dead.pad_refresh, PadRefreshAction::FullRescan);
        assert_eq!(
            recovery.restore_destination(wake_dead.reconciliation),
            RestoreDestination::AuroraGameDetail { app_id: 1145360 }
        );
        assert_eq!(recovery.guard_game_launch(1145360, home), GameLaunchDecision::Allow);
        assert_eq!(
            recovery.save_sync_eligibility(home),
            SaveSyncEligibility::SafeToSync
        );
        assert_eq!(
            recovery.display_ownership(),
            DisplayOwnership::AuroraBigPicture {
                preserve_fullscreen: true,
            }
        );

        // Delayed game death 400ms after wake also transitions ownership and unlocks saves cleanly.
        let mut delayed = Recovery::default();
        delayed.on_prepare_for_sleep(ingame.as_snapshot());
        let _ = delayed.on_wake(start, ingame, false);
        assert_eq!(
            delayed.save_sync_eligibility(home),
            SaveSyncEligibility::BlockedWhileGameActive {
                app_id: Some(1145360),
            }
        );
        let exit = delayed
            .tick_game_reconciliation(start + Duration::from_millis(400), false, false)
            .expect("expected delayed exit");
        assert_eq!(exit.app_id, Some(1145360));
        assert!(exit.restore_bigpicture_focus);
        assert_eq!(
            delayed.display_ownership(),
            DisplayOwnership::AuroraBigPicture {
                preserve_fullscreen: true,
            }
        );
        assert_eq!(delayed.guard_game_launch(1145360, home), GameLaunchDecision::Allow);
        assert_eq!(
            delayed.save_sync_eligibility(home),
            SaveSyncEligibility::SafeToSync
        );
        assert_eq!(delayed.dpms_toggles(), 0);
    }

    #[test]
    fn interrupted_download_resumes_cleanly_after_bounded_wifi_recovery_without_duplicates_or_corruption() {
        let start = Instant::now();
        let mut recovery = Recovery::default();
        let home_online = big_picture_state(None, true);

        // Queue with an active download, a queued item, a user-paused item, and an accidental duplicate.
        recovery.observe_downloads(vec![
            DownloadEntry {
                app_id: 1091500,
                state: DownloadTransferState::Active,
                verified_chunks: 420,
                verified_bytes: 420_000_000,
                total_bytes: 1_000_000_000,
                in_flight_unverified_chunks: 4,
            },
            DownloadEntry {
                app_id: 1091500,
                state: DownloadTransferState::Queued,
                verified_chunks: 10,
                verified_bytes: 10_000_000,
                total_bytes: 1_000_000_000,
                in_flight_unverified_chunks: 0,
            },
            DownloadEntry {
                app_id: 620,
                state: DownloadTransferState::Queued,
                verified_chunks: 0,
                verified_bytes: 0,
                total_bytes: 250_000_000,
                in_flight_unverified_chunks: 0,
            },
            DownloadEntry {
                app_id: 440,
                state: DownloadTransferState::PausedByUser,
                verified_chunks: 12,
                verified_bytes: 12_000_000,
                total_bytes: 300_000_000,
                in_flight_unverified_chunks: 0,
            },
        ]);
        assert_eq!(recovery.download_queue().len(), 3);
        assert!(recovery.is_downloading());

        // Enter sleep: active download suspends cleanly, dropping only unverified in-flight chunks.
        recovery.on_prepare_for_sleep(home_online.as_snapshot());
        assert_eq!(recovery.download_queue()[0].state, DownloadTransferState::SuspendedForSleep);
        assert_eq!(recovery.download_queue()[0].verified_chunks, 420);
        assert_eq!(recovery.download_queue()[0].verified_bytes, 420_000_000);
        assert_eq!(recovery.download_queue()[0].in_flight_unverified_chunks, 0);
        assert_eq!(recovery.download_queue()[1].state, DownloadTransferState::Queued);
        assert_eq!(recovery.download_queue()[2].state, DownloadTransferState::PausedByUser);

        // Wake with Wi-Fi dropped -> bounded reconnect grace starts; download waits for Wi-Fi.
        let mut wake_offline = home_online;
        wake_offline.is_online = false;
        wake_offline.is_reconnecting = true;
        let wake = recovery.on_wake(start, wake_offline, false);
        assert!(wake.reconnect_grace_started);
        assert_eq!(
            recovery.reconcile_downloads_after_reconnect(false, false, false),
            DownloadWakeAction::WaitForNetwork
        );

        // Route comes up after immediate t=0 probe + 2 consecutive 100ms polls -> triggers reconnect -> resolves online.
        assert_eq!(
            recovery.tick_reconnect(start, || false, false, true, false),
            Some(ReconnectTick::Wait(FAST_PROBE_INTERVAL))
        );
        assert_eq!(
            recovery.tick_reconnect(start + FAST_PROBE_INTERVAL, || true, false, true, false),
            Some(ReconnectTick::Wait(FAST_PROBE_INTERVAL))
        );
        assert!(matches!(
            recovery.tick_reconnect(start + FAST_PROBE_INTERVAL * 2, || true, false, true, false),
            Some(ReconnectTick::TriggerReconnect { attempt: 1, .. })
        ));
        assert_eq!(
            recovery.tick_reconnect(
                start + Duration::from_secs(1),
                || true,
                true,
                false,
                false,
            ),
            Some(ReconnectTick::Resolved)
        );

        // Once online, download resumes strictly from verified chunk 420 with exact queue order.
        assert_eq!(
            recovery.reconcile_downloads_after_reconnect(true, false, false),
            DownloadWakeAction::ResumeDownload {
                app_id: 1091500,
                verified_chunks: 420,
                verified_bytes: 420_000_000,
                queue_order: vec![1091500, 620, 440],
            }
        );
        // Repeated reconciliation tick must NEVER spawn a duplicate transfer.
        assert_eq!(
            recovery.reconcile_downloads_after_reconnect(true, false, false),
            DownloadWakeAction::NoOp
        );
        assert_eq!(recovery.download_queue()[2].state, DownloadTransferState::PausedByUser);

        // Advance verified progress and run a second sleep/wake where Wi-Fi never returns:
        // verified high-water mark and queue order remain intact cleanly.
        recovery.observe_downloads(vec![
            DownloadEntry {
                app_id: 1091500,
                state: DownloadTransferState::Active,
                verified_chunks: 610,
                verified_bytes: 610_000_000,
                total_bytes: 1_000_000_000,
                in_flight_unverified_chunks: 3,
            },
            DownloadEntry {
                app_id: 620,
                state: DownloadTransferState::Queued,
                verified_chunks: 0,
                verified_bytes: 0,
                total_bytes: 250_000_000,
                in_flight_unverified_chunks: 0,
            },
            DownloadEntry {
                app_id: 440,
                state: DownloadTransferState::PausedByUser,
                verified_chunks: 12,
                verified_bytes: 12_000_000,
                total_bytes: 300_000_000,
                in_flight_unverified_chunks: 0,
            },
        ]);
        let t2 = start + Duration::from_secs(20);
        recovery.on_prepare_for_sleep(home_online.as_snapshot());
        let _ = recovery.on_wake(t2, wake_offline, false);
        assert_eq!(
            recovery.reconcile_downloads_after_reconnect(false, false, true),
            DownloadWakeAction::DeferredOffline {
                interrupted_apps: vec![1091500],
                queue_order: vec![1091500, 620, 440],
            }
        );
        assert_eq!(recovery.download_queue()[0].verified_chunks, 610);
        assert_eq!(recovery.download_queue()[0].verified_bytes, 610_000_000);
        assert_eq!(recovery.download_queue()[0].in_flight_unverified_chunks, 0);
        assert_eq!(recovery.dpms_toggles(), 0);
    }

    #[test]
    fn resume_probes_run_immediately_at_t0_then_100ms_x3_before_stepping_to_250ms() {
        let start = Instant::now();
        let mut recovery = Recovery::default();
        let home_online = big_picture_state(None, true);
        recovery.observe_connected_pads(&[PadDeviceSnapshot {
            device_id: "inputplumber-virtual-0".into(),
            transport: PadTransport::InputPlumber,
            connected: true,
        }]);
        recovery.on_prepare_for_sleep(home_online.as_snapshot());

        let mut wake_offline = home_online;
        wake_offline.is_online = false;
        wake_offline.is_reconnecting = true;
        let wake = recovery.on_wake(start, wake_offline, false);
        assert!(!wake.display.allow_dpms_toggle);

        // Route, display, audio, and pad probes all fire immediately at t = 0,
        // wait 100 ms for the first 3 intervals, then step to 250 ms.
        let expected = [
            FAST_PROBE_INTERVAL,
            FAST_PROBE_INTERVAL,
            FAST_PROBE_INTERVAL,
            ROUTE_POLL_INTERVAL,
            ROUTE_POLL_INTERVAL,
        ];

        let mut t_route = start;
        let mut route_waits = Vec::new();
        for _ in 0..expected.len() {
            let Some(ReconnectTick::Wait(d)) =
                recovery.tick_reconnect(t_route, || false, false, true, false)
            else {
                panic!("expected route Wait");
            };
            route_waits.push(d);
            t_route += d;
        }
        assert_eq!(route_waits, expected);

        let mut t_disp = start;
        let mut disp_waits = Vec::new();
        for _ in 0..expected.len() {
            let Some(DisplayWakeStep::Wait(d)) =
                recovery.tick_display_reconciliation(t_disp, || CompositorWakeProbe {
                    compositor_connected: false,
                    drm_connector_ready: false,
                    active_output_powered: false,
                    direct_scanout_eligible: false,
                    aurora_focused: false,
                    aurora_fullscreen: false,
                    duplicate_fullscreen_windows: false,
                })
            else {
                panic!("expected display Wait");
            };
            disp_waits.push(d);
            t_disp += d;
        }
        assert_eq!(disp_waits, expected);

        let mut t_audio = start;
        let mut audio_waits = Vec::new();
        for _ in 0..expected.len() {
            let Some(AudioWakeStep::Wait(d)) =
                recovery.tick_audio_reconciliation(t_audio, || AudioWakeProbe {
                    pipewire_connected: false,
                    enumeration_epoch: 0,
                    default_sink: None,
                    available_sinks: Vec::new(),
                })
            else {
                panic!("expected audio Wait");
            };
            audio_waits.push(d);
            t_audio += d;
        }
        assert_eq!(audio_waits, expected);

        let mut t_pad = start;
        let mut pad_waits = Vec::new();
        for _ in 0..expected.len() {
            let step = recovery
                .tick_pad_rebind(t_pad, false, false, Vec::new)
                .expect("expected pad step");
            let d = match step {
                PadRebindStep::Rebind { next_wait, .. } | PadRebindStep::Wait(next_wait) => next_wait,
                other => panic!("unexpected pad step: {other:?}"),
            };
            pad_waits.push(d);
            t_pad += d;
        }
        assert_eq!(pad_waits, expected);
        assert_eq!(recovery.dpms_toggles(), 0);
    }

    #[test]
    fn rapid_sleep_wake_cycles_clear_stale_deadlines_suppress_destructive_input_and_restore_launcher_focus() {
        let t0 = Instant::now();
        let mut recovery = Recovery::default();

        // Hold A + Guide right before cycle 1 sleep while a game is running.
        let before_game = big_picture_state(Some(620), true);
        let pre_input = recovery.observe_controller_input(BTN_A | BTN_GUIDE);
        assert_eq!(pre_input.effective_held_mask, BTN_A | BTN_GUIDE);

        // Cycle 1: sleep -> wake (game still reported running, arms 2s reconcile deadline).
        recovery.on_prepare_for_sleep(before_game.as_snapshot());
        assert!(recovery.is_destructive_input_suppressed(t0));
        let w1 = recovery.on_wake(t0, before_game, false);
        assert_eq!(recovery.wake_epoch(), 1);
        assert_eq!(
            w1.reconciliation,
            GameReconciliation::GameSurvived { app_id: Some(620) }
        );
        assert!(recovery.next_reconcile_wait(t0).is_some());
        assert!(recovery.is_destructive_input_suppressed(t0));

        // Cycle 2 (rapid sleep 50ms later before cycle 1 deadlines finish):
        // game exits during sleep, launcher is unfocused on wake.
        let t1 = t0 + Duration::from_millis(50);
        recovery.on_prepare_for_sleep(before_game.as_snapshot());
        assert!(recovery.next_reconcile_wait(t1).is_none());
        let after_exit = big_picture_state(None, true);
        let w2 = recovery.on_wake(t1 + Duration::from_millis(20), after_exit, false);
        assert_eq!(recovery.wake_epoch(), 2);
        assert_eq!(
            w2.reconciliation,
            GameReconciliation::GameExitedRestoreBigPicture { app_id: Some(620) }
        );
        assert!(w2.restore_bigpicture_focus);

        // Held BTN_A from before cycle 1 is still suppressed until physical release.
        let held_after_wake = recovery.observe_controller_input(BTN_A);
        assert_eq!(held_after_wake.fresh_presses_mask, 0);
        assert_eq!(held_after_wake.effective_held_mask, 0);
        assert!(recovery.is_destructive_input_suppressed(t1 + Duration::from_millis(20)));

        // Cycle 3 (rapid overtaken wake 40ms later with no game running):
        // must NOT replay stale GameRunning snapshot and MUST still restore unfocused launcher.
        let t2 = t1 + Duration::from_millis(60);
        let w3 = recovery.on_wake(t2, after_exit, true);
        assert_eq!(recovery.wake_epoch(), 3);
        assert_eq!(w3.reconciliation, GameReconciliation::BigPictureActive);

        // Display wake reconciler on cycle 3 must emit RestoreAuroraFocus when launcher is unfocused.
        let disp_step = recovery
            .tick_display_reconciliation(t2, || CompositorWakeProbe {
                compositor_connected: true,
                drm_connector_ready: true,
                active_output_powered: true,
                direct_scanout_eligible: true,
                aurora_focused: false,
                aurora_fullscreen: false,
                duplicate_fullscreen_windows: false,
            })
            .expect("display step on cycle 3");
        assert_eq!(
            disp_step,
            DisplayWakeStep::RestoreAuroraFocus {
                restore_fullscreen: true,
                deduplicate_fullscreen: false,
            }
        );

        // Physical button release + passing POST_WAKE_INPUT_SETTLE lifts destructive-input suppression.
        let released = recovery.observe_controller_input(0);
        assert_eq!(released.suppressed_mask, 0);
        assert!(recovery.is_destructive_input_suppressed(t2 + Duration::from_millis(100)));
        assert!(!recovery.is_destructive_input_suppressed(t2 + POST_WAKE_INPUT_SETTLE));
        assert_eq!(recovery.dpms_toggles(), 0);
    }
}
