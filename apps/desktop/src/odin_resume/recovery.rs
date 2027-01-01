//! Portable suspend/resume recovery coordinator for Odin 3 (Armada Linux ARM64).
//!
//! Tracks pre-sleep activity (game vs Big Picture UI), pauses transient network
//! error popups across sleep and a bounded post-wake reconnect grace window
//! (reusing the transient boot/DNS retry discipline), reconciles game survival
//! vs exit after wake, schedules safe pad enumeration refreshes, and enforces
//! a strict zero-DPMS-toggle guarantee for Qualcomm SM8750 DSI
//! (`panel-chipone-icna35xx` wedges with `-110` if userland toggles DPMS).

type AppId = u32;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use std::sync::{Mutex, OnceLock};

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use crate::bigpicture::system::armada_power::{ArmadaPowerError, ArgvCommand, BUSCTL_PROGRAM};
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use crate::bigpicture::system::armada_power::{
    self, ArmadaPowerProfile, ArmadaProperty, cmd_get_armada_property, parse_busctl_string,
};
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use crate::bigpicture::system::display_ergonomics::BacklightCurve;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use crate::bigpicture::system::panel_refresh::OdinRefreshRate;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use crate::bigpicture::system::panel_refresh::{self, PanelRefreshStore};

/// Process-wide monotonic wake epoch incremented on every completed wake or
/// logind reconnect cycle so Settings, Quick Access, and Night Mode immediately
/// invalidate stale caches and re-evaluate local time.
static GLOBAL_WAKE_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Returns the process-wide monotonic wake epoch.
pub(crate) fn global_wake_epoch() -> u64 {
    GLOBAL_WAKE_EPOCH.load(Ordering::Acquire)
}

/// Verified Odin 3 DSI backlight sysfs device name (`ae94000.dsi.0`).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) const ODIN3_DSI_BACKLIGHT_DEVICE: &str = "ae94000.dsi.0";

/// Verified Odin 3 DSI backlight sysfs directory (read-only probe; writes go via logind).
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const ODIN3_DSI_BACKLIGHT_SYSFS_DIR: &str = "/sys/class/backlight/ae94000.dsi.0";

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
#[cfg(test)]
pub(crate) const POST_WAKE_INPUT_SETTLE: Duration = Duration::from_millis(300);

/// Bounded InputPlumber / USB / Bluetooth pad re-bind budget after wake.
pub(crate) const PAD_REBIND_BUDGET: Duration = Duration::from_secs(8);

/// Non-blocking controller re-enumeration poll cadence.
pub(crate) const PAD_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Cap on post-wake controller rescan triggers per wake cycle.
pub(crate) const MAX_PAD_RESCAN_ATTEMPTS: usize = 4;

/// Logical controller button bitmask constants used by the sleep-boundary
/// release barrier to guarantee zero stuck buttons and zero phantom chords.
#[cfg(test)]
pub(crate) const BTN_A: u32 = 1 << 0;
#[cfg(test)]
pub(crate) const BTN_B: u32 = 1 << 1;
#[cfg(test)]
pub(crate) const BTN_X: u32 = 1 << 2;
#[cfg(test)]
pub(crate) const BTN_LB: u32 = 1 << 4;
#[cfg(test)]
pub(crate) const BTN_GUIDE: u32 = 1 << 10;

/// Analog trigger press/release hysteresis thresholds for post-wake per-source
/// input reconstruction and Guide+trigger long-press gating.
#[cfg(test)]
pub(crate) const TRIGGER_PRESS_THRESHOLD: f32 = 0.5;
#[cfg(test)]
pub(crate) const TRIGGER_RELEASE_THRESHOLD: f32 = 0.15;

/// Minimum continuous hold duration for a fresh `Guide + LT/RT` long-press.
#[cfg(test)]
pub(crate) const GUIDE_TRIGGER_LONG_PRESS: Duration = Duration::from_millis(350);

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
    playing_revision: u64,
    pub bigpicture_active: bool,
    pub launcher_hidden: bool,
    pub was_online: bool,
    pub wants_offline: bool,
}

impl PreSleepSnapshot {
    /// A native start creates a new revision even if the app ID is reused.
    /// A genuine stop advances once. If a whole stop/start/stop batch drained
    /// before we saw it, the idle launcher is not evidence of *our* game exit.
    fn superseded_by(self, live: Self) -> bool {
        let PreSleepActivity::GameRunning { shortcut, .. } = self.activity else { return false };
        if matches!(live.activity, PreSleepActivity::GameRunning { .. }) {
            self.activity != live.activity || (!shortcut && self.playing_revision != live.playing_revision)
        } else {
            !shortcut && live.playing_revision != self.playing_revision.wrapping_add(1)
        }
    }
}

/// Live launcher/game/network state observed at a wake or reconnect boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CurrentState {
    pub playing_app: Option<AppId>,
    pub playing_revision: u64,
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
        let activity = if let Some(app_id) = self.playing_app.filter(|&id| id != 0) {
            PreSleepActivity::GameRunning { app_id: Some(app_id), shortcut: false }
        } else if self.shortcut_running {
            PreSleepActivity::GameRunning {
                app_id: self.shortcut_profile.filter(|&id| id != 0),
                shortcut: true,
            }
        } else if self.bigpicture_active {
            PreSleepActivity::BigPictureUi
        } else {
            PreSleepActivity::DesktopUi
        };
        PreSleepSnapshot {
            activity,
            playing_revision: self.playing_revision,
            bigpicture_active: self.bigpicture_active,
            launcher_hidden: self.launcher_hidden,
            was_online: self.is_online || self.is_reconnecting,
            wants_offline: self.wants_offline,
        }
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

/// Summary of held buttons and chord latches cleared at a sleep/wake boundary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ControllerSleepReset {
    pub cleared_buttons_mask: u32,
    pub disarmed_chord: bool,
    pub awaiting_release_mask: u32,
}

/// Post-sleep filtered controller state guaranteeing zero stuck keys and zero
/// phantom Guide chords across suspend/wake boundaries.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FilteredControllerInput {
    pub effective_held_mask: u32,
    pub fresh_presses_mask: u32,
    pub guide_chord_buttons: u32,
    pub suppressed_mask: u32,
}

/// Digital left/right analog trigger state derived with press/release hysteresis.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TriggerMask {
    pub left: bool,
    pub right: bool,
}

/// One physical/logical controller source sample fed into post-wake per-source
/// input reconstruction.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SourcePadInput {
    pub device_id: String,
    pub raw_buttons_mask: u32,
    pub lt: f32,
    pub rt: f32,
}

/// Filtered output for one controller source across suspend/wake boundaries.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FilteredSourceInput {
    pub effective_held_mask: u32,
    pub fresh_presses_mask: u32,
    pub guide_chord_buttons: u32,
    pub suppressed_mask: u32,
    pub effective_triggers: TriggerMask,
    pub fresh_triggers: TriggerMask,
    pub suppressed_triggers: TriggerMask,
    pub guide_trigger_long_press: TriggerMask,
    pub baseline_only: bool,
}

/// Physical/virtual transport of a connected controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PadTransport {
    BuiltIn,
    #[cfg(test)]
    InputPlumber,
    Usb,
    Bluetooth,
    Unknown,
}

/// One controller observed during post-wake re-enumeration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PadDeviceSnapshot {
    pub device_id: String,
    pub transport: PadTransport,
    pub connected: bool,
}

