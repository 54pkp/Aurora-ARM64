//! Portable suspend/resume recovery coordinator for Odin 3 (Armada Linux ARM64).
//!
//! Tracks pre-sleep activity (game vs Big Picture UI), pauses transient network
//! error popups across sleep and a bounded post-wake reconnect grace window
//! (reusing the transient boot/DNS retry discipline), reconciles game survival
//! vs exit after wake, schedules safe pad enumeration refreshes, and enforces
//! a strict zero-DPMS-toggle guarantee for Qualcomm SM8750 DSI
//! (`panel-chipone-icna35xx` wedges with `-110` if userland toggles DPMS).

#![cfg_attr(not(all(target_os = "linux", target_arch = "aarch64")), allow(dead_code))]

use model::AppId;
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

/// Quiet settle window when Steam still reports `Link::Online` immediately on wake
/// (gives a stale TCP socket a brief window to drop without firing an error toast).
pub(crate) const ONLINE_SETTLE_GRACE: Duration = Duration::from_secs(4);

/// Post-wake window to catch delayed `GameStopped` / child-exit notices after
/// kernel task thaw before concluding the pre-sleep game survived suspend.
pub(crate) const GAME_RECONCILE_WINDOW: Duration = Duration::from_secs(2);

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

/// Returns `true` if a Sway configuration snippet or IPC command attempts to
/// toggle DPMS or output power/enable state. Qualcomm SM8750 DSI
/// (`panel-chipone-icna35xx`) wedges with `-110` if userland toggles DPMS.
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
            .map(|t| t.to_ascii_lowercase())
            .collect();
        if tokens.iter().any(|t| t == "dpms") {
            return true;
        }
        if let Some(pos) = tokens.iter().position(|t| t == "output") {
            let rest = &tokens[pos + 1..];
            if rest
                .iter()
                .any(|t| matches!(t.as_str(), "power" | "disable" | "enable"))
            {
                return true;
            }
        }
    }
    false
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
            next_action_at: now + ROUTE_POLL_INTERVAL,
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
            if ready && self.seen_route {
                self.route_settled = true;
            } else {
                self.seen_route = ready;
                self.next_action_at = now + ROUTE_POLL_INTERVAL;
                return ReconnectStep::Wait(
                    self.next_action_at
                        .min(self.deadline)
                        .saturating_duration_since(now),
                );
            }
        } else if !route_ready() {
            // Route disappeared again between retries; wait for it to re-settle
            // without burning a retry slot (still bounded by `self.deadline`).
            self.route_settled = false;
            self.seen_route = false;
            self.next_action_at = now + ROUTE_POLL_INTERVAL;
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
}

impl Recovery {
    /// Keep the latest awake activity fresh so that even if the kernel freezes
    /// the UI thread across a `PrepareForSleep(true)` -> `PrepareForSleep(false)`
    /// pair, wake reconciliation still knows whether a game was running.
    pub(crate) fn observe_awake(&mut self, snapshot: PreSleepSnapshot) {
        if self.phase != Phase::Sleeping && self.pending_reconcile.is_none() {
            self.last_awake = Some(snapshot);
        }
    }

    /// Handle `logind` `PrepareForSleep(true)`.
    pub(crate) fn on_prepare_for_sleep(&mut self, current: PreSleepSnapshot) -> SleepEffects {
        self.phase = Phase::Sleeping;
        self.pre_sleep = Some(current);
        self.last_awake = Some(current);
        self.pending_reconcile = None;
        self.reconnect = None;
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

    /// Handle `Action::MonitorLost`. Never leaves popups paused indefinitely
    /// and never infers a wake-up or DPMS change.
    pub(crate) fn on_monitor_lost(&mut self) {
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
                    (
                        GameReconciliation::GameSurvived { app_id },
                        PadRefreshAction::LiveResyncOnly,
                        false,
                    )
                } else {
                    self.pending_reconcile = None;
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

        let want_reconnect_grace = !current.demo
            && !current.wants_offline
            && !snapshot.wants_offline
            && (snapshot.was_online
                || current.is_reconnecting
                || self.deferred_connection_error.is_some());
        if want_reconnect_grace {
            let already_disconnected =
                current.is_reconnecting || !current.is_online || self.deferred_connection_error.is_some();
            self.reconnect = Some(ReconnectGrace::new(now, already_disconnected));
            self.phase = Phase::WakeGrace;
        } else {
            self.reconnect = None;
            self.phase = Phase::Awake;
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

        // Early tick before first 250ms poll interval must not invoke route probe.
        assert_eq!(
            recovery.tick_reconnect(start, || panic!("early route probe"), false, true, false),
            Some(ReconnectTick::Wait(ROUTE_POLL_INTERVAL))
        );

        // Route still down at +250ms.
        assert_eq!(
            recovery.tick_reconnect(start + ROUTE_POLL_INTERVAL, || false, false, true, false),
            Some(ReconnectTick::Wait(ROUTE_POLL_INTERVAL))
        );

        // Route comes up at +500ms -> requires two consecutive ready ticks to settle.
        assert_eq!(
            recovery.tick_reconnect(start + ROUTE_POLL_INTERVAL * 2, || true, false, true, false),
            Some(ReconnectTick::Wait(ROUTE_POLL_INTERVAL))
        );

        // Route settled at +750ms -> triggers attempt 1 with 1500ms backoff.
        assert_eq!(
            recovery.tick_reconnect(start + ROUTE_POLL_INTERVAL * 3, || true, false, true, false),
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
}