/// Take the last observed hardware inventory as-is: neither count nor
/// enumeration order proves a controller's identity or transport.
pub(crate) fn pad_snapshots_from_identities(
    identities: impl IntoIterator<Item = client::pads::ConnectedPadIdentity>,
) -> Vec<PadDeviceSnapshot> {
    use client::pads::WakePadTransport;
    identities.into_iter().filter(|pad| !pad.device_id.trim().is_empty()).map(|pad| {
        let transport = match pad.transport {
            WakePadTransport::BuiltIn => PadTransport::BuiltIn,
            WakePadTransport::Usb => PadTransport::Usb,
            WakePadTransport::Bluetooth => PadTransport::Bluetooth,
            WakePadTransport::Unknown => PadTransport::Unknown,
        };
        PadDeviceSnapshot { device_id: pad.device_id, transport, connected: true }
    }).collect()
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
    /// A fresh awake snapshot after an observation gap, not evidence of a pre-sleep game.
    GameActiveAfterGap { app_id: Option<AppId> },
    /// The previous thaw window ended; an unpaired resume cannot replay its exit.
    GameReconcileExpired { app_id: Option<AppId> },
    GameReplaced { app_id: Option<AppId> },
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
    pub needs_neutral_pad_flush: bool,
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
    // Restoration belongs to the still-current launcher mode, not merely
    // the pre-sleep game. Once revoked a later view cannot revive it.
    restore_bigpicture_focus: bool,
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

#[derive(Clone, Debug, Default)]
struct SourceControllerState {
    effective_held_mask: u32,
    awaiting_release_mask: u32,
    last_raw_mask: u32,
    effective_lt: bool,
    effective_rt: bool,
    awaiting_lt_release: bool,
    awaiting_rt_release: bool,
    last_raw_lt: bool,
    last_raw_rt: bool,
    guide_chord_armed: bool,
    guide_lt_hold_started: Option<Instant>,
    guide_rt_hold_started: Option<Instant>,
    #[cfg(test)]
    guide_lt_hold_fired: bool,
    #[cfg(test)]
    guide_rt_hold_fired: bool,
    #[cfg(test)]
    needs_post_wake_baseline: bool,
}

impl SourceControllerState {
    fn clear_for_boundary(&mut self) -> (u32, bool, u32) {
        let cleared = self.effective_held_mask;
        let disarmed = self.guide_chord_armed
            || self.guide_lt_hold_started.is_some()
            || self.guide_rt_hold_started.is_some();
        self.awaiting_release_mask |= self.effective_held_mask | self.last_raw_mask;
        self.awaiting_lt_release |= self.effective_lt | self.last_raw_lt;
        self.awaiting_rt_release |= self.effective_rt | self.last_raw_rt;
        self.effective_held_mask = 0;
        self.effective_lt = false;
        self.effective_rt = false;
        self.guide_chord_armed = false;
        self.guide_lt_hold_started = None;
        self.guide_rt_hold_started = None;
        #[cfg(test)]
        {
            self.guide_lt_hold_fired = false;
            self.guide_rt_hold_fired = false;
        }
        (cleared, disarmed, self.awaiting_release_mask)
    }

    #[cfg(test)]
    fn has_pending_release(&self) -> bool {
        self.awaiting_release_mask != 0 || self.awaiting_lt_release || self.awaiting_rt_release
    }

    #[cfg(test)]
    fn observe(
        &mut self,
        sample: &SourcePadInput,
        now: Instant,
        sleeping: bool,
        baseline_only: bool,
    ) -> FilteredSourceInput {
        let raw_lt = if self.last_raw_lt || self.awaiting_lt_release {
            sample.lt > TRIGGER_RELEASE_THRESHOLD
        } else {
            sample.lt >= TRIGGER_PRESS_THRESHOLD
        };
        let raw_rt = if self.last_raw_rt || self.awaiting_rt_release {
            sample.rt > TRIGGER_RELEASE_THRESHOLD
        } else {
            sample.rt >= TRIGGER_PRESS_THRESHOLD
        };
        self.last_raw_mask = sample.raw_buttons_mask;
        self.last_raw_lt = raw_lt;
        self.last_raw_rt = raw_rt;

        if sleeping {
            self.awaiting_release_mask |= sample.raw_buttons_mask | self.effective_held_mask;
            self.awaiting_lt_release |= raw_lt | self.effective_lt;
            self.awaiting_rt_release |= raw_rt | self.effective_rt;
            self.effective_held_mask = 0;
            self.effective_lt = false;
            self.effective_rt = false;
            self.guide_chord_armed = false;
            self.guide_lt_hold_started = None;
            self.guide_rt_hold_started = None;
            self.guide_lt_hold_fired = false;
            self.guide_rt_hold_fired = false;
            return FilteredSourceInput {
                suppressed_mask: sample.raw_buttons_mask & self.awaiting_release_mask,
                suppressed_triggers: TriggerMask {
                    left: raw_lt && self.awaiting_lt_release,
                    right: raw_rt && self.awaiting_rt_release,
                },
                baseline_only: true,
                ..Default::default()
            };
        }

        if baseline_only || self.needs_post_wake_baseline {
            self.needs_post_wake_baseline = false;
            self.awaiting_release_mask |= sample.raw_buttons_mask | self.effective_held_mask;
            self.awaiting_lt_release |= raw_lt | self.effective_lt;
            self.awaiting_rt_release |= raw_rt | self.effective_rt;
            self.effective_held_mask = 0;
            self.effective_lt = false;
            self.effective_rt = false;
            self.guide_chord_armed = false;
            self.guide_lt_hold_started = None;
            self.guide_rt_hold_started = None;
            self.guide_lt_hold_fired = false;
            self.guide_rt_hold_fired = false;
            return FilteredSourceInput {
                suppressed_mask: sample.raw_buttons_mask & self.awaiting_release_mask,
                suppressed_triggers: TriggerMask {
                    left: raw_lt && self.awaiting_lt_release,
                    right: raw_rt && self.awaiting_rt_release,
                },
                baseline_only: true,
                ..Default::default()
            };
        }

        // Lift per-control release fences only on an actual physical release.
        self.awaiting_release_mask &= sample.raw_buttons_mask;
        self.awaiting_lt_release &= raw_lt;
        self.awaiting_rt_release &= raw_rt;

        // While Guide from pre-sleep is still unreleased on this source, never
        // allow a Guide chord partner or trigger to turn into a bare press or
        // phantom Guide+trigger long-press even if Guide lifts first.
        if self.awaiting_release_mask & BTN_GUIDE != 0 {
            self.awaiting_release_mask |= sample.raw_buttons_mask & (BTN_A | BTN_X | BTN_LB);
            self.awaiting_lt_release |= raw_lt;
            self.awaiting_rt_release |= raw_rt;
        }

        let suppressed_mask = sample.raw_buttons_mask & self.awaiting_release_mask;
        let allowed_mask = sample.raw_buttons_mask & !self.awaiting_release_mask;
        let fresh_presses_mask = allowed_mask & !self.effective_held_mask;
        self.effective_held_mask = allowed_mask;

        let suppressed_lt = raw_lt && self.awaiting_lt_release;
        let suppressed_rt = raw_rt && self.awaiting_rt_release;
        let allowed_lt = raw_lt && !self.awaiting_lt_release;
        let allowed_rt = raw_rt && !self.awaiting_rt_release;
        let fresh_lt = allowed_lt && !self.effective_lt;
        let fresh_rt = allowed_rt && !self.effective_rt;
        self.effective_lt = allowed_lt;
        self.effective_rt = allowed_rt;

        if fresh_presses_mask & BTN_GUIDE != 0 {
            self.guide_chord_armed = true;
        }
        if allowed_mask & BTN_GUIDE == 0 {
            self.guide_chord_armed = false;
            self.guide_lt_hold_started = None;
            self.guide_rt_hold_started = None;
            self.guide_lt_hold_fired = false;
            self.guide_rt_hold_fired = false;
        }

        let guide_active = self.guide_chord_armed && (allowed_mask & BTN_GUIDE != 0);
        let guide_chord_buttons = if guide_active {
            fresh_presses_mask & !BTN_GUIDE
        } else {
            0
        };

        let step_trigger_hold = |allowed: bool,
                                 fresh: bool,
                                 started: &mut Option<Instant>,
                                 fired: &mut bool|
         -> bool {
            if guide_active && allowed {
                if started.is_none() && fresh {
                    *started = Some(now);
                    *fired = false;
                }
                if let Some(since) = *started
                    && !*fired
                    && now.saturating_duration_since(since) >= GUIDE_TRIGGER_LONG_PRESS
                {
                    *fired = true;
                    return true;
                }
                false
            } else {
                *started = None;
                *fired = false;
                false
            }
        };

        let long_lt = step_trigger_hold(
            allowed_lt,
            fresh_lt,
            &mut self.guide_lt_hold_started,
            &mut self.guide_lt_hold_fired,
        );
        let long_rt = step_trigger_hold(
            allowed_rt,
            fresh_rt,
            &mut self.guide_rt_hold_started,
            &mut self.guide_rt_hold_fired,
        );

        FilteredSourceInput {
            effective_held_mask: allowed_mask,
            fresh_presses_mask,
            guide_chord_buttons,
            suppressed_mask,
            effective_triggers: TriggerMask {
                left: allowed_lt,
                right: allowed_rt,
            },
            fresh_triggers: TriggerMask {
                left: fresh_lt,
                right: fresh_rt,
            },
            suppressed_triggers: TriggerMask {
                left: suppressed_lt,
                right: suppressed_rt,
            },
            guide_trigger_long_press: TriggerMask {
                left: long_lt,
                right: long_rt,
            },
            baseline_only: false,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct ControllerGuard {
    effective_held_mask: u32,
    awaiting_release_mask: u32,
    guide_chord_armed: bool,
    last_reset: ControllerSleepReset,
    sources: std::collections::BTreeMap<String, SourceControllerState>,
    #[cfg(test)]
    wake_continuity_active: bool,
}

impl ControllerGuard {
    fn register_known_source(&mut self, device_id: &str) {
        if device_id.trim().is_empty() {
            return;
        }
        self.sources.entry(device_id.to_owned()).or_default();
    }

    fn retain_connected_sources(&mut self, pads: &[PadDeviceSnapshot]) {
        self.sources.retain(|device_id, _| {
            pads.iter().any(|p| {
                p.connected && !p.device_id.trim().is_empty() && p.device_id == *device_id
            })
        });
    }

    fn retire_continuity(&mut self) {
        #[cfg(test)]
        {
            self.wake_continuity_active = true;
            for src in self.sources.values_mut() {
                src.needs_post_wake_baseline = true;
            }
        }
    }

    fn clear_for_sleep_entry(&mut self) -> ControllerSleepReset {
        #[cfg(test)]
        {
            self.wake_continuity_active = true;
        }
        let mut cleared = self.effective_held_mask;
        let mut disarmed = self.guide_chord_armed;
        self.awaiting_release_mask |= cleared;
        self.effective_held_mask = 0;
        self.guide_chord_armed = false;
        let mut awaiting = self.awaiting_release_mask;
        for src in self.sources.values_mut() {
            let (c, d, a) = src.clear_for_boundary();
            cleared |= c;
            disarmed |= d;
            awaiting |= a;
        }
        let reset = ControllerSleepReset {
            cleared_buttons_mask: cleared,
            disarmed_chord: disarmed,
            awaiting_release_mask: awaiting,
        };
        self.last_reset = reset;
        reset
    }

    fn clear_for_wake_boundary(&mut self, fresh_cycle: bool) -> ControllerSleepReset {
        #[cfg(test)]
        {
            self.wake_continuity_active = true;
        }
        let mut cleared = self.effective_held_mask;
        let mut disarmed = self.guide_chord_armed;
        self.awaiting_release_mask |= cleared;
        self.effective_held_mask = 0;
        self.guide_chord_armed = false;
        let mut awaiting = self.awaiting_release_mask;
        for src in self.sources.values_mut() {
            let (c, d, a) = src.clear_for_boundary();
            cleared |= c;
            disarmed |= d;
            awaiting |= a;
        }
        let reset = if fresh_cycle {
            ControllerSleepReset {
                cleared_buttons_mask: cleared,
                disarmed_chord: disarmed,
                awaiting_release_mask: awaiting,
            }
        } else {
            ControllerSleepReset {
                cleared_buttons_mask: self.last_reset.cleared_buttons_mask | cleared,
                disarmed_chord: self.last_reset.disarmed_chord || disarmed,
                awaiting_release_mask: awaiting,
            }
        };
        self.last_reset = reset;
        reset
    }

    #[cfg(test)]
    fn any_awaiting_release(&self) -> bool {
        self.awaiting_release_mask != 0
            || self.sources.values().any(SourceControllerState::has_pending_release)
    }

    #[cfg(test)]
    fn observe_source(
        &mut self,
        sample: &SourcePadInput,
        now: Instant,
        sleeping: bool,
        baseline_only: bool,
    ) -> FilteredSourceInput {
        let needs_baseline = self.wake_continuity_active;
        let entry = self
            .sources
            .entry(sample.device_id.clone())
            .or_insert_with(|| SourceControllerState {
                needs_post_wake_baseline: needs_baseline,
                ..Default::default()
            });
        entry.observe(sample, now, sleeping, baseline_only)
    }

    #[cfg(test)]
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
    reconcile_slots(previous, observed, false)
}

// Preserve already assigned identities first; a new pad must not temporarily
// take the slot of a sleeping USB/BT pad that has not yet re-enumerated.
fn reconcile_slots(
    previous: &[PadSlotBinding],
    observed: &[PadDeviceSnapshot],
    reserve_missing: bool,
) -> Vec<PadSlotBinding> {
    let mut used = [false; 256];
    let mut bindings = Vec::new();
    for prev in previous {
        if used[usize::from(prev.slot)] { continue; }
        if let Some(pad) = observed.iter().find(|p| p.connected && !p.device_id.trim().is_empty()
            && p.device_id == prev.device_id)
        {
            used[usize::from(prev.slot)] = true;
            bindings.push(PadSlotBinding { slot: prev.slot, device_id: pad.device_id.clone(), transport: pad.transport });
        } else if reserve_missing {
            used[usize::from(prev.slot)] = true;
        }
    }
    let mut free = used.iter().enumerate().filter(|(_, occupied)| !**occupied).map(|(n, _)| n as u8);
    for pad in observed.iter().filter(|p| p.connected && !p.device_id.trim().is_empty()) {
        if bindings.iter().any(|b| b.device_id == pad.device_id) { continue; }
        let Some(slot) = free.next() else { break; };
        bindings.push(PadSlotBinding { slot, device_id: pad.device_id.clone(), transport: pad.transport });
    }
    bindings.sort_unstable_by_key(|b| b.slot);
    bindings
}

#[derive(Clone, Debug)]
struct PadRebindReconciler {
    pre_sleep_bindings: Vec<PadSlotBinding>,
    reservations: Vec<PadSlotBinding>,
    last_refresh_at: Option<Instant>,
    last_bindings: Vec<PadSlotBinding>,
    deadline: Instant,
    next_probe_at: Instant,
    probes: usize,
    attempts: usize,
}

impl PadRebindReconciler {
    /// Snapshot connected pad bindings right before entering sleep so post-wake
    /// reconciliation preserves exact player slots across `s2idle`.
    pub(crate) fn begin_sleep(
        previous: &[PadSlotBinding],
        observed: &[PadDeviceSnapshot],
    ) -> Vec<PadSlotBinding> {
        assign_pad_slots(previous, observed)
    }

    /// Snapshot connected pad bindings when a consecutive second suspend occurs
    /// before the previous wake's pad rebind settled. Keeps unresolved pre-sleep
    /// slot reservations intact so late BT/USB pads cannot swap slots after Wake #2.
    fn begin_sleep_preserving_pending(
        &self,
        observed: &[PadDeviceSnapshot],
    ) -> Vec<PadSlotBinding> {
        let mut used = [false; 256];
        let mut bindings = Vec::new();
        for prev in &self.reservations {
            if used[usize::from(prev.slot)] {
                continue;
            }
            used[usize::from(prev.slot)] = true;
            let transport = observed
                .iter()
                .find(|p| {
                    p.connected
                        && !p.device_id.trim().is_empty()
                        && p.device_id == prev.device_id
                })
                .map_or(prev.transport, |p| p.transport);
            bindings.push(PadSlotBinding {
                slot: prev.slot,
                device_id: prev.device_id.clone(),
                transport,
            });
        }
        let mut free = used
            .iter()
            .enumerate()
            .filter(|(_, occupied)| !**occupied)
            .map(|(n, _)| n as u8);
        for pad in observed
            .iter()
            .filter(|p| p.connected && !p.device_id.trim().is_empty())
        {
            if bindings.iter().any(|b| b.device_id == pad.device_id) {
                continue;
            }
            let Some(slot) = free.next() else {
                break;
            };
            bindings.push(PadSlotBinding {
                slot,
                device_id: pad.device_id.clone(),
                transport: pad.transport,
            });
        }
        bindings.sort_unstable_by_key(|b| b.slot);
        bindings
    }

    fn new(now: Instant, pre_sleep_bindings: Vec<PadSlotBinding>) -> Self {
        Self {
            reservations: pre_sleep_bindings.clone(),
            last_refresh_at: None,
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
        let bindings = reconcile_slots(&self.reservations, &sample, true);
        for pad in &bindings {
            if !self.reservations.iter().any(|r| r.device_id == pad.device_id) {
                self.reservations.push(pad.clone());
            }
        }
        let changed = self.last_bindings != bindings;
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
        // Fast probes observe a single re-enumeration; don't repeatedly tear
        // down the SDL subsystem while the same devices are coming online.
        let repeated = !changed && self.last_refresh_at.is_some();
        let due = !repeated || self.last_refresh_at.is_some_and(|at|
            now.saturating_duration_since(at) >= Duration::from_secs(1));
        if due && self.attempts < MAX_PAD_RESCAN_ATTEMPTS {
            let refresh = if repeated && refresh == PadRefreshAction::FullRescan {
                PadRefreshAction::LiveResyncOnly
            } else { refresh };
            self.last_refresh_at = Some(now);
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

// The wake path and per-game switcher use one portable ownership decision.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TargetWrite { Unchanged, Write, Superseded }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn target_write_plan(apply: bool, owned: Option<&[String]>, ids: &[String],
    current: &[String], requested: &[String]) -> TargetWrite {
    // IDs are sorted owner/path/type triples, not merely advertised capabilities.
    if !apply && owned != Some(ids) { return TargetWrite::Superseded; }
    let mut current: Vec<_> = current.iter().collect();
    let mut desired: Vec<_> = requested.iter().collect();
    current.sort_unstable();
    desired.sort_unstable();
    if current == desired { TargetWrite::Unchanged } else { TargetWrite::Write }
}

/// Read-only post-wake InputPlumber `CompositeDevice0` D-Bus health snapshot.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ControllerDbusHealth {
    pub enabled: bool,
    pub intercept_mode: u32,
    pub target_devices: Vec<String>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl ControllerDbusHealth {
    /// Returns `true` when InputPlumber reports `Enabled == true`,
    /// `InterceptMode == 0` (not stuck in menu intercept), and at least one
    /// active gamepad target device.
    pub(crate) fn is_healthy(&self) -> bool {
        self.enabled
            && self.intercept_mode == 0
            && self.target_devices.len() <= 16
            && self.target_devices.iter().enumerate().all(|(i, p)| !self.target_devices[..i].contains(p)
                && p.strip_prefix("/org/shadowblip/InputPlumber/devices/target/")
                    .is_some_and(|leaf| !leaf.is_empty() && leaf.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')))
            && self.target_devices.iter().any(|path| path
                .strip_prefix("/org/shadowblip/InputPlumber/devices/target/gamepad")
                .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit())))
    }
}

/// Read-only snapshot of pre-sleep DSI backlight hardware values.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PreSleepBacklightSnapshot {
    pub raw: u32,
    pub max: u32,
}

/// Pre-sleep display/power effects snapshot captured on `PrepareForSleep(true)`
/// so post-wake reconciliation can detect and restore drift without ever issuing DPMS.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PreSleepEffectsSnapshot {
    backlight: Option<PreSleepBacklightSnapshot>,
    panel_refresh: Option<OdinRefreshRate>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
static LAST_PRE_SLEEP_EFFECTS: OnceLock<Mutex<PreSleepEffectsSnapshot>> = OnceLock::new();

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn pre_sleep_effects_store() -> &'static Mutex<PreSleepEffectsSnapshot> {
    LAST_PRE_SLEEP_EFFECTS.get_or_init(|| Mutex::new(PreSleepEffectsSnapshot::default()))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn read_sysfs_u32(path: &str) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse::<u32>().ok()
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn read_odin3_dsi_backlight_snapshot() -> Option<PreSleepBacklightSnapshot> {
    read_odin3_dsi_backlight()
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn read_odin3_dsi_backlight() -> Option<PreSleepBacklightSnapshot> {
    let raw = read_sysfs_u32(&format!("{ODIN3_DSI_BACKLIGHT_SYSFS_DIR}/brightness"))?;
    let max = read_sysfs_u32(&format!("{ODIN3_DSI_BACKLIGHT_SYSFS_DIR}/max_brightness"))?;
    (max > 0).then_some(PreSleepBacklightSnapshot { raw, max })
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn capture_pre_sleep_effects_snapshot() {
    let snap = PreSleepEffectsSnapshot {
        backlight: read_odin3_dsi_backlight(),
        panel_refresh: PanelRefreshStore::global()
            .lock()
            .ok()
            .map(|s| s.current_target_rate()),
    };
    if let Ok(mut guard) = pre_sleep_effects_store().lock() {
        *guard = snap;
    }
}

/// Pure post-wake backlight floor recovery planner.
///
/// If live DSI backlight dropped below `BacklightCurve::safe_min_visible_floor(max)`
/// (e.g. `< 41` on `max = 4095`) while pre-sleep brightness was `>= floor`, returns
/// the clamped pre-sleep raw brightness to restore via `logind` `SetBrightness`
/// (zero DPMS toggles).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn plan_post_wake_backlight_restore(
    pre_sleep: Option<PreSleepBacklightSnapshot>,
    live_raw: u32,
    live_max: u32,
) -> Option<u32> {
    let max = if live_max > 0 {
        live_max
    } else {
        pre_sleep.map_or(0, |s| s.max)
    };
    if max == 0 {
        return None;
    }
    let floor = BacklightCurve::safe_min_visible_floor(max);
    if live_raw >= floor {
        return None;
    }
    let prev = pre_sleep?;
    if prev.raw < floor {
        return None;
    }
    Some(prev.raw.clamp(floor, max))
}

/// Build a validated `busctl --system` command invoking `logind` `SetBrightness`
/// (zero DPMS toggles, zero shell interpolation, strictly rejecting `/run/vela-npu/power/`).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn build_logind_set_brightness_cmd(
    device: &str,
    raw_brightness: u32,
) -> Result<ArgvCommand, ArmadaPowerError> {
    debug_assert!(!ALLOW_USERLAND_DPMS_TOGGLE);
    if device.is_empty()
        || device.len() > 64
        || !device.as_bytes()[0].is_ascii_alphanumeric()
        || !device
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(ArmadaPowerError::InvalidCommand {
            reason: "invalid backlight device identifier".to_owned(),
        });
    }
    let cmd = ArgvCommand::new(
        BUSCTL_PROGRAM,
        vec![
            "--system".to_owned(),
            "call".to_owned(),
            "org.freedesktop.login1".to_owned(),
            "/org/freedesktop/login1/session/auto".to_owned(),
            "org.freedesktop.login1.Session".to_owned(),
            "SetBrightness".to_owned(),
            "ssu".to_owned(),
            "backlight".to_owned(),
            device.to_owned(),
            raw_brightness.to_string(),
        ],
    );
    cmd.validate()?;
    let joined = format!("{} {}", cmd.program, cmd.args.join(" "));
    if command_toggles_dpms(&joined) {
        return Err(ArmadaPowerError::InvalidCommand {
            reason: "userland DPMS toggle is forbidden on Odin 3 DSI".to_owned(),
        });
    }
    Ok(cmd)
}

/// Pure post-wake refresh rate drift planner: returns `Some(expected)` when the
/// live `DSI-1` refresh rate differs from the persisted target.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn plan_post_wake_refresh_reassert(
    expected: OdinRefreshRate,
    live: Option<OdinRefreshRate>,
) -> Option<OdinRefreshRate> {
    (live != Some(expected)).then_some(expected)
}

/// A complete short-list observation, not a preference for the default sink.
/// If any inventory row is malformed, absence from that list is not proof.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Debug, PartialEq, Eq)]
struct PactlAudioSnapshot {
    default_id: u32,
    default_name: String,
    sinks: std::collections::BTreeMap<u32, String>,
    inputs: std::collections::BTreeMap<u32, PactlSinkInput>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Debug, PartialEq, Eq)]
struct PactlSinkInput {
    sink_id: u32,
    client_id: Option<u32>,
    driver: String,
    sample_spec: String,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn pactl_short_index(value: &str) -> Option<u32> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // PA_INVALID_INDEX cannot identify an original device or a client.
    value.parse::<u32>().ok().filter(|&id| id != u32::MAX)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn pactl_short_columns(line: &str) -> Option<[&str; 5]> {
    // The short-form lists have five tab-separated fields; the sample spec
    // itself includes spaces. Truncated/ambiguous rows cannot certify absence.
    let mut parts = line.split('\t');
    let cols = [parts.next()?, parts.next()?, parts.next()?, parts.next()?, parts.next()?];
    (parts.next().is_none()
        && cols.iter().all(|p| !p.trim().is_empty() && !p.chars().any(char::is_control)))
        .then_some(cols)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn pactl_default_name(text: &str) -> Option<&str> {
    let mut lines = text.lines();
    let name = lines.next()?;
    (!name.is_empty() && lines.next().is_none()
        && !name.chars().any(|c| c.is_control() || c.is_whitespace())).then_some(name)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn parse_pactl_audio_snapshot(
    default_sink: Option<&str>,
    sinks_short: &str,
    inputs_short: &str,
) -> Option<PactlAudioSnapshot> {
    let default_name = pactl_default_name(default_sink?)?;
    let mut sinks = std::collections::BTreeMap::new();
    let mut names = std::collections::BTreeSet::new();
    for line in sinks_short.lines() {
        let [id, name, _driver, _sample_spec, state] = pactl_short_columns(line)?;
        let id = pactl_short_index(id)?;
        // A suspended sink is still a present route. Do not call it lost.
        if !matches!(state, "RUNNING" | "IDLE" | "SUSPENDED")
            || name.chars().any(char::is_whitespace)
            || !names.insert(name)
            || sinks.insert(id, name.to_owned()).is_some()
        {
            return None;
        }
    }
    let default_id = sinks.iter().find_map(|(&id, name)| (name == default_name).then_some(id))?;

    let mut inputs = std::collections::BTreeMap::new();
    for line in inputs_short.lines() {
        let [id, sink, client, driver, sample_spec] = pactl_short_columns(line)?;
        // Internal streams may have no client. That is not a corrupt
        // inventory, but it gives no stable owner witness for a move.
        let client_id = if matches!(client, "-" | "4294967295") {
            None
        } else {
            Some(pactl_short_index(client)?)
        };
        let input = PactlSinkInput {
            sink_id: pactl_short_index(sink)?,
            client_id,
            driver: driver.to_owned(),
            sample_spec: sample_spec.to_owned(),
        };
        if inputs.insert(pactl_short_index(id)?, input).is_some() {
            return None;
        }
    }
    Some(PactlAudioSnapshot { default_id, default_name: default_name.to_owned(), sinks, inputs })
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl PactlAudioSnapshot {
    fn has_orphan(&self, input_id: u32) -> bool {
        self.inputs.get(&input_id).is_some_and(|input| {
            input.client_id.is_some() && !self.sinks.contains_key(&input.sink_id)
        })
    }
}

/// Double-confirm the same input/route and the same present default target.
/// An intentional non-default route is never an orphan merely because it
/// differs from the default. A changed route or client is a new observation,
/// not permission to move the successor stream.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn confirm_pactl_orphan_move(
    before: &PactlAudioSnapshot,
    fresh: &PactlAudioSnapshot,
    input_id: u32,
) -> Option<u32> {
    (before.default_id == fresh.default_id
        && before.default_name == fresh.default_name
        && before.has_orphan(input_id)
        && fresh.has_orphan(input_id)
        && before.inputs.get(&input_id) == fresh.inputs.get(&input_id))
        .then_some(fresh.default_id)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn observe_pactl_audio() -> Option<PactlAudioSnapshot> {
    fn read(args: &[&str]) -> Option<String> {
        std::process::Command::new("pactl")
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
    }
    let default = read(&["get-default-sink"])?;
    let inputs = read(&["list", "short", "sink-inputs"])?;
    let sinks = read(&["list", "short", "sinks"])?;
    // The default must also survive the observation itself.
    if pactl_default_name(&read(&["get-default-sink"])?)? != pactl_default_name(&default)? {
        return None;
    }
    parse_pactl_audio_snapshot(Some(&default), &sinks, &inputs)
}

/// Best-effort post-wake PipeWire / PulseAudio default sink unsuspend plus
/// strictly proven orphan recovery. Pure argv, no shell/DPMS.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn reconcile_pipewire_audio_post_wake_linux() -> usize {
    use std::process::Command;

    let _ = Command::new("pactl")
        .args(["suspend-sink", "@DEFAULT_SINK@", "0"])
        .status();

    let Some(before) = observe_pactl_audio() else {
        return 0;
    };
    let mut moved = 0usize;
    for &input_id in before.inputs.keys() {
        if !before.has_orphan(input_id) {
            continue;
        }
        // Re-read all evidence for each candidate immediately before the
        // move, rather than applying one stale batch of decisions.
        let Some(fresh) = observe_pactl_audio() else {
            break;
        };
        let Some(target_id) = confirm_pactl_orphan_move(&before, &fresh, input_id) else {
            continue;
        };
        if Command::new("pactl")
            .args(["move-sink-input", &input_id.to_string(), &target_id.to_string()])
            .status()
            .is_ok_and(|s| s.success())
        {
            moved += 1;
        }
    }
    moved
}

/// W06.07 zero-DPMS post-wake effects reconciler for Odin 3:
/// 1. Restores DSI-1 backlight via `logind` `SetBrightness` if it dropped below
///    `BacklightCurve::safe_min_visible_floor(max)`.
/// 2. Re-applies persisted `panel_refresh` target if `DSI-1` drifted across `s2idle`.
/// 3. Reads the current Armada profile and kernel charge threshold. A wake is
///    not a user request to set power policy or reapply an older game's limits.
/// 4. Unsuspends default PipeWire sink and re-routes orphaned `sink-inputs`.
/// Never toggles DPMS (`ALLOW_USERLAND_DPMS_TOGGLE == false`) and never writes to
/// `/run/vela-npu/power/`.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
async fn reconcile_post_wake_effects_linux() {
    debug_assert!(!ALLOW_USERLAND_DPMS_TOGGLE);
    let snap = pre_sleep_effects_store()
        .lock()
        .map(|g| *g)
        .unwrap_or_default();
    let expected_refresh = PanelRefreshStore::global()
        .lock()
        .ok()
        .map(|s| s.current_target_rate())
        .or(snap.panel_refresh);

    let _ = tokio::time::timeout(Duration::from_millis(1600), tokio::task::spawn_blocking(move || {
        let mut backlight_restored = false;
        if let Some(live_bl) = read_odin3_dsi_backlight()
            && let Some(target_raw) =
                plan_post_wake_backlight_restore(snap.backlight, live_bl.raw, live_bl.max)
            && let Ok(cmd) = build_logind_set_brightness_cmd(ODIN3_DSI_BACKLIGHT_DEVICE, target_raw)
            && let Ok(mut std_cmd) = cmd.to_std_command()
        {
            backlight_restored = std_cmd.status().is_ok_and(|s| s.success());
        }

        let mut refresh_reapplied = false;
        if let Some(expected) = expected_refresh {
            let live = panel_refresh::probe_live_odin3_refresh_rate();
            if let Some(rate) = plan_post_wake_refresh_reassert(expected, live) {
                refresh_reapplied = panel_refresh::apply_odin3_refresh_rate(rate).is_ok();
            }
        }

        let observed_profile = cmd_get_armada_property(ArmadaProperty::Profile)
            .to_std_command().ok()
            .and_then(|mut c| c.output().ok())
            .filter(|out| out.status.success())
            .and_then(|out| String::from_utf8(out.stdout).ok())
            .and_then(|raw| parse_busctl_string(&raw).ok())
            .and_then(|s| ArmadaPowerProfile::parse_dbus(&s).ok());
        let observed_charge_limit_pct = armada_power::probe_system_charge_limit().current_threshold_pct;
        let pipewire_inputs_recovered = reconcile_pipewire_audio_post_wake_linux();

        tracing::info!(
            backlight_restored,
            refresh_reapplied,
            ?observed_profile,
            ?observed_charge_limit_pct,
            pipewire_inputs_recovered,
            dpms_toggles = 0usize,
            "Odin W06.07 post-wake effects reconciliation completed"
        );
    }))
    .await;
}

/// Strictly read-only post-wake D-Bus health check against InputPlumber
/// (`Enabled == true`, `InterceptMode == 0`, `TargetDevices` intact), paired
/// concurrently with zero-DPMS W06.07 post-wake effects reconciliation.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) async fn check_inputplumber_wake_health() -> Option<ControllerDbusHealth> {
    let (health, ()) = tokio::join!(
        check_inputplumber_wake_health_only(),
        reconcile_post_wake_effects_linux(),
    );
    health
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
async fn check_inputplumber_wake_health_only() -> Option<ControllerDbusHealth> {
    use zbus::{
        Connection, Proxy,
        proxy::{CacheProperties, MethodFlags},
        zvariant::OwnedValue,
    };

    const BUS: &str = "org.shadowblip.InputPlumber";
    const DEVICE: &str = "/org/shadowblip/InputPlumber/CompositeDevice0";
    const COMPOSITE: &str = "org.shadowblip.Input.CompositeDevice";

    tokio::time::timeout(Duration::from_secs(1), async {
        let bus = Connection::system().await.ok()?;
        let dbus = zbus::proxy::Builder::<Proxy>::new(&bus)
            .destination("org.freedesktop.DBus")
            .ok()?
            .path("/org/freedesktop/DBus")
            .ok()?
            .interface("org.freedesktop.DBus")
            .ok()?
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .ok()?;
        let owner: String = dbus
            .call_with_flags("GetNameOwner", MethodFlags::NoAutoStart.into(), &(BUS,))
            .await
            .ok()??;
        if !owner.starts_with(':') {
            return None;
        }
        let props = zbus::proxy::Builder::<Proxy>::new(&bus)
            .destination(owner.as_str())
            .ok()?
            .path(DEVICE)
            .ok()?
            .interface("org.freedesktop.DBus.Properties")
            .ok()?
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .ok()?;

        // `Enabled` may not exist on all InputPlumber versions; default true if property is absent.
        let enabled = match props
            .call_with_flags::<_, _, OwnedValue>(
                "Get",
                MethodFlags::NoAutoStart.into(),
                &(COMPOSITE, "Enabled"),
            )
            .await
        {
            Ok(Some(val)) => bool::try_from(val).unwrap_or(true),
            _ => true,
        };
        let intercept_val: OwnedValue = props
            .call_with_flags(
                "Get",
                MethodFlags::NoAutoStart.into(),
                &(COMPOSITE, "InterceptMode"),
            )
            .await
            .ok()??;
        let intercept_mode = u32::try_from(intercept_val).ok()?;
        let targets_val: OwnedValue = props
            .call_with_flags(
                "Get",
                MethodFlags::NoAutoStart.into(),
                &(COMPOSITE, "TargetDevices"),
            )
            .await
            .ok()??;
        let target_devices = Vec::<String>::try_from(targets_val).ok()?;
        // A reply from the old unique name can outlive a daemon replacement.
        let after: String = dbus.call_with_flags("GetNameOwner", MethodFlags::NoAutoStart.into(), &(BUS,))
            .await.ok()??;
        if after != owner { return None; }
        Some(ControllerDbusHealth {
            enabled,
            intercept_mode,
            target_devices,
        })
    })
    .await
    .ok()
    .flatten()
}

type DownloadWorker = (AppId, u64);

/// A sleep pause belongs to one concrete transfer, not every row sharing its app ID.
/// The client can pause/resume only its single active worker; queued, held, or
/// replaced workers must never acquire this ticket.
#[derive(Default, Debug)]
pub(crate) struct SleepDownloads {
    owned: Option<DownloadWorker>,
    saw_paused: bool,
    pending_download_resume: Option<Instant>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DownloadResumeTick {
    Wait(Duration),
    Resume(AppId),
}

impl SleepDownloads {
    fn prepare(&mut self, now: Instant) {
        if self.pending_download_resume.is_some_and(|until| now >= until) {
            *self = Self::default();
        }
        // A bounce invalidates the old wake deadline, not a still-owned pause.
        self.pending_download_resume = None;
    }

    /// Capture only a transfer we actually ask the client to pause.
    pub(crate) fn capture(&mut self, candidate: Option<(DownloadWorker, bool)>) -> Option<AppId> {
        let previous = self.owned;
        if let Some((worker, paused)) = candidate {
            if previous == Some(worker) && !(self.saw_paused && !paused) {
                self.saw_paused |= paused;
                return None;
            }
            if !paused {
                self.owned = Some(worker);
                self.saw_paused = false;
                return Some(worker.0);
            }
        }
        *self = Self::default();
        None
    }

    fn wake(&mut self, now: Instant) {
        if self.owned.is_some() {
            // Duplicate wake notifications must not extend the original budget.
            self.pending_download_resume.get_or_insert(now + RECONNECT_GRACE_BUDGET);
        }
    }

    pub(crate) fn pending(&self) -> bool {
        self.pending_download_resume.is_some()
    }

    /// If the owner resumes manually, a later manual pause is no longer ours.
    pub(crate) fn observe_progress(&mut self, worker: Option<DownloadWorker>, paused: bool) {
        if self.owned.is_some() && self.owned == worker {
            if self.saw_paused && !paused {
                *self = Self::default();
            } else {
                self.saw_paused |= paused;
            }
        }
    }

    pub(crate) fn tick(
        &mut self,
        now: Instant,
        current: CurrentState,
        candidate: Option<(DownloadWorker, bool)>,
    ) -> Option<DownloadResumeTick> {
        let until = self.pending_download_resume?;
        if let Some((worker, paused)) = candidate
            && Some(worker) == self.owned
            && !current.demo
            && !current.wants_offline
            && now < until
        {
            self.observe_progress(Some(worker), paused);
            self.owned?;
            if !current.is_online {
                // Link events wake the UI. Only schedule the expiry, never a spin.
                return Some(DownloadResumeTick::Wait(until - now));
            }
            *self = Self::default();
            return Some(DownloadResumeTick::Resume(worker.0));
        }
        // Expired, replaced, cancelled or explicitly offline: stay paused.
        *self = Self::default();
        None
    }
}

/// Stateful suspend/resume recovery coordinator owned by `SteamApp`.
#[derive(Default, Debug)]
pub(crate) struct Recovery {
    pub(crate) sleep_downloads: SleepDownloads,
    phase: Phase,
    last_awake: Option<PreSleepSnapshot>,
    pre_sleep: Option<PreSleepSnapshot>,
    pending_reconcile: Option<PendingReconcile>,
    // Keep the expired game identity even after its timer is removed. A
    // later unpaired Resume can otherwise open a new window for it.
    expired_reconcile: Option<PreSleepSnapshot>,
    // Once per hidden interval unless there is a new prepare edge.
    hidden_focus_restore_issued: bool,
    reconnect: Option<ReconnectGrace>,
    deferred_connection_error: Option<DeferredConnectionError>,
    suppressed_network_popups: usize,
    dpms_toggles: usize,
    controller: ControllerGuard,
    pad_bindings: Vec<PadSlotBinding>,
    pad_rebind: Option<PadRebindReconciler>,
    wake_epoch: u64,
    #[cfg(test)]
    last_wake_at: Option<Instant>,
}

impl Recovery {
    /// Keep the latest awake activity fresh so that even if the kernel freezes
    /// the UI thread across a `PrepareForSleep(true)` -> `PrepareForSleep(false)`
    /// pair, wake reconciliation still knows whether a game was running.
    pub(crate) fn observe_awake(&mut self, snapshot: PreSleepSnapshot) {
        self.forget_expired_reconcile(snapshot);
        if self.phase != Phase::Sleeping && !snapshot.launcher_hidden {
            self.hidden_focus_restore_issued = false;
        }
        // A replacement is not the pre-sleep game exiting during thaw.
        if self.pending_reconcile.is_some_and(|p| p.snapshot.superseded_by(snapshot)) {
            self.pending_reconcile = None;
        }
        if let Some(pending) = self.pending_reconcile.as_mut() {
            if !snapshot.bigpicture_active {
                pending.restore_bigpicture_focus = false;
            }
        }
        if self.phase != Phase::Sleeping && self.pending_reconcile.is_none() {
            self.last_awake = Some(snapshot);
            // Synthetic recovery tests must not queue panel hardware work on ARM either.
            #[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
            panel_refresh::reconcile_active_game_refresh_background(snapshot.activity.app_id());
        }
    }

    /// Record currently connected controller inventory while awake so post-wake
    /// reconnection preserves slot bindings cleanly.
    pub(crate) fn observe_connected_pads(&mut self, pads: &[PadDeviceSnapshot]) {
        if self.phase != Phase::Sleeping && self.pad_rebind.is_none() {
            self.controller.retain_connected_sources(pads);
            for pad in pads
                .iter()
                .filter(|p| p.connected && !p.device_id.trim().is_empty())
            {
                self.controller.register_known_source(&pad.device_id);
            }
            self.pad_bindings = assign_pad_slots(&self.pad_bindings, pads);
        }
    }

    /// Filter controller button state across sleep boundaries to guarantee zero
    /// stuck held buttons and zero phantom Guide chords on wake.
    #[cfg(test)]
    pub(crate) fn observe_controller_input(
        &mut self,
        raw_held_mask: u32,
    ) -> FilteredControllerInput {
        self.controller
            .observe(raw_held_mask, self.phase == Phase::Sleeping)
    }

    /// Reconstruct post-wake controller input per physical/logical source
    /// (`device_id`), preserving Guide+trigger long-press fences, per-control
    /// release barriers, and first-real-button admission across BT/USB swaps
    /// and consecutive suspends.
    #[cfg(test)]
    pub(crate) fn observe_source_input(
        &mut self,
        sample: &SourcePadInput,
        now: Instant,
        baseline_only: bool,
    ) -> FilteredSourceInput {
        self.controller.observe_source(
            sample,
            now,
            self.phase == Phase::Sleeping,
            baseline_only,
        )
    }

    /// Handle `logind` `PrepareForSleep(true)`.
    pub(crate) fn on_prepare_for_sleep(&mut self, current: PreSleepSnapshot) -> SleepEffects {
        self.sleep_downloads.prepare(Instant::now());
        self.phase = Phase::Sleeping;
        self.pre_sleep = Some(current);
        self.last_awake = Some(current);
        self.expired_reconcile = None;
        self.pending_reconcile = None;
        self.reconnect = None;
        self.deferred_connection_error = None;
        if let Some(reconciler) = self.pad_rebind.take() {
            self.pad_bindings = reconciler.reservations;
        }
        #[cfg(test)]
        {
            self.last_wake_at = None;
        }
        self.controller.clear_for_sleep_entry();
        // The production sampler reads sysfs. Unit tests use only captured data.
        #[cfg(all(not(test), target_os = "linux", target_arch = "aarch64"))]
        capture_pre_sleep_effects_snapshot();
        SleepEffects {
            snapshot: current,
            pause_network_popups: true,
            display: DisplayRecoveryPlan::before_sleep(),
        }
    }

    /// Snapshot connected pads right before releasing the `logind` sleep delay inhibitor.
    pub(crate) fn begin_sleep_pads(&mut self, pads: &[PadDeviceSnapshot]) {
        for pad in pads
            .iter()
            .filter(|p| p.connected && !p.device_id.trim().is_empty())
        {
            self.controller.register_known_source(&pad.device_id);
        }
        if let Some(reconciler) = &mut self.pad_rebind {
            self.pad_bindings = reconciler.begin_sleep_preserving_pending(pads);
            reconciler.reservations = self.pad_bindings.clone();
        } else {
            self.pad_bindings = PadRebindReconciler::begin_sleep(&self.pad_bindings, pads);
        }
    }

    /// Handle `logind` `PrepareForSleep(false)`.
    pub(crate) fn on_wake(
        &mut self,
        now: Instant,
        current: CurrentState,
        overtook_prepare: bool,
    ) -> WakeEffects {
        self.sleep_downloads.wake(now);
        self.finish_wake(now, current, overtook_prepare, false)
    }

    /// Handle `Action::Reconnected` after a `logind` observation gap.
    pub(crate) fn on_reconnected(&mut self, now: Instant, current: CurrentState) -> WakeEffects {
        // A monitor gap is not a confirmed sleep/wake. Unless there was a
        // genuine prepare snapshot, only the current mode may seed work;
        // a coalesced MonitorLost/Reconnected can bypass on_monitor_lost().
        self.controller.retire_continuity();
        self.pending_reconcile = None;
        self.pad_rebind = None;
        if self.pre_sleep.is_none() {
            self.last_awake = Some(current.as_snapshot());
        }
        // Even a remembered prepare does not prove that input stayed quiet
        // through a monitor gap. Retire physical controls before reprobe.
        WakeEffects {
            needs_neutral_pad_flush: true,
            ..self.finish_wake(now, current, false, true)
        }
    }

    /// Handle `Action::MonitorLost`. Never leaves popups paused indefinitely,
    /// always clears held input latches, and never infers a wake-up or DPMS change.
    pub(crate) fn on_monitor_lost(&mut self) {
        self.controller.clear_for_sleep_entry();
        self.controller.retire_continuity();
        // An observation gap retires all bounded old focus/rebind work.
        // Preserve the real explicit prepare snapshot (if any) for a later
        // verified current awake snapshot, but never replay a prior wake.
        self.pending_reconcile = None;
        self.pad_rebind = None;
        if self.pre_sleep.is_none() {
            self.last_awake = None;
        }
        if self.phase == Phase::Sleeping {
            self.sleep_downloads = SleepDownloads::default();
            self.phase = Phase::Awake;
        }
    }

    fn forget_expired_reconcile(&mut self, live: PreSleepSnapshot) {
        if self.expired_reconcile.is_some_and(|old| {
            old.superseded_by(live)
                || (!matches!(live.activity, PreSleepActivity::GameRunning { .. })
                    && !live.launcher_hidden)
        }) {
            self.expired_reconcile = None;
        }
    }

    fn finish_wake(
        &mut self,
        now: Instant,
        current: CurrentState,
        overtook_prepare: bool,
        monitor_reconnect: bool,
    ) -> WakeEffects {
        let had_prepare = self.pre_sleep.is_some();
        if had_prepare || overtook_prepare || !current.launcher_hidden {
            self.hidden_focus_restore_issued = false;
        }

        // A resume without a new prepare edge can follow a monitor reconnect.
        // It must carry the original game's deadline and any veto caused by
        // a launcher-mode change, not reacquire the old focus authorization.
        let carried_reconcile = if had_prepare || overtook_prepare {
            None
        } else {
            self.pending_reconcile
        };
        let live = current.as_snapshot();
        if had_prepare || overtook_prepare {
            self.expired_reconcile = None;
        } else {
            self.forget_expired_reconcile(live);
            if let Some(pending) = carried_reconcile.filter(|pending| {
                now > pending.deadline && !pending.snapshot.superseded_by(live)
            }) {
                self.expired_reconcile = Some(pending.snapshot);
            }
        }
        let route_owned = carried_reconcile
            .is_none_or(|pending| pending.restore_bigpicture_focus && now <= pending.deadline);
        let may_restore_focus = route_owned && !self.hidden_focus_restore_issued;
        self.wake_epoch = self.wake_epoch.saturating_add(1);
        GLOBAL_WAKE_EPOCH.fetch_add(1, Ordering::AcqRel);
        #[cfg(test)]
        {
            self.last_wake_at = Some(now);
        }
        let needs_neutral_pad_flush = overtook_prepare || !had_prepare;
        self.controller.clear_for_wake_boundary(needs_neutral_pad_flush);

        let snapshot = self
            .pre_sleep
            .take()
            .or(self.last_awake)
            .unwrap_or_else(|| current.as_snapshot());
        let game_running_now = current.game_running();

        let (reconciliation, pad_refresh, restore_bigpicture_focus) = match snapshot.activity {
            _ if self.expired_reconcile.is_some() => {
                // Still perform the ordinary wake boundary/neutral flush, but
                // do not queue another exit cleanup, focus, or full rescan.
                let app_id = self.expired_reconcile.and_then(|old| old.activity.app_id());
                self.pending_reconcile = None;
                (GameReconciliation::GameReconcileExpired { app_id },
                    if current.demo { PadRefreshAction::None } else { PadRefreshAction::LiveResyncOnly },
                    false)
            }
            PreSleepActivity::GameRunning { app_id, .. } => {
                if snapshot.superseded_by(live) {
                    // Another instance ran (possibly already stopped). Never replay the old exit.
                    self.pending_reconcile = None;
                    self.last_awake = Some(live);
                    (GameReconciliation::GameReplaced { app_id: live.activity.app_id() },
                        PadRefreshAction::LiveResyncOnly, false)
                } else if game_running_now && monitor_reconnect && !had_prepare {
                    // An awake snapshot after loss can recheck live devices, but cannot
                    // establish that this game survived a sleep. Do not create a new
                    // exit/focus waiter for it (including a coalesced loss/reconnect).
                    self.pending_reconcile = None;
                    (GameReconciliation::GameActiveAfterGap { app_id },
                        PadRefreshAction::LiveResyncOnly, false)
                } else if game_running_now {
                    self.pending_reconcile = Some(PendingReconcile {
                        snapshot,
                        deadline: carried_reconcile
                            .map_or(now + GAME_RECONCILE_WINDOW, |pending| pending.deadline),
                        restore_bigpicture_focus: may_restore_focus
                            && snapshot.bigpicture_active
                            && current.bigpicture_active,
                    });
                    (
                        GameReconciliation::GameSurvived { app_id },
                        PadRefreshAction::LiveResyncOnly,
                        false,
                    )
                } else {
                    self.pending_reconcile = None;
                    let restore = may_restore_focus
                        && snapshot.bigpicture_active
                        && current.bigpicture_active;
                    let rec = if restore {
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
                        restore,
                    )
                }
            }
            PreSleepActivity::BigPictureUi => {
                self.pending_reconcile = None;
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
                    // A reconnected monitor can recheck devices, but hidden UI alone
                    // does not prove a sleep that should bring it to the foreground.
                    (!monitor_reconnect || had_prepare)
                        && may_restore_focus
                        && !game_running_now
                        && snapshot.bigpicture_active
                        && current.bigpicture_active
                        && current.launcher_hidden,
                )
            }
            PreSleepActivity::DesktopUi => {
                self.pending_reconcile = None;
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

        if restore_bigpicture_focus && current.launcher_hidden {
            self.hidden_focus_restore_issued = true;
        }

        let expected_pads = self
            .pad_rebind
            .as_ref()
            .map_or_else(|| self.pad_bindings.clone(), |r| r.reservations.clone());
        self.pad_rebind = Some(PadRebindReconciler::new(now, expected_pads));

        let want_reconnect_grace = !current.demo
            && !current.wants_offline
            && !snapshot.wants_offline
            && (snapshot.was_online
                || current.is_reconnecting
                || self.deferred_connection_error.is_some()
                || self.reconnect.is_some());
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

        // Sync `last_awake` with the post-wake reality unless we just armed a
        // post-wake reconciliation window for the still-running pre-sleep game.
        if self.pending_reconcile.is_none() {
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
            needs_neutral_pad_flush,
        }
    }

    fn retire_exited_game_last_awake(&mut self, pending: PendingReconcile, playing_revision: u64) {
        if self
            .last_awake
            .is_some_and(|s| s.activity == pending.snapshot.activity && !pending.snapshot.superseded_by(s))
        {
            self.last_awake = Some(PreSleepSnapshot {
                activity: if pending.restore_bigpicture_focus {
                    PreSleepActivity::BigPictureUi
                } else {
                    PreSleepActivity::DesktopUi
                },
                bigpicture_active: pending.restore_bigpicture_focus,
                launcher_hidden: false,
                playing_revision,
                was_online: pending.snapshot.was_online,
                wants_offline: pending.snapshot.wants_offline,
            });
        }
    }

    /// Check whether a pre-sleep running game exited shortly after wake.
    pub(crate) fn tick_game_reconciliation(
        &mut self,
        now: Instant,
        current: CurrentState,
    ) -> Option<DelayedGameExit> {
        let pending = self.pending_reconcile?;
        let live = current.as_snapshot();
        if pending.snapshot.superseded_by(live) {
            self.pending_reconcile = None;
            self.last_awake = Some(live);
            return None;
        }
        let current_game_running = current.game_running();
        if now > pending.deadline {
            self.pending_reconcile = None;
            self.expired_reconcile = Some(pending.snapshot);
            if !current_game_running {
                self.retire_exited_game_last_awake(pending, current.playing_revision);
            }
            return None;
        }
        if !current_game_running {
            self.pending_reconcile = None;
            self.retire_exited_game_last_awake(pending, current.playing_revision);
            let restore_bigpicture_focus = pending.restore_bigpicture_focus
                && current.bigpicture_active
                && !self.hidden_focus_restore_issued;
            if restore_bigpicture_focus && current.launcher_hidden {
                self.hidden_focus_restore_issued = true;
            }
            return Some(DelayedGameExit {
                app_id: pending.snapshot.activity.app_id(),
                restore_bigpicture_focus,
                pad_refresh: if current.demo {
                    PadRefreshAction::None
                } else {
                    PadRefreshAction::FullRescan
                },
            });
        }
        if now >= pending.deadline {
            self.pending_reconcile = None;
            self.expired_reconcile = Some(pending.snapshot);
        }
        None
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
            PadRebindStep::Settled { bindings } => {
                self.pad_bindings = bindings.clone();
                self.pad_rebind = None;
            }
            PadRebindStep::Exhausted { bindings } => {
                let missing: Vec<String> = reconciler
                    .reservations
                    .iter()
                    .filter(|prev| !bindings.iter().any(|cur| cur.device_id == prev.device_id))
                    .map(|prev| prev.device_id.clone())
                    .collect();
                for device_id in &missing {
                    self.controller.sources.remove(device_id);
                }
                self.pad_bindings = bindings.clone();
                self.pad_rebind = None;
            }
            PadRebindStep::Wait(_) | PadRebindStep::Rebind { .. } => {}
        }
        Some(step)
    }

    pub(crate) fn last_controller_reset(&self) -> ControllerSleepReset {
        self.controller.last_reset
    }

    #[cfg(test)]
    pub(crate) fn held_buttons_mask(&self) -> u32 {
        self.controller.effective_held_mask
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
    #[cfg(test)]
    pub(crate) fn is_destructive_input_suppressed(&self, now: Instant) -> bool {
        if self.phase == Phase::Sleeping || self.controller.any_awaiting_release() {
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
            playing_revision: if playing.is_some() { 1 } else { 2 },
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
    fn sleep_download_offline_waits_for_the_online_link_then_releases_once() {
        let now = Instant::now();
        let online = big_picture_state(None, true);
        let offline = CurrentState { is_online: false, is_reconnecting: true, ..online };
        let job = (17, 101);
        let mut recovery = Recovery::default();
        recovery.on_prepare_for_sleep(online.as_snapshot());
        assert_eq!(recovery.sleep_downloads.capture(Some((job, false))), Some(17));
        recovery.on_wake(now, offline, false);
        let paused = Some((job, true));
        assert_eq!(recovery.sleep_downloads.tick(now, offline, paused),
                   Some(DownloadResumeTick::Wait(RECONNECT_GRACE_BUDGET)));
        // A settled route or logind reconnection isn't a usable Steam session.
        recovery.on_reconnected(now, offline);
        let _ = recovery.tick_reconnect(now, || true, false, true, false);
        let later = now + Duration::from_secs(1);
        assert_eq!(recovery.sleep_downloads.tick(later, offline, paused),
                   Some(DownloadResumeTick::Wait(RECONNECT_GRACE_BUDGET - Duration::from_secs(1))));
        assert_eq!(recovery.sleep_downloads.tick(later, online, paused),
                   Some(DownloadResumeTick::Resume(17)));
        assert_eq!(recovery.sleep_downloads.tick(later, online, paused), None);
        assert!(!recovery.sleep_downloads.pending());
    }

    #[test]
    fn sleep_download_online_releases_in_the_wake_frame_before_async_pause_ack() {
        let now = Instant::now();
        let online = big_picture_state(None, true);
        let job = Some(((17, 101), false));
        let mut recovery = Recovery::default();
        recovery.on_prepare_for_sleep(online.as_snapshot());
        assert_eq!(recovery.sleep_downloads.capture(job), Some(17));
        recovery.on_wake(now, online, false);
        assert_eq!(recovery.sleep_downloads.tick(now, online, job),
                   Some(DownloadResumeTick::Resume(17)));
        recovery.on_wake(now, online, true);
        assert_eq!(recovery.sleep_downloads.tick(now, online, job), None);
    }

    #[test]
    fn sleep_download_bounce_cancels_stale_deadline_and_carries_only_our_pause() {
        let t0 = Instant::now();
        let online = big_picture_state(None, true);
        let offline = big_picture_state(None, false);
        let job = (17, 101);
        let mut recovery = Recovery::default();
        recovery.on_prepare_for_sleep(online.as_snapshot());
        assert_eq!(recovery.sleep_downloads.capture(Some((job, false))), Some(17));
        recovery.on_wake(t0, offline, false);
        let paused = Some((job, true));
        assert!(matches!(recovery.sleep_downloads.tick(t0, offline, paused),
                         Some(DownloadResumeTick::Wait(_))));
        recovery.on_prepare_for_sleep(offline.as_snapshot());
        assert!(!recovery.sleep_downloads.pending());
        assert_eq!(recovery.sleep_downloads.tick(t0, online, paused), None);
        assert_eq!(recovery.sleep_downloads.capture(paused), None);
        let t1 = t0 + Duration::from_millis(50);
        recovery.on_wake(t1, offline, false);
        recovery.on_wake(t1 + Duration::from_millis(1), offline, true);
        assert_eq!(recovery.sleep_downloads.pending_download_resume, Some(t1 + RECONNECT_GRACE_BUDGET));
        assert_eq!(recovery.sleep_downloads.tick(t1, online, paused),
                   Some(DownloadResumeTick::Resume(17)));
        assert_eq!(recovery.sleep_downloads.tick(t1, online, paused), None);
    }

    #[test]
    fn sleep_download_deadline_discards_even_a_late_online_event_or_late_prepare() {
        let now = Instant::now();
        let online = big_picture_state(None, true);
        let offline = big_picture_state(None, false);
        for (lag, state) in [(Duration::ZERO, offline), (Duration::from_millis(1), online)] {
            let mut downloads = SleepDownloads::default();
            let job = (17, 101);
            downloads.prepare(now);
            assert_eq!(downloads.capture(Some((job, false))), Some(17));
            downloads.wake(now);
            let end = now + RECONNECT_GRACE_BUDGET + lag;
            assert_eq!(downloads.tick(end, state, Some((job, true))), None);
            assert!(!downloads.pending());
            assert!(downloads.owned.is_none());
            downloads.wake(end);
            assert_eq!(downloads.tick(end, online, Some((job, true))), None);
        }
        let mut downloads = SleepDownloads::default();
        downloads.capture(Some(((17, 101), false)));
        downloads.wake(now);
        downloads.prepare(now + RECONNECT_GRACE_BUDGET);
        assert_eq!(downloads.capture(Some(((17, 101), true))), None);
        assert!(downloads.owned.is_none());
    }

    #[test]
    fn sleep_download_respects_manual_pause_replacement_and_offline_preference() {
        let now = Instant::now();
        let online = big_picture_state(None, true);
        let mut downloads = SleepDownloads::default();
        let job = (17, 101);
        assert_eq!(downloads.capture(Some((job, true))), None);
        downloads.wake(now);
        assert!(!downloads.pending());
        for (state, candidate) in [
            (online, Some(((17, 102), true))),
            (online, None),
            (CurrentState { wants_offline: true, ..online }, Some((job, true))),
            (CurrentState { demo: true, ..online }, Some((job, true))),
        ] {
            assert_eq!(downloads.capture(Some((job, false))), Some(17));
            downloads.wake(now);
            assert_eq!(downloads.tick(now, state, candidate), None);
            assert!(!downloads.pending());
        }
        downloads.capture(Some((job, false)));
        downloads.wake(now);
        downloads.observe_progress(Some(job), true);
        downloads.observe_progress(Some(job), false); // explicitly resumed
        downloads.observe_progress(Some(job), true); // manually paused again
        assert_eq!(downloads.tick(now, online, Some((job, true))), None);
    }

    #[test]
    fn pre_sleep_snapshot_distinguishes_game_vs_big_picture_vs_desktop_and_pauses_popups() {
        let mut recovery = Recovery::default();
        assert!(!recovery.network_popups_paused());

        let game_snap = big_picture_state(Some(1145360), true).as_snapshot();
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

        let shortcut_snap = CurrentState {
            shortcut_running: true, shortcut_profile: Some(99), launcher_hidden: true,
            ..big_picture_state(None, true)
        }.as_snapshot();
        assert_eq!(
            shortcut_snap.activity,
            PreSleepActivity::GameRunning {
                app_id: Some(99),
                shortcut: true
            }
        );

        let bp_snap = big_picture_state(None, true).as_snapshot();
        assert_eq!(bp_snap.activity, PreSleepActivity::BigPictureUi);

        let desktop_snap = CurrentState {
            bigpicture_active: false, ..big_picture_state(None, true)
        }.as_snapshot();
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
                .tick_game_reconciliation(now + Duration::from_secs(1), before)
                .is_none()
        );
        assert!(
            recovery
                .tick_game_reconciliation(now + GAME_RECONCILE_WINDOW, before)
                .is_none()
        );
        assert!(recovery.next_reconcile_wait(now + GAME_RECONCILE_WINDOW).is_none());
    }

    #[test]
    fn replaced_game_or_exit_after_thaw_window_cannot_restore_old_focus() {
        let t = Instant::now();
        let old = big_picture_state(Some(620), true);
        let new = big_picture_state(Some(730), true);
        let home = big_picture_state(None, true);
        let mut r = Recovery::default();
        r.on_prepare_for_sleep(old.as_snapshot());
        let wake = r.on_wake(t, new, false);
        assert_eq!(wake.reconciliation, GameReconciliation::GameReplaced { app_id: Some(730) });
        assert!(!wake.restore_bigpicture_focus);
        assert!(!wake.display.allow_dpms_toggle);
        assert!(r.next_reconcile_wait(t).is_none());
        r.on_prepare_for_sleep(old.as_snapshot());
        r.on_wake(t, old, false);
        r.observe_awake(new.as_snapshot());
        assert!(r.tick_game_reconciliation(t, home).is_none());

        // Same app, new native start between two awake frames.
        r.on_prepare_for_sleep(old.as_snapshot());
        r.on_wake(t, old, false);
        let replacement = CurrentState { playing_revision: 3, ..old };
        r.observe_awake(replacement.as_snapshot());
        assert!(r.next_reconcile_wait(t).is_none());
        let stopped_replacement = CurrentState { playing_revision: 4, ..home };
        assert!(r.tick_game_reconciliation(t, stopped_replacement).is_none());
        r.on_prepare_for_sleep(old.as_snapshot());
        r.on_wake(t, old, false);
        assert!(r.tick_game_reconciliation(t + GAME_RECONCILE_WINDOW + Duration::from_millis(1), home).is_none());
    }

    #[test]
    fn m29h_same_app_new_revision_is_replaced_on_wake() {
        let t = Instant::now();
        let mut recovery = Recovery::default();
        let first = CurrentState { playing_revision: 41, ..big_picture_state(Some(620), true) };
        let next = CurrentState { playing_revision: 43, ..first };
        let home = big_picture_state(None, true);
        let stopped_next = CurrentState { playing_revision: 44, ..home };
        recovery.on_prepare_for_sleep(first.as_snapshot());
        let wake = recovery.on_wake(t, next, false);
        assert_eq!(wake.reconciliation, GameReconciliation::GameReplaced { app_id: Some(620) });
        assert_eq!(wake.pad_refresh, PadRefreshAction::LiveResyncOnly);
        assert!(!wake.restore_bigpicture_focus);
        assert!(recovery.next_reconcile_wait(t).is_none());
        assert!(recovery.tick_game_reconciliation(t + Duration::from_millis(50), stopped_next).is_none());

        // Even if the replacement started AND stopped within one drained
        // batch, its exit is not a delayed focus restore/FullRescan for R1.
        recovery.on_prepare_for_sleep(first.as_snapshot());
        recovery.on_wake(t, first, false);
        assert!(recovery.tick_game_reconciliation(t, stopped_next).is_none());
        assert!(recovery.next_reconcile_wait(t).is_none());

        // A single stop of the same instance still restores, exactly once.
        recovery.on_prepare_for_sleep(first.as_snapshot());
        recovery.on_wake(t, first, false);
        let stopped_first = CurrentState { playing_revision: 42, ..home };
        let exit = recovery.tick_game_reconciliation(t, stopped_first).unwrap();
        assert!(exit.restore_bigpicture_focus);
        assert_eq!(exit.pad_refresh, PadRefreshAction::FullRescan);
        assert!(recovery.tick_game_reconciliation(t, stopped_first).is_none());
    }

    #[test]
    fn w53_m31z_pad_snapshots_preserve_real_hardware_ids_and_transports_across_swap() {
        use client::pads::{ConnectedPadIdentity, WakePadTransport as Bus};
        let identity = |id: &str, transport| ConnectedPadIdentity {
            device_id: id.to_owned(), transport,
        };
        let built = identity("inputplumber:odin-0", Bus::BuiltIn);
        let bt = identity("045e:02fd:hw:wireless", Bus::Bluetooth);
        let usb = identity("054c:09cc:hw:cable", Bus::Usb);
        let before = pad_snapshots_from_identities([built.clone(), bt.clone()]);
        let expected = PadRebindReconciler::begin_sleep(&[], &before);
        assert_eq!(expected[0].transport, PadTransport::BuiltIn);
        assert_eq!(expected[1].transport, PadTransport::Bluetooth);
        let now = Instant::now();
        let mut rebind = PadRebindReconciler::new(now, expected.clone());
        let swapped = pad_snapshots_from_identities([usb.clone(), built.clone()]);
        assert_eq!(swapped.len(), before.len());
        let PadRebindStep::Rebind { refresh, bindings, next_wait } =
            rebind.step(now, true, false, || swapped) else { panic!("missing Bluetooth pad must not settle") };
        assert_eq!(refresh, PadRefreshAction::LiveResyncOnly);
        assert_eq!(bindings[0], expected[0]);
        assert_eq!((bindings[1].slot, bindings[1].device_id.as_str(), bindings[1].transport),
            (2, usb.device_id.as_str(), PadTransport::Usb));
        let settled = rebind.step(now + next_wait, true, false,
            || pad_snapshots_from_identities([bt, built]));
        assert_eq!(settled, PadRebindStep::Settled { bindings: expected });

        let lone = pad_snapshots_from_identities([usb.clone(), identity("  ", Bus::BuiltIn)]);
        assert_eq!(lone, vec![PadDeviceSnapshot {
            device_id: usb.device_id, transport: PadTransport::Usb, connected: true,
        }]);
        let unknown = pad_snapshots_from_identities([identity("linux-event7", Bus::Unknown)]);
        assert_eq!(unknown[0].transport, PadTransport::Unknown);
    }

    #[test]
    fn w53_m31z_wake_effects_request_neutral_flush_on_overtaken_clock_only_and_reconnect() {
        let now = Instant::now();
        let game = big_picture_state(Some(620), true);
        let mut recovery = Recovery::default();
        recovery.on_prepare_for_sleep(game.as_snapshot());
        let ordinary = recovery.on_wake(now, game, false);
        assert!(!ordinary.needs_neutral_pad_flush);
        assert_eq!(ordinary.pad_refresh, PadRefreshAction::LiveResyncOnly);

        // Exercise each independent reason, including an observed prepare in
        // the reconnect/coalesced cases, so !had_prepare cannot mask a miss.
        recovery.on_prepare_for_sleep(game.as_snapshot());
        assert!(recovery.on_wake(now, game, true).needs_neutral_pad_flush);
        let clock_only = recovery.on_wake(now, game, false);
        assert!(!clock_only.overtook_prepare);
        assert!(clock_only.needs_neutral_pad_flush);
        assert_eq!(clock_only.pad_refresh, PadRefreshAction::LiveResyncOnly);

        recovery.on_prepare_for_sleep(game.as_snapshot());
        recovery.on_monitor_lost();
        assert!(recovery.on_reconnected(now, game).needs_neutral_pad_flush);
        recovery.on_prepare_for_sleep(game.as_snapshot());
        assert!(!recovery.on_wake(now, game, false).needs_neutral_pad_flush);
    }

    #[test]
    fn m43j_monitor_reconnect_without_prepare_does_not_rearm_game_exit_waiter() {
        let t = Instant::now();
        let game = big_picture_state(Some(620), true);
        let home = big_picture_state(None, true);
        let builtin = PadDeviceSnapshot {
            device_id: "odin-builtin-0".into(),
            transport: PadTransport::BuiltIn,
            connected: true,
        };
        for explicit_loss in [true, false] {
            let mut recovery = Recovery::default();
            recovery.observe_connected_pads(&[builtin.clone()]);
            recovery.begin_sleep_pads(&[builtin.clone()]);
            recovery.on_prepare_for_sleep(game.as_snapshot());
            recovery.on_wake(t, game, false);
            assert!(recovery.next_reconcile_wait(t).is_some());
            // The watch may deliver MonitorLost separately, or coalesce it into Reconnected.
            if explicit_loss {
                recovery.on_monitor_lost();
                assert!(recovery.next_reconcile_wait(t).is_none());
                assert!(recovery.tick_pad_rebind(t, true, false, || panic!("retired pad probe")).is_none());
            }
            let reconnect_t = t + Duration::from_millis(100);
            let rec = recovery.on_reconnected(reconnect_t, game);
            assert_eq!(rec.reconciliation, GameReconciliation::GameActiveAfterGap { app_id: Some(620) });
            assert!(!rec.restore_bigpicture_focus);
            assert_eq!(rec.pad_refresh, PadRefreshAction::LiveResyncOnly);
            assert!(recovery.next_reconcile_wait(reconnect_t).is_none(),
                "an awake snapshot after a gap must not arm an exit waiter for this game");
            // During the old thaw window a delayed stop must not trigger a new cleanup.
            recovery.observe_awake(home.as_snapshot());
            assert!(recovery.tick_game_reconciliation(t + Duration::from_millis(200), home).is_none());
            // The new pad inventory still settles once, even after the old waiter is retired.
            assert!(matches!(recovery.tick_pad_rebind(t + Duration::from_millis(200), false, false, || vec![builtin.clone()]),
                Some(PadRebindStep::Settled { .. })));
            assert!(recovery.tick_pad_rebind(reconnect_t + PAD_REBIND_BUDGET, false, false,
                || panic!("settled pad probe repeated")).is_none());
            assert!(recovery.tick_game_reconciliation(reconnect_t + PAD_REBIND_BUDGET, home).is_none());

            // A fresh, real prepare/wake retains the original same-game one-shot exit policy.
            let fresh = CurrentState { playing_revision: 3, ..game };
            let fresh_home = CurrentState { playing_revision: 4, ..home };
            let wake2_t = reconnect_t + PAD_REBIND_BUDGET + Duration::from_secs(1);
            recovery.on_prepare_for_sleep(fresh.as_snapshot());
            recovery.on_monitor_lost();
            let fresh_wake = recovery.on_reconnected(wake2_t, fresh);
            assert_eq!(fresh_wake.reconciliation, GameReconciliation::GameSurvived { app_id: Some(620) });
            assert!(recovery.next_reconcile_wait(wake2_t).is_some());
            recovery.observe_awake(fresh_home.as_snapshot());
            let exit = recovery.tick_game_reconciliation(wake2_t + Duration::from_millis(200), fresh_home).unwrap();
            assert_eq!(exit.app_id, Some(620));
            assert!(exit.restore_bigpicture_focus);
            assert_eq!(exit.pad_refresh, PadRefreshAction::FullRescan);
            assert!(recovery.tick_game_reconciliation(wake2_t + Duration::from_millis(250), fresh_home).is_none());
            assert!(recovery.next_reconcile_wait(wake2_t + GAME_RECONCILE_WINDOW).is_none());
            assert_eq!(recovery.dpms_toggles(), 0);
        }
    }


    #[test]
    fn m46y_monitor_gap_after_game_exit_cannot_focus_a_hidden_launcher_again() {
        let now = Instant::now();
        let game = big_picture_state(Some(620), true);
        let hidden = CurrentState { launcher_hidden: true, ..big_picture_state(None, true) };

        for coalesced in [false, true] {
            let mut recovery = Recovery::default();
            recovery.on_prepare_for_sleep(game.as_snapshot());
            let wake = recovery.on_wake(now, game, false);
            assert!(!wake.restore_bigpicture_focus);
            // The child exited while the launcher still reports hidden. Its
            // thaw waiter owns one restore; an awake logind owner change does not.
            recovery.observe_awake(hidden.as_snapshot());
            let exit = recovery.tick_game_reconciliation(now, hidden).unwrap();
            assert_eq!(exit.app_id, Some(620));
            assert!(exit.restore_bigpicture_focus);
            assert!(recovery.tick_game_reconciliation(now, hidden).is_none());
            if !coalesced {
                recovery.on_monitor_lost();
            }
            let gap = recovery.on_reconnected(now, hidden);
            assert_eq!(gap.reconciliation, GameReconciliation::BigPictureActive);
            assert!(!gap.restore_bigpicture_focus, "a monitor gap requested a second restore");
            assert!(gap.needs_neutral_pad_flush);
            assert!(gap.display.verify_drm_readonly && !gap.display.allow_dpms_toggle);
            assert!(recovery.next_reconcile_wait(now).is_none());

            // A genuine prepare snapshot is still evidence for focus recovery,
            // both through a normal wake and through a lost monitor.
            recovery.on_prepare_for_sleep(hidden.as_snapshot());
            assert!(recovery.on_wake(now, hidden, false).restore_bigpicture_focus);
            recovery.on_prepare_for_sleep(hidden.as_snapshot());
            recovery.on_monitor_lost();
            assert!(recovery.on_reconnected(now, hidden).restore_bigpicture_focus);
        }
    }

    #[test]
    fn m43j_old_deadline_cannot_consume_current_reconciliation() {
        let t0 = Instant::now();
        let old = CurrentState { playing_revision: 41, ..big_picture_state(Some(620), true) };
        let current = CurrentState { playing_revision: 43, ..old };
        let stopped = CurrentState { playing_revision: 44, ..big_picture_state(None, true) };
        let mut recovery = Recovery::default();

        recovery.on_prepare_for_sleep(old.as_snapshot());
        recovery.on_wake(t0, old, false);
        let old_deadline = t0 + GAME_RECONCILE_WINDOW;
        // A second real sleep/wake has its own deadline, even on the same AppID.
        let t1 = t0 + Duration::from_millis(500);
        recovery.on_prepare_for_sleep(current.as_snapshot());
        assert!(recovery.next_reconcile_wait(t1).is_none());
        recovery.on_wake(t1, current, false);
        recovery.observe_awake(current.as_snapshot());
        assert!(recovery.tick_game_reconciliation(old_deadline, current).is_none());
        assert!(recovery.next_reconcile_wait(old_deadline).is_some());

        // The old timer must not retire the current waiter; only the new game
        // exiting inside its current window owns the one shot.
        let stop_at = old_deadline + Duration::from_millis(100);
        recovery.observe_awake(stopped.as_snapshot());
        let exit = recovery.tick_game_reconciliation(stop_at, stopped).unwrap();
        assert_eq!(exit.app_id, Some(620));
        assert!(exit.restore_bigpicture_focus);
        assert_eq!(exit.pad_refresh, PadRefreshAction::FullRescan);
        assert!(recovery.tick_game_reconciliation(t1 + GAME_RECONCILE_WINDOW, stopped).is_none());
        assert!(recovery.next_reconcile_wait(t1 + GAME_RECONCILE_WINDOW).is_none());
    }


    #[test]
    fn w52_monitor_gap_retires_old_game_focus_and_hotplug_rebind() {
        let t = Instant::now();
        let game = big_picture_state(Some(620), true);
        let desktop = CurrentState { bigpicture_active: false, launcher_hidden: false,
            ..big_picture_state(None, true) };
        let mut r = Recovery::default();
        r.on_prepare_for_sleep(game.as_snapshot());
        r.on_wake(t, game, false);
        assert!(r.next_reconcile_wait(t).is_some());
        r.on_monitor_lost();
        assert!(r.next_reconcile_wait(t).is_none());
        assert!(r.tick_game_reconciliation(t, desktop).is_none());
        assert!(r.tick_pad_rebind(t, false, false, || panic!("old hotplug probe")).is_none());
        let next = r.on_reconnected(t, desktop);
        assert_eq!(next.reconciliation, GameReconciliation::DesktopActive);
        assert!(!next.restore_bigpicture_focus);
        assert!(r.next_reconcile_wait(t).is_none());
        // The GUI can observe only Reconnected when the watch overtakes loss.
        r.on_prepare_for_sleep(game.as_snapshot());
        r.on_wake(t, game, false);
        let next = r.on_reconnected(t, desktop);
        assert_eq!(next.reconciliation, GameReconciliation::DesktopActive);
        assert!(!next.restore_bigpicture_focus);
        assert!(r.tick_game_reconciliation(t, desktop).is_none());
    }

    #[test]
    fn w52_wake_focus_does_not_revive_after_current_launcher_mode_changes() {
        let t = Instant::now();
        let game = big_picture_state(Some(620), true);
        let desktop_game = CurrentState { bigpicture_active: false, ..game };
        let desktop = CurrentState { bigpicture_active: false, launcher_hidden: false,
            ..big_picture_state(None, true) };
        let mut r = Recovery::default();
        r.on_prepare_for_sleep(game.as_snapshot());
        let wake = r.on_wake(t, desktop, false);
        assert_eq!(wake.reconciliation, GameReconciliation::GameExitedRestoreDesktop { app_id: Some(620) });
        assert!(!wake.restore_bigpicture_focus);
        r.on_prepare_for_sleep(game.as_snapshot());
        r.on_wake(t, game, false);
        r.observe_awake(desktop_game.as_snapshot());
        r.observe_awake(game.as_snapshot());
        let outcome = r.tick_game_reconciliation(t + Duration::from_millis(50), desktop).unwrap();
        assert_eq!(outcome.app_id, Some(620));
        assert!(!outcome.restore_bigpicture_focus);
        assert!(!r.tick_game_reconciliation(t + Duration::from_millis(60), desktop).is_some());
    }

    #[test]
    fn m48j_resume_during_reconnect_cannot_revive_revoked_route() {
        let now = Instant::now();
        let game = big_picture_state(Some(620), true);
        let desktop_game = CurrentState { bigpicture_active: false, ..game };
        let reconnecting_game = CurrentState {
            is_online: false, is_reconnecting: true, ..game
        };
        let ended = CurrentState {
            launcher_hidden: true,
            is_reconnecting: true,
            ..big_picture_state(None, false)
        };
        for exit_at_duplicate in [false, true] {
            let mut recovery = Recovery::default();
            recovery.on_prepare_for_sleep(game.as_snapshot());
            recovery.on_monitor_lost();
            let wake = recovery.on_reconnected(now, reconnecting_game);
            assert!(wake.reconnect_grace_started);
            assert!(recovery.next_reconcile_wait(now).is_some());
            recovery.observe_awake(desktop_game.as_snapshot());
            recovery.observe_awake(reconnecting_game.as_snapshot());
            let duplicate_at = now + Duration::from_millis(200);
            let live = if exit_at_duplicate { ended } else { reconnecting_game };
            let duplicate = recovery.on_wake(duplicate_at, live, false);
            assert!(duplicate.reconnect_grace_started);
            assert!(recovery.network_popups_paused());
            assert_eq!(recovery.dpms_toggles(), 0);
            assert!(!duplicate.restore_bigpicture_focus, "repeat resume revived a revoked route");
            if exit_at_duplicate {
                assert_eq!(duplicate.reconciliation,
                    GameReconciliation::GameExitedRestoreDesktop { app_id: Some(620) });
                assert!(recovery.tick_game_reconciliation(duplicate_at, ended).is_none());
            } else {
                recovery.observe_awake(ended.as_snapshot());
                let exit = recovery.tick_game_reconciliation(duplicate_at, ended).unwrap();
                assert_eq!(exit.app_id, Some(620));
                assert_eq!(exit.pad_refresh, PadRefreshAction::FullRescan);
                assert!(!exit.restore_bigpicture_focus, "new waiter revived a revoked route");
                assert!(recovery.tick_game_reconciliation(duplicate_at, ended).is_none());
            }
            // A fresh explicit Prepare can authorize the current Big Picture route.
            recovery.on_prepare_for_sleep(game.as_snapshot());
            assert!(recovery.on_wake(duplicate_at, ended, false).restore_bigpicture_focus);
        }
    }

    #[test]
    fn m48j_reconnect_restore_is_one_shot_while_launcher_stays_hidden() {
        let now = Instant::now();
        let hidden = CurrentState {
            launcher_hidden: true, is_reconnecting: true, ..big_picture_state(None, false)
        };
        let mut recovery = Recovery::default();
        recovery.on_prepare_for_sleep(hidden.as_snapshot());
        recovery.on_monitor_lost();
        let reconnect = recovery.on_reconnected(now, hidden);
        assert!(reconnect.restore_bigpicture_focus);
        assert!(reconnect.reconnect_grace_started);
        let duplicate_at = now + Duration::from_millis(200);
        let duplicate = recovery.on_wake(duplicate_at, hidden, false);
        assert!(!duplicate.restore_bigpicture_focus, "duplicate refocused the hidden launcher");
        assert!(duplicate.reconnect_grace_started);
        assert!(recovery.network_popups_paused());
        assert_eq!(recovery.dpms_toggles(), 0);
        // An overtaken Prepare is a distinct sleep edge even if still hidden.
        assert!(recovery.on_wake(duplicate_at, hidden, true).restore_bigpicture_focus);
    }

    #[test]
    fn m48j_duplicate_resume_keeps_original_focus_deadline() {
        let t = Instant::now();
        let game = big_picture_state(Some(620), true);
        let ended = CurrentState {
            launcher_hidden: true, ..big_picture_state(None, true)
        };
        let mut recovery = Recovery::default();
        recovery.on_prepare_for_sleep(game.as_snapshot());
        recovery.on_monitor_lost();
        recovery.on_reconnected(t, game);
        let duplicate_at = t + GAME_RECONCILE_WINDOW - Duration::from_millis(100);
        recovery.on_wake(duplicate_at, game, false);
        let ended_at = t + GAME_RECONCILE_WINDOW + Duration::from_millis(50);
        recovery.observe_awake(ended.as_snapshot());
        assert!(recovery.tick_game_reconciliation(ended_at, ended).is_none(),
            "duplicate resume extended the old route deadline");
        assert!(recovery.next_reconcile_wait(ended_at).is_none());
        assert_eq!(recovery.dpms_toggles(), 0);
    }


    #[test]
    fn m49x_expired_running_reconcile_cannot_rearm_after_clock_resume() {
        let t = Instant::now();
        let game = CurrentState { playing_revision: 41, ..big_picture_state(Some(620), true) };
        let stopped = CurrentState {
            playing_revision: 42, launcher_hidden: true, ..big_picture_state(None, true)
        };
        let mut recovery = Recovery::default();
        recovery.on_prepare_for_sleep(game.as_snapshot());
        recovery.on_monitor_lost();
        let awake = recovery.on_reconnected(t, game);
        assert_eq!(awake.reconciliation, GameReconciliation::GameSurvived { app_id: Some(620) });
        assert_eq!(awake.pad_refresh, PadRefreshAction::LiveResyncOnly);

        let deadline = t + GAME_RECONCILE_WINDOW;
        recovery.observe_awake(game.as_snapshot());
        assert!(recovery.tick_game_reconciliation(deadline, game).is_none());
        assert!(recovery.next_reconcile_wait(deadline).is_none());
        let duplicate_at = deadline + Duration::from_millis(1);
        let repeated = recovery.on_wake(duplicate_at, game, false);
        assert!(!repeated.restore_bigpicture_focus);
        assert_eq!(repeated.pad_refresh, PadRefreshAction::LiveResyncOnly);
        assert!(repeated.needs_neutral_pad_flush);
        assert!(recovery.next_reconcile_wait(duplicate_at).is_none(),
            "an unpaired late Resume reopened the retired game's wait window");
        recovery.observe_awake(stopped.as_snapshot());
        assert!(recovery.tick_game_reconciliation(duplicate_at, stopped).is_none());
        assert!(!recovery.on_wake(duplicate_at, stopped, false).restore_bigpicture_focus);

        // A new real Prepare authorizes this app ID's new game instance.
        let new_game = CurrentState { playing_revision: 43, ..game };
        let new_stop = CurrentState { playing_revision: 44, ..stopped };
        recovery.on_prepare_for_sleep(new_game.as_snapshot());
        let awake = recovery.on_wake(duplicate_at, new_game, false);
        assert_eq!(awake.reconciliation, GameReconciliation::GameSurvived { app_id: Some(620) });
        let exit = recovery.tick_game_reconciliation(duplicate_at, new_stop).unwrap();
        assert!(exit.restore_bigpicture_focus);
        assert_eq!(exit.pad_refresh, PadRefreshAction::FullRescan);
        assert!(recovery.tick_game_reconciliation(duplicate_at, new_stop).is_none());
        assert_eq!(recovery.dpms_toggles(), 0);
    }

    #[test]
    fn m49x_late_stop_cannot_reopen_reconcile_or_take_hidden_launcher() {
        let t = Instant::now();
        let game = big_picture_state(Some(620), true);
        let stopped = CurrentState { launcher_hidden: true, ..big_picture_state(None, true) };
        for timer_first in [false, true] {
            let mut recovery = Recovery::default();
            recovery.on_prepare_for_sleep(game.as_snapshot());
            recovery.on_wake(t, game, false);
            let late = t + GAME_RECONCILE_WINDOW + Duration::from_millis(1);
            if timer_first {
                recovery.observe_awake(stopped.as_snapshot());
                assert!(recovery.tick_game_reconciliation(late, stopped).is_none());
            }
            let resume = recovery.on_wake(late, stopped, false);
            assert!(!resume.restore_bigpicture_focus,
                "the expired game reacquired foreground through the idle-launcher path");
            assert!(!matches!(resume.reconciliation,
                GameReconciliation::GameExitedRestoreBigPicture { .. }
                | GameReconciliation::GameExitedRestoreDesktop { .. }),
                "the same expired game must not enqueue another exit cleanup");
            assert_ne!(resume.pad_refresh, PadRefreshAction::FullRescan,
                "a retired exit cannot enqueue a broad controller rescan");
            assert!(recovery.next_reconcile_wait(late).is_none());
            assert!(recovery.tick_game_reconciliation(late, stopped).is_none());
            assert!(!resume.display.allow_dpms_toggle);

            // A separately witnessed overtaken Prepare still has its normal path.
            recovery.observe_awake(stopped.as_snapshot());
            let fresh = recovery.on_wake(late + Duration::from_secs(1), stopped, true);
            assert!(fresh.restore_bigpicture_focus);
            assert_eq!(fresh.pad_refresh, PadRefreshAction::FullRescan);
        }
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
            .tick_game_reconciliation(now + Duration::from_millis(400), after)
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
            playing_revision: 0,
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
    fn repeated_real_recovery_plans_never_relaunch_an_exited_game_or_power_cycle_the_panel() {
        let now = Instant::now();
        let before = big_picture_state(Some(620), true);
        let after = big_picture_state(None, true);
        let mut recovery = Recovery::default();
        for reconnect in [false, true, false] {
            let entry = recovery.on_prepare_for_sleep(before.as_snapshot());
            assert_eq!(entry.display.mode, DisplayRecoveryMode::ReadOnlyVerifyOnly);
            assert!(!entry.display.allow_dpms_toggle);
            let wake = if reconnect {
                recovery.on_monitor_lost();
                recovery.on_reconnected(now, after)
            } else {
                recovery.on_wake(now, after, false)
            };
            // A surviving snapshot is not a command to start app 620 again.
            assert_eq!(wake.reconciliation, GameReconciliation::GameExitedRestoreBigPicture { app_id: Some(620) });
            assert!(wake.restore_bigpicture_focus);
            assert!(recovery.next_reconcile_wait(now).is_none());
            assert_eq!(wake.display.mode, DisplayRecoveryMode::ReadOnlyVerifyOnly);
            assert!(!wake.display.allow_dpms_toggle);
            assert_eq!(recovery.dpms_toggles(), 0);
        }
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
    fn w27_wake_reserves_late_usb_and_bt_slots_and_deduplicates_physical_arrivals() {
        let now = Instant::now();
        let pad = |id: &str, transport| PadDeviceSnapshot { device_id: id.into(), transport, connected: true };
        let bt = pad("bt-a", PadTransport::Bluetooth);
        let usb = pad("usb-b", PadTransport::Usb);
        let new = pad("new-c", PadTransport::Usb);
        let old = assign_pad_slots(&[], &[bt.clone(), usb.clone()]);
        let mut wake = PadRebindReconciler::new(now, old);
        let first = wake.step(now, false, false, || vec![usb.clone(), new.clone(), new.clone()]);
        assert!(matches!(first, PadRebindStep::Rebind { bindings, .. }
            if bindings.iter().map(|b| b.slot).collect::<Vec<_>>() == [1, 2]));
        assert!(matches!(wake.step(now + FAST_PROBE_INTERVAL, false, false, || vec![new.clone(), usb.clone()]),
            PadRebindStep::Wait(_)));
        assert!(matches!(wake.step(now + Duration::from_secs(1), false, false, || vec![usb.clone(), new.clone()]),
            PadRebindStep::Rebind { refresh: PadRefreshAction::LiveResyncOnly, .. }));
        let PadRebindStep::Settled { bindings } = wake.step(now + Duration::from_secs(2), true, false,
            || vec![new.clone(), bt.clone(), usb.clone(), bt.clone()]) else { panic!("not settled") };
        assert_eq!(bindings.iter().map(|b| b.device_id.as_str()).collect::<Vec<_>>(), ["bt-a", "usb-b", "new-c"]);
        let mut next = PadRebindReconciler::new(now + Duration::from_secs(3), bindings.clone());
        assert_eq!(next.step(now + Duration::from_secs(3), true, false, || vec![new, usb, bt]),
            PadRebindStep::Settled { bindings });
    }

    #[test]
    fn w27_target_writes_are_idempotent_and_only_restore_the_owned_face() {
        let kinds = |xs: &[&str]| xs.iter().map(|v| v.to_string()).collect::<Vec<_>>();
        let deck = kinds(&["deck-uhid", "keyboard", "mouse", "xb360"]);
        let ds5 = kinds(&["ds5", "keyboard", "mouse", "xb360"]);
        let xb = kinds(&["xb360", "keyboard", "mouse", "touchpad"]);
        let ids = kinds(&[":1.4 gp2 ds5", ":1.4 gp3 xb360"]);
        let foreign = kinds(&[":1.5 gp2 ds5", ":1.5 gp3 xb360"]);
        let mut permuted = ds5.clone();
        permuted.reverse();
        assert_eq!(target_write_plan(true, None, &ids, &permuted, &ds5), TargetWrite::Unchanged);
        assert_eq!(target_write_plan(true, None, &ids, &deck, &ds5), TargetWrite::Write);
        assert_eq!(target_write_plan(false, Some(&ids), &ids, &ds5, &xb), TargetWrite::Write);
        assert_eq!(target_write_plan(false, Some(&ids), &foreign, &ds5, &xb), TargetWrite::Superseded);
        assert_eq!(target_write_plan(false, None, &ids, &ds5, &deck), TargetWrite::Superseded);
    }

    #[test]
    fn w27_slot_capacity_never_aliases_the_last_slot_or_binds_an_empty_id() {
        let mut pads: Vec<_> = (0..260).map(|n| PadDeviceSnapshot { device_id: n.to_string(),
            transport: PadTransport::Usb, connected: true }).collect();
        pads.insert(0, PadDeviceSnapshot { device_id: "  ".into(), transport: PadTransport::Usb, connected: true });
        let bindings = assign_pad_slots(&[], &pads);
        assert_eq!(bindings.len(), 256);
        assert!(bindings.iter().enumerate().all(|(i, b)| usize::from(b.slot) == i && b.device_id == i.to_string()));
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

        // Physical button release + passing POST_WAKE_INPUT_SETTLE lifts destructive-input suppression.
        let released = recovery.observe_controller_input(0);
        assert_eq!(released.suppressed_mask, 0);
        assert!(recovery.is_destructive_input_suppressed(t2 + Duration::from_millis(100)));
        assert!(!recovery.is_destructive_input_suppressed(t2 + POST_WAKE_INPUT_SETTLE));
        assert_eq!(recovery.dpms_toggles(), 0);
    }

    #[test]
    fn controller_dbus_health_and_begin_sleep_snapshot_validate_wake_invariants() {
        let healthy = ControllerDbusHealth {
            enabled: true,
            intercept_mode: 0,
            target_devices: vec![
                "/org/shadowblip/InputPlumber/devices/target/gamepad0".into(),
                "/org/shadowblip/InputPlumber/devices/target/gamepad1".into(),
            ],
        };
        assert!(healthy.is_healthy());
        let gp = healthy.target_devices[0].clone();
        for paths in [vec![gp.clone(), gp.clone()], vec![gp.clone(), "/foreign/keyboard0".into()],
            vec!["/org/shadowblip/InputPlumber/devices/target/gamepad".into()]] {
            assert!(!ControllerDbusHealth { target_devices: paths, ..healthy.clone() }.is_healthy());
        }

        let stuck_intercept = ControllerDbusHealth {
            enabled: true,
            intercept_mode: 3,
            target_devices: healthy.target_devices.clone(),
        };
        assert!(!stuck_intercept.is_healthy());

        let disabled = ControllerDbusHealth {
            enabled: false,
            intercept_mode: 0,
            target_devices: healthy.target_devices.clone(),
        };
        assert!(!disabled.is_healthy());

        let missing_gamepad = ControllerDbusHealth {
            enabled: true,
            intercept_mode: 0,
            target_devices: vec!["/org/shadowblip/InputPlumber/devices/target/keyboard0".into()],
        };
        assert!(!missing_gamepad.is_healthy());

        let mut recovery = Recovery::default();
        let pads = vec![PadDeviceSnapshot {
            device_id: "odin-pad-0".into(),
            transport: PadTransport::BuiltIn,
            connected: true,
        }];
        recovery.begin_sleep_pads(&pads);
        let now = Instant::now();
        let state = big_picture_state(None, true);
        let _ = recovery.on_wake(now, state, false);
        let step = recovery
            .tick_pad_rebind(now, false, false, || pads.clone())
            .expect("expected settled step");
        assert!(matches!(step, PadRebindStep::Settled { bindings } if bindings.len() == 1 && bindings[0].slot == 0));
    }

    #[test]
    fn global_wake_epoch_and_zero_dpms_post_wake_reconciliation_plans() {
        assert!(!ALLOW_USERLAND_DPMS_TOGGLE);

        let before_epoch = global_wake_epoch();
        let mut recovery = Recovery::default();
        let now = Instant::now();
        let state = big_picture_state(None, true);
        let _ = recovery.on_wake(now, state, false);
        let after_wake = global_wake_epoch();
        assert!(after_wake > before_epoch);

        let _ = recovery.on_reconnected(now + Duration::from_secs(1), state);
        assert!(global_wake_epoch() > after_wake);
        assert_eq!(recovery.dpms_toggles(), 0);

        // Backlight floor recovery: Odin 3 max=4095 has floor=41.
        let pre = PreSleepBacklightSnapshot { raw: 1638, max: 4095 };
        assert_eq!(plan_post_wake_backlight_restore(Some(pre), 0, 4095), Some(1638));
        assert_eq!(plan_post_wake_backlight_restore(Some(pre), 40, 4095), Some(1638));
        assert_eq!(plan_post_wake_backlight_restore(Some(pre), 41, 4095), None);
        assert_eq!(plan_post_wake_backlight_restore(Some(pre), 1638, 4095), None);
        assert_eq!(
            plan_post_wake_backlight_restore(
                Some(PreSleepBacklightSnapshot { raw: 20, max: 4095 }),
                0,
                4095
            ),
            None
        );

        let cmd = build_logind_set_brightness_cmd(ODIN3_DSI_BACKLIGHT_DEVICE, 1638)
            .expect("valid logind SetBrightness cmd");
        assert_eq!(cmd.program, BUSCTL_PROGRAM);
        assert!(cmd.args.iter().any(|a| a == "SetBrightness"));
        assert!(cmd.args.iter().any(|a| a == "1638"));
        assert!(!command_toggles_dpms(&format!("{} {}", cmd.program, cmd.args.join(" "))));
        assert!(build_logind_set_brightness_cmd("/run/vela-npu/power/x", 100).is_err());

        // Refresh rate drift detection.
        assert_eq!(
            plan_post_wake_refresh_reassert(OdinRefreshRate::Hz60, Some(OdinRefreshRate::Hz120)),
            Some(OdinRefreshRate::Hz60)
        );
        assert_eq!(
            plan_post_wake_refresh_reassert(OdinRefreshRate::Hz60, Some(OdinRefreshRate::Hz60)),
            None
        );
        assert_eq!(
            plan_post_wake_refresh_reassert(OdinRefreshRate::Hz60, None),
            Some(OdinRefreshRate::Hz60)
        );
    }

    const AUDIO_SPEAKERS: &str = "55\tspeakers\tPipeWire\tfloat32le 2ch 48000Hz\tRUNNING\n";
    const AUDIO_HEADSET: &str = "99\theadset\tPipeWire\tfloat32le 2ch 48000Hz\tSUSPENDED\n";
    const AUDIO_INPUTS: &str = "42\t55\t12\tPipeWire\tfloat32le 2ch 48000Hz\n43\t99\t13\tPipeWire\tfloat32le 2ch 48000Hz\n";

    fn audio_snapshot(sinks: &str, inputs: &str) -> PactlAudioSnapshot {
        parse_pactl_audio_snapshot(Some("speakers\n"), sinks, inputs).unwrap()
    }

    #[test]
    fn w52_resume_audio_preserves_valid_dual_routes_and_requires_two_proofs_of_loss() {
        let both = [AUDIO_SPEAKERS, AUDIO_HEADSET].concat();
        let dual = audio_snapshot(&both, AUDIO_INPUTS);
        let orphan = audio_snapshot(AUDIO_SPEAKERS, AUDIO_INPUTS);
        // Intentional headset routing remains valid even if its sink sleeps.
        for input in [42, 43] {
            assert_eq!(confirm_pactl_orphan_move(&dual, &dual, input), None);
            assert_eq!(confirm_pactl_orphan_move(&dual, &orphan, input), None);
            assert_eq!(confirm_pactl_orphan_move(&orphan, &dual, input), None);
        }
        assert_eq!(confirm_pactl_orphan_move(&orphan, &orphan, 42), None);
        assert_eq!(confirm_pactl_orphan_move(&orphan, &orphan, 43), Some(55));
    }

    #[test]
    fn w52_resume_audio_rechecks_input_route_client_and_default_target() {
        let before = audio_snapshot(AUDIO_SPEAKERS, AUDIO_INPUTS);
        for input in [
            "43\t55\t13\tPipeWire\tfloat32le 2ch 48000Hz\n", // user picked default
            "43\t98\t13\tPipeWire\tfloat32le 2ch 48000Hz\n", // different lost device
            "43\t99\t14\tPipeWire\tfloat32le 2ch 48000Hz\n", // recycled input/client
            "43\t99\t13\tPipeWire\ts16le 2ch 48000Hz\n",    // changed input
            "43\t99\t-\tPipeWire\tfloat32le 2ch 48000Hz\n",  // unknown client
            "",                                            // stream ended
        ] {
            let fresh = audio_snapshot(AUDIO_SPEAKERS, input);
            assert_eq!(confirm_pactl_orphan_move(&before, &fresh, 43), None);
        }
        let recreated = audio_snapshot(
            "56\tspeakers\tPipeWire\tfloat32le 2ch 48000Hz\tRUNNING\n", AUDIO_INPUTS);
        let changed = parse_pactl_audio_snapshot(
            Some("headset"), "55\theadset\tPipeWire\tfloat32le 2ch 48000Hz\tIDLE\n",
            AUDIO_INPUTS).unwrap();
        assert_eq!(confirm_pactl_orphan_move(&before, &recreated, 43), None);
        assert_eq!(confirm_pactl_orphan_move(&before, &changed, 43), None);
    }

    #[test]
    fn w52_resume_audio_unknown_default_and_corrupt_lists_never_certify_absence() {
        for default in [None, Some(""), Some("missing"), Some("speakers\nheadset"),
            Some(" speakers "), Some("speakers\n\n")] {
            assert!(parse_pactl_audio_snapshot(default, AUDIO_SPEAKERS, AUDIO_INPUTS).is_none());
        }
        for invalid in [
            format!("{AUDIO_SPEAKERS}broken\n"),
            format!("{AUDIO_SPEAKERS}99\theadset\tPipeWire\n"),
            format!("{AUDIO_SPEAKERS}99\tspeakers\tPipeWire\tfloat32le 2ch 48000Hz\tIDLE\n"),
            format!("{AUDIO_SPEAKERS}55\theadset\tPipeWire\tfloat32le 2ch 48000Hz\tIDLE\n"),
        ] {
            assert!(parse_pactl_audio_snapshot(Some("speakers"), &invalid, AUDIO_INPUTS).is_none());
        }
        for invalid in [
            format!("{AUDIO_INPUTS}44\tbroken\t13\tPipeWire\tfloat32le 2ch 48000Hz\n"),
            format!("{AUDIO_INPUTS}43\t99\t13\tPipeWire\tfloat32le 2ch 48000Hz\n"),
            "43\t4294967295\t13\tPipeWire\tfloat32le 2ch 48000Hz\n".into(),
            "43\t99\n".into(),
        ] {
            assert!(parse_pactl_audio_snapshot(Some("speakers"), AUDIO_SPEAKERS, &invalid).is_none());
        }
        for client in ["-", "4294967295"] {
            let input = format!("43\t99\t{client}\tPipeWire\tfloat32le 2ch 48000Hz\n");
            let unknown_client = audio_snapshot(AUDIO_SPEAKERS, &input);
            assert_eq!(confirm_pactl_orphan_move(&unknown_client, &unknown_client, 43), None);
        }
    }

    fn pad_sample(
        device_id: &str,
        raw_buttons_mask: u32,
        lt: f32,
        rt: f32,
    ) -> SourcePadInput {
        SourcePadInput {
            device_id: device_id.into(),
            raw_buttons_mask,
            lt,
            rt,
        }
    }

    #[test]
    fn w52_m27r_guide_trigger_long_press_and_partial_release_across_sleep() {
        let t0 = Instant::now();
        let mut recovery = Recovery::default();
        let home = big_picture_state(None, true);
        let builtin = PadDeviceSnapshot {
            device_id: "odin-builtin-0".into(),
            transport: PadTransport::BuiltIn,
            connected: true,
        };
        let bt = PadDeviceSnapshot {
            device_id: "bt-dualsense-2".into(),
            transport: PadTransport::Bluetooth,
            connected: true,
        };
        recovery.observe_connected_pads(&[builtin.clone(), bt.clone()]);

        // Start a Guide+RT hold before sleep (before the 350ms long-press threshold).
        let g0 = recovery.observe_source_input(
            &pad_sample("odin-builtin-0", BTN_GUIDE, 0.0, 0.0),
            t0,
            false,
        );
        assert_eq!(g0.fresh_presses_mask, BTN_GUIDE);
        let g1 = recovery.observe_source_input(
            &pad_sample("odin-builtin-0", BTN_GUIDE, 0.0, 0.9),
            t0 + Duration::from_millis(20),
            false,
        );
        assert!(g1.fresh_triggers.right);
        assert!(!g1.guide_trigger_long_press.right);

        // Suspend disarms the in-progress Guide+RT hold and fences both controls.
        recovery.begin_sleep_pads(&[builtin, bt]);
        recovery.on_prepare_for_sleep(home.as_snapshot());
        assert!(recovery.last_controller_reset().disarmed_chord);
        assert_eq!(recovery.last_controller_reset().awaiting_release_mask, BTN_GUIDE);

        let wake_t = t0 + Duration::from_secs(2);
        let _ = recovery.on_wake(wake_t, home, false);

        // Holding Guide+RT across wake past GUIDE_TRIGGER_LONG_PRESS must NOT fire.
        for offset in [0u64, 200, 450] {
            let held = recovery.observe_source_input(
                &pad_sample("odin-builtin-0", BTN_GUIDE, 0.0, 0.9),
                wake_t + Duration::from_millis(offset),
                false,
            );
            assert_eq!(held.effective_held_mask, 0);
            assert_eq!(held.fresh_presses_mask, 0);
            assert_eq!(held.guide_chord_buttons, 0);
            assert!(!held.effective_triggers.right);
            assert!(!held.guide_trigger_long_press.right);
            assert_eq!(held.suppressed_mask, BTN_GUIDE);
            assert!(held.suppressed_triggers.right);
        }

        // Meanwhile, neutral BT source's first real button press is NOT swallowed,
        // and Guide on builtin + RT on BT never combines into a cross-source chord.
        let bt_first = recovery.observe_source_input(
            &pad_sample("bt-dualsense-2", BTN_A, 0.0, 0.9),
            wake_t + Duration::from_millis(460),
            false,
        );
        assert_eq!(bt_first.fresh_presses_mask, BTN_A);
        assert_eq!(bt_first.guide_chord_buttons, 0);
        assert!(bt_first.fresh_triggers.right);
        assert!(!bt_first.guide_trigger_long_press.right);

        // Pulling LT while pre-sleep Guide is still unreleased must also fence LT,
        // even if Guide releases before LT (never turns into a bare LT press).
        let pull_lt = recovery.observe_source_input(
            &pad_sample("odin-builtin-0", BTN_GUIDE, 0.85, 0.0),
            wake_t + Duration::from_millis(500),
            false,
        );
        assert!(pull_lt.suppressed_triggers.left);
        assert!(!pull_lt.effective_triggers.left);
        let lift_guide_first = recovery.observe_source_input(
            &pad_sample("odin-builtin-0", 0, 0.85, 0.0),
            wake_t + Duration::from_millis(520),
            false,
        );
        assert!(lift_guide_first.suppressed_triggers.left);
        assert!(!lift_guide_first.effective_triggers.left);
        assert!(!lift_guide_first.fresh_triggers.left);

        // Full physical release clears fences; a fresh Guide+RT long-press fires ONCE.
        let neutral = recovery.observe_source_input(
            &pad_sample("odin-builtin-0", 0, 0.0, 0.0),
            wake_t + Duration::from_millis(550),
            false,
        );
        assert_eq!(neutral.suppressed_mask, 0);
        assert!(!neutral.suppressed_triggers.left && !neutral.suppressed_triggers.right);

        let fresh_start = wake_t + Duration::from_millis(600);
        let f0 = recovery.observe_source_input(
            &pad_sample("odin-builtin-0", BTN_GUIDE, 0.0, 0.9),
            fresh_start,
            false,
        );
        assert_eq!(f0.fresh_presses_mask, BTN_GUIDE);
        assert!(f0.fresh_triggers.right);
        assert!(!f0.guide_trigger_long_press.right);

        let f_mid = recovery.observe_source_input(
            &pad_sample("odin-builtin-0", BTN_GUIDE, 0.0, 0.9),
            fresh_start + Duration::from_millis(200),
            false,
        );
        assert!(!f_mid.guide_trigger_long_press.right);

        let f_fire = recovery.observe_source_input(
            &pad_sample("odin-builtin-0", BTN_GUIDE, 0.0, 0.9),
            fresh_start + GUIDE_TRIGGER_LONG_PRESS,
            false,
        );
        assert!(f_fire.guide_trigger_long_press.right);

        let f_repeat = recovery.observe_source_input(
            &pad_sample("odin-builtin-0", BTN_GUIDE, 0.0, 0.9),
            fresh_start + GUIDE_TRIGGER_LONG_PRESS + Duration::from_millis(100),
            false,
        );
        assert!(!f_repeat.guide_trigger_long_press.right, "long-press must fire only once per hold");
    }

    #[test]
    fn w52_m27r_swapped_bt_usb_reconnect_preserves_slots_and_per_source_first_input() {
        let t0 = Instant::now();
        let mut recovery = Recovery::default();
        let home = big_picture_state(None, true);
        let builtin = PadDeviceSnapshot {
            device_id: "odin-builtin-0".into(),
            transport: PadTransport::BuiltIn,
            connected: true,
        };
        let usb = PadDeviceSnapshot {
            device_id: "usb-xbox-1".into(),
            transport: PadTransport::Usb,
            connected: true,
        };
        let bt = PadDeviceSnapshot {
            device_id: "bt-dualsense-2".into(),
            transport: PadTransport::Bluetooth,
            connected: true,
        };
        let guest = PadDeviceSnapshot {
            device_id: "usb-guest-9".into(),
            transport: PadTransport::Usb,
            connected: true,
        };
        recovery.observe_connected_pads(&[builtin.clone(), usb.clone(), bt.clone()]);

        // USB holds BTN_A before sleep; BT is completely neutral.
        let pre_usb = recovery.observe_source_input(
            &pad_sample("usb-xbox-1", BTN_A, 0.0, 0.0),
            t0,
            false,
        );
        assert_eq!(pre_usb.fresh_presses_mask, BTN_A);

        recovery.begin_sleep_pads(&[builtin.clone(), usb.clone(), bt.clone()]);
        recovery.on_prepare_for_sleep(home.as_snapshot());

        let wake_t = t0 + Duration::from_secs(1);
        let _ = recovery.on_wake(wake_t, home, false);

        // BT reconnects BEFORE USB (swapped order) alongside an unseen guest pad.
        let step1 = recovery
            .tick_pad_rebind(wake_t, false, false, || {
                vec![bt.clone(), builtin.clone(), guest.clone()]
            })
            .expect("expected rebind step");
        match step1 {
            PadRebindStep::Rebind { bindings, .. } => {
                assert_eq!(
                    bindings
                        .iter()
                        .map(|b| (b.slot, b.device_id.as_str()))
                        .collect::<Vec<_>>(),
                    vec![(0, "odin-builtin-0"), (2, "bt-dualsense-2"), (3, "usb-guest-9")]
                );
            }
            other => panic!("expected Rebind step, got {other:?}"),
        }

        // Known-neutral BT presses BTN_A immediately after wake -> MUST NOT be swallowed.
        let bt_press = recovery.observe_source_input(
            &pad_sample("bt-dualsense-2", BTN_A, 0.0, 0.0),
            wake_t + Duration::from_millis(20),
            false,
        );
        assert_eq!(bt_press.fresh_presses_mask, BTN_A);
        assert_eq!(bt_press.suppressed_mask, 0);

        // Unknown guest pad arrives with BTN_X already held -> baseline only, no spurious press.
        let guest_arrived = recovery.observe_source_input(
            &pad_sample("usb-guest-9", BTN_X, 0.0, 0.0),
            wake_t + Duration::from_millis(25),
            false,
        );
        assert!(guest_arrived.baseline_only);
        assert_eq!(guest_arrived.fresh_presses_mask, 0);
        assert_eq!(guest_arrived.suppressed_mask, BTN_X);

        // Late USB reconnects second -> slot 1 preserved!
        let step2 = recovery
            .tick_pad_rebind(wake_t + FAST_PROBE_INTERVAL, false, false, || {
                vec![bt.clone(), usb.clone(), guest.clone(), builtin.clone()]
            })
            .expect("expected settled step");
        assert_eq!(
            step2,
            PadRebindStep::Settled {
                bindings: vec![
                    PadSlotBinding { slot: 0, device_id: "odin-builtin-0".into(), transport: PadTransport::BuiltIn },
                    PadSlotBinding { slot: 1, device_id: "usb-xbox-1".into(), transport: PadTransport::Usb },
                    PadSlotBinding { slot: 2, device_id: "bt-dualsense-2".into(), transport: PadTransport::Bluetooth },
                    PadSlotBinding { slot: 3, device_id: "usb-guest-9".into(), transport: PadTransport::Usb },
                ],
            }
        );

        // Late USB still holds pre-sleep BTN_A -> suppressed; unrelated BTN_B still works.
        let usb_stuck = recovery.observe_source_input(
            &pad_sample("usb-xbox-1", BTN_A | BTN_B, 0.0, 0.0),
            wake_t + Duration::from_millis(110),
            false,
        );
        assert_eq!(usb_stuck.suppressed_mask, BTN_A);
        assert_eq!(usb_stuck.fresh_presses_mask, BTN_B);

        // Clean release on USB then fresh BTN_A -> admitted.
        let _ = recovery.observe_source_input(
            &pad_sample("usb-xbox-1", 0, 0.0, 0.0),
            wake_t + Duration::from_millis(140),
            false,
        );
        let usb_fresh = recovery.observe_source_input(
            &pad_sample("usb-xbox-1", BTN_A, 0.0, 0.0),
            wake_t + Duration::from_millis(160),
            false,
        );
        assert_eq!(usb_fresh.fresh_presses_mask, BTN_A);
        assert_eq!(usb_fresh.suppressed_mask, 0);
    }

    #[test]
    fn w52_m27r_consecutive_second_suspend_preserves_unsettled_slots_and_fences() {
        let t0 = Instant::now();
        let mut recovery = Recovery::default();
        let home = big_picture_state(None, true);
        let builtin = PadDeviceSnapshot {
            device_id: "odin-builtin-0".into(),
            transport: PadTransport::BuiltIn,
            connected: true,
        };
        let usb = PadDeviceSnapshot {
            device_id: "usb-xbox-1".into(),
            transport: PadTransport::Usb,
            connected: true,
        };
        let bt = PadDeviceSnapshot {
            device_id: "bt-dualsense-2".into(),
            transport: PadTransport::Bluetooth,
            connected: true,
        };
        recovery.observe_connected_pads(&[builtin.clone(), usb.clone(), bt.clone()]);

        // Before Suspend #1: USB holds BTN_A, BT holds Guide+RT, builtin is neutral.
        let _ = recovery.observe_source_input(
            &pad_sample("usb-xbox-1", BTN_A, 0.0, 0.0),
            t0,
            false,
        );
        let _ = recovery.observe_source_input(
            &pad_sample("bt-dualsense-2", BTN_GUIDE, 0.0, 0.9),
            t0,
            false,
        );
        recovery.begin_sleep_pads(&[builtin.clone(), usb.clone(), bt.clone()]);
        recovery.on_prepare_for_sleep(home.as_snapshot());

        // Wake #1: only builtin is back; USB & BT have NOT re-enumerated yet.
        let wake1_t = t0 + Duration::from_secs(1);
        let _ = recovery.on_wake(wake1_t, home, false);
        let step_w1 = recovery
            .tick_pad_rebind(wake1_t, false, false, || vec![builtin.clone()])
            .expect("expected Wake #1 rebind");
        assert!(matches!(step_w1, PadRebindStep::Rebind { .. }));

        // During Wake #1, builtin starts an in-progress Guide+LT hold (not yet 350ms).
        let b_w1 = recovery.observe_source_input(
            &pad_sample("odin-builtin-0", BTN_GUIDE, 0.9, 0.0),
            wake1_t + Duration::from_millis(50),
            false,
        );
        assert_eq!(b_w1.fresh_presses_mask, BTN_GUIDE);
        assert!(b_w1.fresh_triggers.left);
        assert!(!b_w1.guide_trigger_long_press.left);

        // Consecutive Suspend #2 BEFORE USB & BT settled in Wake #1!
        // begin_sleep_pads sees only [builtin], but must preserve USB(1) and BT(2) reservations.
        recovery.begin_sleep_pads(&[builtin.clone()]);
        recovery.on_prepare_for_sleep(home.as_snapshot());
        assert!(recovery.last_controller_reset().disarmed_chord);
        assert_eq!(
            recovery.last_controller_reset().awaiting_release_mask,
            BTN_A | BTN_GUIDE
        );

        // Wake #2: BT and USB reconnect in swapped order -> exact original slots preserved!
        let wake2_t = wake1_t + Duration::from_millis(400);
        let _ = recovery.on_wake(wake2_t, home, false);
        let settled = recovery
            .tick_pad_rebind(wake2_t, false, false, || {
                vec![bt.clone(), usb.clone(), builtin.clone()]
            })
            .expect("expected Wake #2 settled");
        assert_eq!(
            settled,
            PadRebindStep::Settled {
                bindings: vec![
                    PadSlotBinding { slot: 0, device_id: "odin-builtin-0".into(), transport: PadTransport::BuiltIn },
                    PadSlotBinding { slot: 1, device_id: "usb-xbox-1".into(), transport: PadTransport::Usb },
                    PadSlotBinding { slot: 2, device_id: "bt-dualsense-2".into(), transport: PadTransport::Bluetooth },
                ],
            }
        );

        // Unreleased fences from BOTH Suspend #1 and Suspend #2 must still suppress.
        let usb_w2 = recovery.observe_source_input(
            &pad_sample("usb-xbox-1", BTN_A, 0.0, 0.0),
            wake2_t + Duration::from_millis(20),
            false,
        );
        assert_eq!(usb_w2.suppressed_mask, BTN_A);
        assert_eq!(usb_w2.fresh_presses_mask, 0);

        let bt_w2 = recovery.observe_source_input(
            &pad_sample("bt-dualsense-2", BTN_GUIDE, 0.0, 0.9),
            wake2_t + Duration::from_millis(400),
            false,
        );
        assert_eq!(bt_w2.suppressed_mask, BTN_GUIDE);
        assert!(bt_w2.suppressed_triggers.right);
        assert!(!bt_w2.guide_trigger_long_press.right);

        let builtin_w2 = recovery.observe_source_input(
            &pad_sample("odin-builtin-0", BTN_GUIDE, 0.9, 0.0),
            wake2_t + Duration::from_millis(400),
            false,
        );
        assert_eq!(builtin_w2.suppressed_mask, BTN_GUIDE);
        assert!(builtin_w2.suppressed_triggers.left);
        assert!(!builtin_w2.guide_trigger_long_press.left);

        // Clean release on builtin then first real BTN_A -> admitted, not swallowed.
        let _ = recovery.observe_source_input(
            &pad_sample("odin-builtin-0", 0, 0.0, 0.0),
            wake2_t + Duration::from_millis(420),
            false,
        );
        let first_real = recovery.observe_source_input(
            &pad_sample("odin-builtin-0", BTN_A, 0.0, 0.0),
            wake2_t + Duration::from_millis(440),
            false,
        );
        assert_eq!(first_real.fresh_presses_mask, BTN_A);
        assert_eq!(first_real.suppressed_mask, 0);

        // Destructive input stays suppressed while USB/BT still await release.
        assert!(recovery.is_destructive_input_suppressed(wake2_t + POST_WAKE_INPUT_SETTLE + Duration::from_secs(1)));
        let _ = recovery.observe_source_input(
            &pad_sample("usb-xbox-1", 0, 0.0, 0.0),
            wake2_t + Duration::from_millis(450),
            false,
        );
        let _ = recovery.observe_source_input(
            &pad_sample("bt-dualsense-2", 0, 0.0, 0.0),
            wake2_t + Duration::from_millis(450),
            false,
        );
        assert!(!recovery.is_destructive_input_suppressed(wake2_t + POST_WAKE_INPUT_SETTLE + Duration::from_secs(1)));
    }

    #[test]
    fn w52_m28o_early_game_exit_adjacent_to_duplicate_wake_disconnect_and_multi_cycle() {
        let mut t = Instant::now();
        let mut recovery = Recovery::default();
        let home_online = big_picture_state(None, true);
        let home_offline = big_picture_state(None, false);

        for cycle in 0..3u32 {
            let app = 620 + cycle;
            let game = big_picture_state(Some(app), true);

            // Cycle part A: early game exit during the thaw window followed immediately by a
            // duplicate/overtaken wake before the next awake observation must NOT replay exit.
            recovery.on_prepare_for_sleep(game.as_snapshot());
            let w1 = recovery.on_wake(t, game, false);
            assert_eq!(w1.reconciliation, GameReconciliation::GameSurvived { app_id: Some(app) });
            assert!(!w1.restore_bigpicture_focus);

            // Mirror `drive_resume_recovery` ordering: `observe_awake` runs before `tick_game_reconciliation`.
            recovery.observe_awake(home_online.as_snapshot());
            let delayed = recovery
                .tick_game_reconciliation(t + Duration::from_millis(300), home_online)
                .expect("early exit during thaw window must restore Big Picture once");
            assert_eq!(delayed.app_id, Some(app));
            assert!(delayed.restore_bigpicture_focus);
            assert_eq!(delayed.pad_refresh, PadRefreshAction::FullRescan);

            let dup = recovery.on_wake(t + Duration::from_millis(320), home_online, true);
            assert_eq!(dup.reconciliation, GameReconciliation::BigPictureActive);
            assert!(!dup.restore_bigpicture_focus);
            assert!(recovery.next_reconcile_wait(t + Duration::from_millis(320)).is_none());

            // Cycle part B: game exits AFTER the thaw window expires; an immediate overtaken wake
            // must NOT resurrect the expired GameRunning snapshot.
            t += Duration::from_secs(1);
            let game2 = big_picture_state(Some(app + 100), true);
            recovery.on_prepare_for_sleep(game2.as_snapshot());
            let _ = recovery.on_wake(t, game2, false);
            recovery.observe_awake(home_online.as_snapshot());
            assert!(
                recovery
                    .tick_game_reconciliation(t + GAME_RECONCILE_WINDOW + Duration::from_millis(50), home_online)
                    .is_none()
            );
            let after_expiry = recovery.on_wake(t + GAME_RECONCILE_WINDOW + Duration::from_millis(70), home_online, true);
            assert_eq!(after_expiry.reconciliation, GameReconciliation::BigPictureActive);
            assert!(!after_expiry.restore_bigpicture_focus);

            // Cycle part C: disconnect while sleeping + game exited before reconnect; duplicate
            // reconnect/wake does not replay the exit and preserves zero-DPMS invariant.
            t += Duration::from_secs(3);
            let game3 = big_picture_state(Some(app + 200), true);
            recovery.on_prepare_for_sleep(game3.as_snapshot());
            recovery.on_monitor_lost();
            let rec = recovery.on_reconnected(t, home_offline);
            assert_eq!(
                rec.reconciliation,
                GameReconciliation::GameExitedRestoreBigPicture { app_id: Some(app + 200) }
            );
            assert!(rec.restore_bigpicture_focus);
            assert!(rec.reconnect_grace_started);
            assert!(recovery.network_popups_paused());

            // Duplicate wake while still offline (before Reconnecting or deferred error) keeps WakeGrace paused.
            let dup_offline = recovery.on_wake(t + Duration::from_millis(40), home_offline, false);
            assert_eq!(dup_offline.reconciliation, GameReconciliation::BigPictureActive);
            assert!(dup_offline.reconnect_grace_started);
            assert!(recovery.network_popups_paused());
            assert!(recovery.should_suppress_network_error("Network is unreachable"));
            assert!(recovery.on_link_online());
            assert!(!recovery.network_popups_paused());

            // Cycle part D: pre-sleep BigPictureUi where a game is already running on wake
            // keeps LiveResyncOnly and updates last_awake to the running game.
            t += Duration::from_secs(1);
            recovery.on_prepare_for_sleep(home_online.as_snapshot());
            let started = recovery.on_wake(t, game, false);
            assert_eq!(started.reconciliation, GameReconciliation::BigPictureActive);
            assert_eq!(started.pad_refresh, PadRefreshAction::LiveResyncOnly);
            assert!(!started.restore_bigpicture_focus);
            let exited_next = recovery.on_wake(t + Duration::from_millis(50), home_online, true);
            assert_eq!(
                exited_next.reconciliation,
                GameReconciliation::GameExitedRestoreBigPicture { app_id: Some(app) }
            );
            assert_eq!(recovery.dpms_toggles(), 0);
            t += Duration::from_secs(1);
        }
    }

    #[test]
    fn w52_m28o_source_switch_unplugged_held_pad_and_overtaken_rebind_multi_cycle() {
        let mut t = Instant::now();
        let mut recovery = Recovery::default();
        let home = big_picture_state(None, true);
        let builtin = PadDeviceSnapshot {
            device_id: "odin-builtin-0".into(),
            transport: PadTransport::BuiltIn,
            connected: true,
        };
        let usb = PadDeviceSnapshot {
            device_id: "usb-xbox-1".into(),
            transport: PadTransport::Usb,
            connected: true,
        };
        let bt = PadDeviceSnapshot {
            device_id: "bt-dualsense-2".into(),
            transport: PadTransport::Bluetooth,
            connected: true,
        };
        let guest = PadDeviceSnapshot {
            device_id: "usb-guest-9".into(),
            transport: PadTransport::Usb,
            connected: true,
        };

        for _cycle in 0..3 {
            recovery.observe_connected_pads(&[builtin.clone(), usb.clone(), bt.clone()]);

            // USB holds BTN_A before sleep; builtin and BT are neutral.
            let pre_usb = recovery.observe_source_input(&pad_sample("usb-xbox-1", BTN_A, 0.0, 0.0), t, false);
            assert_eq!(pre_usb.fresh_presses_mask, BTN_A);

            recovery.begin_sleep_pads(&[builtin.clone(), usb.clone(), bt.clone()]);
            recovery.on_prepare_for_sleep(home.as_snapshot());

            // Wake #1: USB was unplugged during sleep; builtin, BT, and a guest pad are present.
            t += Duration::from_secs(1);
            let _ = recovery.on_wake(t, home, false);
            let step1 = recovery
                .tick_pad_rebind(t, false, false, || vec![bt.clone(), builtin.clone(), guest.clone()])
                .expect("expected Wake #1 rebind");
            assert!(matches!(
                &step1,
                PadRebindStep::Rebind { bindings, .. }
                    if bindings.iter().map(|b| (b.slot, b.device_id.as_str())).collect::<Vec<_>>()
                        == vec![(0, "odin-builtin-0"), (2, "bt-dualsense-2"), (3, "usb-guest-9")]
            ));

            // Source switch to neutral builtin/BT: first real button press is NOT dropped!
            let builtin_first = recovery.observe_source_input(
                &pad_sample("odin-builtin-0", BTN_A, 0.0, 0.0),
                t + Duration::from_millis(20),
                false,
            );
            assert_eq!(builtin_first.fresh_presses_mask, BTN_A);
            assert_eq!(builtin_first.suppressed_mask, 0);
            let _ = recovery.observe_source_input(
                &pad_sample("odin-builtin-0", 0, 0.0, 0.0),
                t + Duration::from_millis(30),
                false,
            );

            // Unknown guest arriving with BTN_X held is baselined only (no ghost press).
            let guest_held = recovery.observe_source_input(
                &pad_sample("usb-guest-9", BTN_X, 0.0, 0.0),
                t + Duration::from_millis(35),
                false,
            );
            assert!(guest_held.baseline_only);
            assert_eq!(guest_held.fresh_presses_mask, 0);
            let _ = recovery.observe_source_input(
                &pad_sample("usb-guest-9", 0, 0.0, 0.0),
                t + Duration::from_millis(45),
                false,
            );

            // Overtaken second suspend/wake BEFORE Wake #1 rebind settles:
            // must preserve unsettled USB(1) AND guest(3) reservations.
            t += Duration::from_millis(100);
            let _ = recovery.on_wake(t, home, true);
            let step2 = recovery
                .tick_pad_rebind(t, false, false, || vec![bt.clone(), builtin.clone(), guest.clone()])
                .expect("expected Wake #2 rebind");
            assert!(matches!(
                &step2,
                PadRebindStep::Rebind { bindings, .. }
                    if bindings.iter().map(|b| (b.slot, b.device_id.as_str())).collect::<Vec<_>>()
                        == vec![(0, "odin-builtin-0"), (2, "bt-dualsense-2"), (3, "usb-guest-9")]
            ));

            // Rebind exhausts after PAD_REBIND_BUDGET without unplugged USB(1):
            // dead USB fence must be retired so destructive-input suppression does NOT stay stuck forever.
            let exhaust_t = t + PAD_REBIND_BUDGET;
            let exhausted = recovery
                .tick_pad_rebind(exhaust_t, false, false, || vec![bt.clone(), builtin.clone(), guest.clone()])
                .expect("expected Exhausted step");
            assert!(matches!(exhausted, PadRebindStep::Exhausted { .. }));
            assert!(!recovery.is_destructive_input_suppressed(exhaust_t));

            // If USB is replugged later while still holding BTN_A, it must baseline first (no ghost press),
            // then admit its first real press after release.
            let usb_replugged = recovery.observe_source_input(
                &pad_sample("usb-xbox-1", BTN_A, 0.0, 0.0),
                exhaust_t + Duration::from_millis(50),
                false,
            );
            assert!(usb_replugged.baseline_only);
            assert_eq!(usb_replugged.fresh_presses_mask, 0);
            let _ = recovery.observe_source_input(
                &pad_sample("usb-xbox-1", 0, 0.0, 0.0),
                exhaust_t + Duration::from_millis(70),
                false,
            );
            let usb_fresh = recovery.observe_source_input(
                &pad_sample("usb-xbox-1", BTN_A, 0.0, 0.0),
                exhaust_t + Duration::from_millis(90),
                false,
            );
            assert_eq!(usb_fresh.fresh_presses_mask, BTN_A);
            let _ = recovery.observe_source_input(
                &pad_sample("usb-xbox-1", 0, 0.0, 0.0),
                exhaust_t + Duration::from_millis(110),
                false,
            );

            // Explicit disconnect (`connected: false`) while a pad holds a post-boundary Guide fence
            // retires that dead fence immediately so destructive-input suppression does not stay stuck.
            let _ = recovery.observe_source_input(
                &pad_sample("bt-dualsense-2", BTN_GUIDE, 0.0, 0.0),
                exhaust_t + Duration::from_millis(120),
                false,
            );
            recovery.on_monitor_lost();
            assert!(recovery.is_destructive_input_suppressed(exhaust_t + Duration::from_millis(125)));
            let bt_off = PadDeviceSnapshot { connected: false, ..bt.clone() };
            recovery.observe_connected_pads(&[builtin.clone(), bt_off]);
            assert!(!recovery.is_destructive_input_suppressed(exhaust_t + Duration::from_millis(130)));
            // Re-establish neutral baseline on builtin after the MonitorLost gap before next cycle.
            let _ = recovery.observe_source_input(
                &pad_sample("odin-builtin-0", 0, 0.0, 0.0),
                exhaust_t + Duration::from_millis(140),
                false,
            );
            assert_eq!(recovery.dpms_toggles(), 0);
            t = exhaust_t + Duration::from_secs(1);
        }
    }
}
