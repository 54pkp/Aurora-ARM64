//! Per-plugin fault isolation guard (`D04`) for Decky plugin WebKit/renderer
//! crashes and backend RPC timeouts.
//!
//! Tracks crash and RPC timeout timestamps per plugin inside a sliding window
//! (`WINDOW_SECS = 120`). Once a plugin reaches `MAX_CRASHES = 3` crashes
//! within the window, it is quarantined with an actionable notice key while
//! all other Decky plugins remain unaffected. Quarantine persists until
//! explicitly cleared via manual user retry or plugin reload.

use super::loader::Failure;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// Bounded exponential backoff schedule for automatic Decky disconnect recovery
/// (`D02.07`): `500ms -> 1500ms -> 4000ms`. After 3 automatic attempts, Aurora
/// stops auto-retrying and waits for an explicit manual `"Reconnect Decky"` press.
pub(super) const RECONNECT_BACKOFF_SCHEDULE: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_millis(1_500),
    Duration::from_millis(4_000),
];

/// Decision returned by [`DisconnectRecovery::poll`] describing whether an
/// automatic reconnect attempt may proceed now, is waiting on backoff, requires
/// manual intervention, or is hard-yielded to official Steam.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RecoveryDecision {
    /// No active failure / ready immediately.
    Ready,
    /// Backoff window elapsed; caller may run one bounded reconnect attempt.
    RetryNow {
        #[cfg(test)]
        attempt: u8,
    },
    /// Waiting for backoff deadline before the next automatic reconnect attempt.
    Wait {
        remaining: Duration,
        #[cfg(test)]
        attempt: u8,
    },
    /// Automatic retries exhausted or manual-only failure; user must press `"Reconnect Decky"`.
    ManualRequired,
    /// Official Steam owns Decky's frontend slot (`Failure::Steam`). Hard yield:
    /// never auto-retry and never fight official Steam's session.
    YieldedToSteam,
}

/// Bounded disconnect-recovery state machine for Decky Loader (`D02.04`/`D02.05`/`D02.07`).
///
/// - Enforces exponential backoff `500ms -> 1500ms -> 4000ms` (max 3 auto retries).
/// - Resets immediately when the user presses `"Reconnect Decky"`.
/// - Hard-yields whenever `Failure::Steam` is active so Aurora never fights
///   official Steam's Decky frontend session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct DisconnectRecovery {
    attempts: u8,
    next_retry_at: Option<Instant>,
    #[cfg(test)]
    last_failure: Option<Failure>,
    yielded_to_steam: bool,
    exhausted: bool,
}

impl DisconnectRecovery {
    #[cfg(test)]
    pub(super) const fn new() -> Self {
        Self {
            attempts: 0,
            next_retry_at: None,
            last_failure: None,
            yielded_to_steam: false,
            exhausted: false,
        }
    }

    pub(super) const fn is_auto_recoverable(failure: Failure) -> bool {
        matches!(
            failure,
            Failure::Interrupted | Failure::Timeout | Failure::Busy | Failure::Unreachable
        )
    }

    /// Records a Loader connection/runtime failure at `now`.
    /// Returns `Some(delay)` if a bounded automatic retry was scheduled, or
    /// `None` if hard-yielded to official Steam or manual retry is required.
    pub(super) fn record_failure(&mut self, failure: Failure, now: Instant) -> Option<Duration> {
        // A late timeout/disconnect from a displaced session cannot release
        // official Steam's reservation. A manual probe or a confirmed healthy
        // response explicitly starts a new recovery epoch.
        if self.yielded_to_steam { return None; }
        #[cfg(test)]
        {
            self.last_failure = Some(failure);
        }
        if failure == Failure::Steam {
            self.yielded_to_steam = true;
            self.exhausted = false;
            self.next_retry_at = None;
            return None;
        }
        self.yielded_to_steam = false;
        if !Self::is_auto_recoverable(failure) {
            self.exhausted = true;
            self.next_retry_at = None;
            return None;
        }
        let idx = usize::from(self.attempts);
        if let Some(&delay) = RECONNECT_BACKOFF_SCHEDULE.get(idx) {
            self.attempts = self.attempts.saturating_add(1);
            self.exhausted = false;
            self.next_retry_at = now.checked_add(delay);
            Some(delay)
        } else {
            self.exhausted = true;
            self.next_retry_at = None;
            None
        }
    }

    /// Evaluates the current recovery state at `now`.
    pub(super) fn poll(&self, now: Instant) -> RecoveryDecision {
        if self.yielded_to_steam {
            return RecoveryDecision::YieldedToSteam;
        }
        if self.exhausted {
            return RecoveryDecision::ManualRequired;
        }
        match self.next_retry_at {
            Some(deadline) if now < deadline => RecoveryDecision::Wait {
                remaining: deadline.saturating_duration_since(now),
                #[cfg(test)]
                attempt: self.attempts,
            },
            Some(_) => RecoveryDecision::RetryNow {
                #[cfg(test)]
                attempt: self.attempts,
            },
            None => RecoveryDecision::Ready,
        }
    }

    /// Marks that the currently due automatic reconnect attempt has started so
    /// the same deadline cannot fire twice while the request is in flight.
    pub(super) fn on_attempt_started(&mut self) {
        self.next_retry_at = None;
    }

    /// Immediately resets backoff, exhaustion, and yield state when the user
    /// explicitly presses `"Reconnect Decky"`.
    pub(super) fn on_manual_reconnect(&mut self) {
        self.attempts = 0;
        self.next_retry_at = None;
        #[cfg(test)]
        {
            self.last_failure = None;
        }
        self.yielded_to_steam = false;
        self.exhausted = false;
    }

    /// Clears disconnect recovery state after a healthy Decky Loader response.
    pub(super) fn on_connected(&mut self) {
        self.on_manual_reconnect();
    }

    #[cfg(test)]
    pub(super) const fn attempts(&self) -> u8 {
        self.attempts
    }

    #[cfg(test)]
    pub(super) const fn is_yielded_to_steam(&self) -> bool {
        self.yielded_to_steam
    }

    #[cfg(test)]
    pub(super) const fn last_failure(&self) -> Option<Failure> {
        self.last_failure
    }
}

/// Maximum number of WebKit/renderer crashes allowed within [`WINDOW_SECS`]
/// before a plugin is quarantined.
pub(crate) const MAX_CRASHES: usize = 3;

/// Sliding window length in seconds for tracking plugin crashes and RPC timeouts.
pub(crate) const WINDOW_SECS: u64 = 120;

/// Sliding window duration corresponding to [`WINDOW_SECS`].
pub(crate) const WINDOW: Duration = Duration::from_secs(WINDOW_SECS);

/// English translation key for the actionable notice shown when a crash-looping plugin is quarantined.
pub(crate) const QUARANTINE_NOTICE_KEY: &str =
    "This plugin exited abnormally multiple times and loading is paused to protect the UI. You can reset and retry manually.";

/// Short bursts remain telemetry. Six spaced observations span at least half a window.
const MIN_TIMEOUT_OBSERVATIONS: usize = 6;
pub(crate) const RPC_QUARANTINE_NOTICE_KEY: &str =
    "Repeated RPC timeouts paused this plugin. Review the failure before retrying.";

fn record_timeout_vote(votes: &mut VecDeque<Instant>, now: Instant, window: Duration) -> bool {
    let gap = (window / 10).max(Duration::from_millis(1));
    if votes.back().is_none_or(|&last| now.saturating_duration_since(last) >= gap) {
        if votes.len() >= MIN_TIMEOUT_OBSERVATIONS { votes.pop_front(); }
        votes.push_back(now);
    }
    votes.len() >= MIN_TIMEOUT_OBSERVATIONS
}

/// Kind of fault recorded against a Decky plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FaultKind {
    /// WebKit or renderer process exited abnormally.
    RendererCrash,
    /// Backend RPC call exceeded its timeout budget.
    RpcTimeout,
}

/// Point-in-time health summary for a single Decky plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PluginHealth {
    /// Number of WebKit/renderer crashes within the active sliding window.
    pub crashes_in_window: usize,
    /// Number of RPC timeouts within the active sliding window.
    pub rpc_timeouts_in_window: usize,
    /// Whether the plugin is currently quarantined from loading.
    pub quarantined: bool,
    /// English translation key for the actionable notice when quarantined.
    pub notice: Option<&'static str>,
}

impl PluginHealth {
    /// The quarantine reason is a current state receipt. Sliding-window
    /// counters may have expired independently; they are history only.
    pub(crate) fn current_quarantine_notice(self) -> Option<&'static str> {
        if self.quarantined { self.notice } else { None }
    }

    /// Returns `true` when the plugin is allowed to load or open.
    #[cfg(test)]
    pub(crate) const fn can_load(self) -> bool {
        !self.quarantined
    }
}

#[derive(Debug, Default)]
struct PluginRecord {
    crashes: VecDeque<Instant>,
    rpc_timeouts: VecDeque<Instant>,
    // Burst telemetry may roll over many times during one sustained outage.
    // Retain six independent, spaced votes irrespective of the burst rate.
    timeout_votes: VecDeque<Instant>,
    quarantined_at: Option<(Instant, FaultKind)>,
}

impl PluginRecord {
    // Keep recent timestamps, not an unbounded log. The crash capacity is at
    // least the configured quarantine threshold; timeout telemetry never
    // quarantines a slow but otherwise healthy sibling.
    fn append_bounded(samples: &mut VecDeque<Instant>, now: Instant, capacity: usize) {
        if samples.len() >= capacity { samples.pop_front(); }
        samples.push_back(now);
    }

    fn prune(&mut self, now: Instant, window: Duration) {
        self.crashes
            .retain(|&ts| now.saturating_duration_since(ts) <= window);
        self.rpc_timeouts.retain(|&ts| now.saturating_duration_since(ts) <= window);
        self.timeout_votes.retain(|&ts| now.saturating_duration_since(ts) <= window);
    }

    fn snapshot(&self) -> PluginHealth {
        let quarantined = self.quarantined_at.is_some();
        PluginHealth {
            crashes_in_window: self.crashes.len(),
            rpc_timeouts_in_window: self.rpc_timeouts.len(),
            quarantined,
            notice: self.quarantined_at.map(|(_, cause)| match cause {
                FaultKind::RendererCrash => QUARANTINE_NOTICE_KEY,
                FaultKind::RpcTimeout => RPC_QUARANTINE_NOTICE_KEY,
            }),
        }
    }
}

/// Per-plugin Decky fault isolation guard (`D04`).
///
/// Each plugin is tracked independently by name so a crash-looping plugin is
/// quarantined without impacting any other Decky plugin.
#[derive(Debug)]
pub(crate) struct HealthGuard {
    max_crashes: usize,
    window: Duration,
    plugins: HashMap<String, PluginRecord>,
}

impl Default for HealthGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl HealthGuard {
    /// Creates a guard with the default `MAX_CRASHES` and `WINDOW` thresholds.
    pub(crate) fn new() -> Self {
        Self::with_limits(MAX_CRASHES, WINDOW)
    }

    /// Creates a guard with custom crash threshold and sliding window.
    pub(crate) fn with_limits(max_crashes: usize, window: Duration) -> Self {
        Self {
            max_crashes: max_crashes.max(1),
            window,
            plugins: HashMap::new(),
        }
    }

    /// Records a WebKit/renderer crash for `plugin` at the current time.
    pub(crate) fn record_crash(&mut self, plugin: &str) -> PluginHealth {
        self.record_crash_at(plugin, Instant::now())
    }

    /// Records a WebKit/renderer crash for `plugin` at `now`.
    pub(crate) fn record_crash_at(&mut self, plugin: &str, now: Instant) -> PluginHealth {
        self.record_fault_at(plugin, FaultKind::RendererCrash, now)
    }

    /// Records a backend RPC timeout for `plugin` at the current time.
    pub(crate) fn record_rpc_timeout(&mut self, plugin: &str) -> PluginHealth {
        self.record_rpc_timeout_at(plugin, Instant::now())
    }

    /// Records a backend RPC timeout for `plugin` at `now`.
    pub(crate) fn record_rpc_timeout_at(&mut self, plugin: &str, now: Instant) -> PluginHealth {
        self.record_fault_at(plugin, FaultKind::RpcTimeout, now)
    }

    /// Records a fault of `kind` for `plugin` at `now` and returns its updated health.
    pub(crate) fn record_fault_at(
        &mut self,
        plugin: &str,
        kind: FaultKind,
        now: Instant,
    ) -> PluginHealth {
        const SAMPLE_CAP: usize = 256;
        if !self.plugins.contains_key(plugin) && self.plugins.len() >= 64 {
            let window = self.window;
            self.plugins.retain(|_, record| {
                record.prune(now, window);
                record.quarantined_at.is_some() || !record.crashes.is_empty() || !record.rpc_timeouts.is_empty()
            });
        }
        let entry = self.plugins.entry(plugin.to_owned()).or_default();
        entry.prune(now, self.window);
        match kind {
            FaultKind::RendererCrash => {
                PluginRecord::append_bounded(&mut entry.crashes, now, self.max_crashes.max(SAMPLE_CAP));
                if entry.crashes.len() >= self.max_crashes && entry.quarantined_at.is_none() {
                    entry.quarantined_at = Some((now, kind));
                }
            }
            FaultKind::RpcTimeout => {
                PluginRecord::append_bounded(&mut entry.rpc_timeouts, now, SAMPLE_CAP);
                if entry.quarantined_at.is_none() && record_timeout_vote(&mut entry.timeout_votes, now, self.window) {
                    entry.quarantined_at = Some((now, kind));
                }
            }
        }
        entry.snapshot()
    }

    /// Returns the current health snapshot for `plugin`, pruning expired events.
    pub(crate) fn health(&mut self, plugin: &str) -> PluginHealth {
        self.health_at(plugin, Instant::now())
    }

    /// Returns the health snapshot for `plugin` at `now`, pruning expired events.
    pub(crate) fn health_at(&mut self, plugin: &str, now: Instant) -> PluginHealth {
        let Some(entry) = self.plugins.get_mut(plugin) else {
            return PluginHealth {
                crashes_in_window: 0,
                rpc_timeouts_in_window: 0,
                quarantined: false,
                notice: None,
            };
        };
        entry.prune(now, self.window);
        entry.snapshot()
    }

    /// Returns `true` if `plugin` is currently quarantined.
    pub(crate) fn is_quarantined(&self, plugin: &str) -> bool {
        self.plugins
            .get(plugin)
            .is_some_and(|record| record.quarantined_at.is_some())
    }

    /// Returns `true` if `plugin` is permitted to load.
    pub(crate) fn can_load(&self, plugin: &str) -> bool {
        !self.is_quarantined(plugin)
    }

    /// Returns the actionable notice key if `plugin` is quarantined.
    pub(crate) fn quarantine_notice(&self, plugin: &str) -> Option<&'static str> {
        self.plugins.get(plugin).and_then(|record| record.snapshot().notice)
    }

    /// Returns a sorted list of currently quarantined plugin names.
    pub(crate) fn quarantined_plugins(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self
            .plugins
            .iter()
            .filter_map(|(name, record)| record.quarantined_at.is_some().then_some(name.as_str()))
            .collect();
        names.sort_unstable();
        names
    }

    /// Returns the number of crashes for `plugin` within the sliding window at `now`.
    #[cfg(test)]
    pub(crate) fn crash_count_at(&mut self, plugin: &str, now: Instant) -> usize {
        self.health_at(plugin, now).crashes_in_window
    }

    /// Returns the number of RPC timeouts for `plugin` within the sliding window at `now`.
    #[cfg(test)]
    pub(crate) fn rpc_timeout_count_at(&mut self, plugin: &str, now: Instant) -> usize {
        self.health_at(plugin, now).rpc_timeouts_in_window
    }

    /// Clears quarantine and sliding-window fault history for `plugin`.
    ///
    /// Returns `true` if `plugin` was quarantined prior to reset.
    pub(crate) fn reset_plugin(&mut self, plugin: &str) -> bool {
        self.plugins
            .remove(plugin)
            .is_some_and(|record| record.quarantined_at.is_some())
    }

    /// Clears quarantine and fault history when the user triggers a manual retry.
    ///
    /// Returns `true` if `plugin` was quarantined prior to retry.
    pub(crate) fn on_user_retry(&mut self, plugin: &str) -> bool {
        self.is_quarantined(plugin) && self.reset_plugin(plugin)
    }

    /// A reviewed reload resets crash history; a sustained RPC outage still requires manual retry.
    ///
    /// Returns `true` if `plugin` was quarantined prior to reload.
    pub(crate) fn on_plugin_reload(&mut self, plugin: &str) -> bool {
        // A lifecycle receipt alone does not establish an RPC backend's recovery.
        if self.quarantine_notice(plugin) == Some(RPC_QUARANTINE_NOTICE_KEY) { return false; }
        self.reset_plugin(plugin)
    }

    /// Clears all tracked plugin health state and quarantines.
    #[cfg(test)]
    pub(crate) fn reset_all(&mut self) {
        self.plugins.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quarantines_plugin_after_max_crashes_within_window() {
        let mut guard = HealthGuard::new();
        let t0 = Instant::now();

        let h1 = guard.record_crash_at("Crashy", t0);
        assert_eq!(h1.crashes_in_window, 1);
        assert!(!h1.quarantined);
        assert!(h1.can_load());
        assert_eq!(h1.notice, None);

        let h2 = guard.record_crash_at("Crashy", t0 + Duration::from_secs(60));
        assert_eq!(h2.crashes_in_window, 2);
        assert!(!h2.quarantined);
        assert!(h2.can_load());
        assert_eq!(h2.notice, None);

        // Exactly at the 120s boundary is still within WINDOW_SECS = 120.
        let h3 = guard.record_crash_at("Crashy", t0 + Duration::from_secs(WINDOW_SECS));
        assert_eq!(h3.crashes_in_window, MAX_CRASHES);
        assert!(h3.quarantined);
        assert!(!h3.can_load());
        assert_eq!(h3.notice, Some(QUARANTINE_NOTICE_KEY));
        assert_eq!(
            guard.quarantine_notice("Crashy"),
            Some("This plugin exited abnormally multiple times and loading is paused to protect the UI. You can reset and retry manually.")
        );
        assert!(guard.is_quarantined("Crashy"));
        assert!(!guard.can_load("Crashy"));
    }

    #[test]
    fn w52_quarantine_notice_is_current_even_when_history_expires() {
        let mut guard = HealthGuard::new();
        let now = Instant::now();
        for i in 0..MIN_TIMEOUT_OBSERVATIONS {
            guard.record_rpc_timeout_at("Synthetic", now + Duration::from_secs(12 * i as u64));
        }
        let late = now + Duration::from_secs(600);
        let current = guard.health_at("Synthetic", late);
        assert!(current.quarantined);
        assert_eq!(current.rpc_timeouts_in_window, 0);
        assert_eq!(current.current_quarantine_notice(), Some(RPC_QUARANTINE_NOTICE_KEY));
        assert!(guard.on_user_retry("Synthetic"));
        let reset = guard.health_at("Synthetic", late);
        assert!(!reset.quarantined);
        assert_eq!(reset.current_quarantine_notice(), None);
    }

    #[test]
    fn sliding_window_evicts_old_crashes_before_quarantine() {
        let mut guard = HealthGuard::new();
        let t0 = Instant::now();

        guard.record_crash_at("Flaky", t0);
        guard.record_crash_at("Flaky", t0 + Duration::from_secs(30));

        // First crash at t0 is older than 120s at t0 + 121s, so only 2 crashes remain.
        let h3 = guard.record_crash_at("Flaky", t0 + Duration::from_secs(WINDOW_SECS + 1));
        assert_eq!(h3.crashes_in_window, 2);
        assert!(!h3.quarantined);
        assert!(guard.can_load("Flaky"));

        // Another crash while the t0+30s and t0+121s crashes are still in-window triggers quarantine.
        let h4 = guard.record_crash_at("Flaky", t0 + Duration::from_secs(140));
        assert_eq!(h4.crashes_in_window, 3);
        assert!(h4.quarantined);
        assert_eq!(h4.notice, Some(QUARANTINE_NOTICE_KEY));
    }

    #[test]
    fn quarantine_persists_after_window_until_manual_reset() {
        let mut guard = HealthGuard::new();
        let t0 = Instant::now();

        guard.record_crash_at("Stuck", t0);
        guard.record_crash_at("Stuck", t0 + Duration::from_secs(5));
        guard.record_crash_at("Stuck", t0 + Duration::from_secs(10));
        assert!(guard.is_quarantined("Stuck"));

        // Even long after the 120s window passes, quarantine stays active until manual retry/reload.
        let later = guard.health_at("Stuck", t0 + Duration::from_secs(WINDOW_SECS * 3));
        assert_eq!(later.crashes_in_window, 0);
        assert!(later.quarantined);
        assert!(!later.can_load());
        assert_eq!(later.notice, Some(QUARANTINE_NOTICE_KEY));
    }

    #[test]
    fn isolates_faulty_plugin_without_affecting_other_plugins() {
        let mut guard = HealthGuard::new();
        let t0 = Instant::now();

        for offset in [0, 10, 20] {
            guard.record_crash_at("BadPlugin", t0 + Duration::from_secs(offset));
        }
        guard.record_crash_at("HealthyPlugin", t0 + Duration::from_secs(15));
        guard.record_rpc_timeout_at("HealthyPlugin", t0 + Duration::from_secs(16));

        assert!(guard.is_quarantined("BadPlugin"));
        assert!(!guard.can_load("BadPlugin"));
        assert_eq!(guard.quarantined_plugins(), vec!["BadPlugin"]);

        // Other plugins remain completely unaffected (D04 fault isolation).
        assert!(!guard.is_quarantined("HealthyPlugin"));
        assert!(guard.can_load("HealthyPlugin"));
        assert_eq!(guard.quarantine_notice("HealthyPlugin"), None);
        let healthy = guard.health_at("HealthyPlugin", t0 + Duration::from_secs(20));
        assert_eq!(healthy.crashes_in_window, 1);
        assert_eq!(healthy.rpc_timeouts_in_window, 1);
        assert!(!healthy.quarantined);

        // Untracked plugins are also unaffected.
        assert!(!guard.is_quarantined("UntouchedPlugin"));
        assert!(guard.can_load("UntouchedPlugin"));
        let untouched = guard.health_at("UntouchedPlugin", t0 + Duration::from_secs(20));
        assert_eq!(untouched.crashes_in_window, 0);
        assert_eq!(untouched.rpc_timeouts_in_window, 0);
        assert!(!untouched.quarantined);
    }

    #[test]
    fn tracks_rpc_timeouts_in_sliding_window_without_false_quarantine() {
        let mut guard = HealthGuard::new();
        let t0 = Instant::now();

        for i in 0..5 {
            let h = guard.record_rpc_timeout_at("SlowRpc", t0 + Duration::from_secs(i * 10));
            assert_eq!(h.rpc_timeouts_in_window, (i + 1) as usize);
            assert_eq!(h.crashes_in_window, 0);
            assert!(!h.quarantined);
            assert!(h.can_load());
            assert_eq!(h.notice, None);
        }

        // At t0 + 135s, timeouts at t0 (0s) and t0 + 10s have expired (>120s), leaving 20s, 30s, 40s.
        assert_eq!(
            guard.rpc_timeout_count_at("SlowRpc", t0 + Duration::from_secs(135)),
            3
        );
        // At t0 + 170s, all timeouts have expired.
        assert_eq!(
            guard.rpc_timeout_count_at("SlowRpc", t0 + Duration::from_secs(170)),
            0
        );
        assert!(guard.can_load("SlowRpc"));
    }

    #[test]
    fn manual_retry_and_reload_unquarantine_and_reset_budget() {
        let mut guard = HealthGuard::new();
        let t0 = Instant::now();

        for offset in [0, 1, 2] {
            guard.record_crash_at("Recoverable", t0 + Duration::from_secs(offset));
        }
        guard.record_rpc_timeout_at("Recoverable", t0 + Duration::from_secs(3));
        assert!(guard.is_quarantined("Recoverable"));

        // Manual retry unquarantines and clears prior counts.
        assert!(guard.on_user_retry("Recoverable"));
        assert!(!guard.on_user_retry("Recoverable"));
        assert!(!guard.is_quarantined("Recoverable"));
        assert!(guard.can_load("Recoverable"));
        assert_eq!(guard.quarantine_notice("Recoverable"), None);
        assert_eq!(guard.crash_count_at("Recoverable", t0 + Duration::from_secs(4)), 0);
        assert_eq!(
            guard.rpc_timeout_count_at("Recoverable", t0 + Duration::from_secs(4)),
            0
        );

        // Fresh crash budget applies: 2 crashes do not re-quarantine, 3rd does.
        guard.record_crash_at("Recoverable", t0 + Duration::from_secs(5));
        guard.record_crash_at("Recoverable", t0 + Duration::from_secs(6));
        assert!(!guard.is_quarantined("Recoverable"));
        guard.record_crash_at("Recoverable", t0 + Duration::from_secs(7));
        assert!(guard.is_quarantined("Recoverable"));

        // Plugin reload also clears quarantine cleanly.
        assert!(guard.on_plugin_reload("Recoverable"));
        assert!(!guard.is_quarantined("Recoverable"));
        assert!(guard.can_load("Recoverable"));
    }

    #[test]
    fn steam_preempts_pending_backoff_and_stale_failures_cannot_release_it() {
        let mut r = DisconnectRecovery::new();
        let t = Instant::now();
        assert_eq!(r.record_failure(Failure::Timeout, t), Some(RECONNECT_BACKOFF_SCHEDULE[0]));
        assert_eq!(r.record_failure(Failure::Steam, t), None);
        for late in [Failure::Interrupted, Failure::Unreachable, Failure::Busy] {
            assert_eq!(r.record_failure(late, t), None);
            assert_eq!(r.poll(t + Duration::from_secs(30)), RecoveryDecision::YieldedToSteam);
        }
        assert_eq!(r.last_failure(), Some(Failure::Steam));
        r.on_manual_reconnect();
        assert_eq!(r.attempts(), 0);
        assert_eq!(r.record_failure(Failure::Timeout, t), Some(RECONNECT_BACKOFF_SCHEDULE[0]));
    }

    #[test]
    fn resetting_a_crash_quarantine_does_not_refresh_a_siblings_two_crash_budget() {
        let mut g = HealthGuard::new();
        let t = Instant::now();
        for name in ["Wine Cellar", "Tech Collections"] {
            g.record_crash_at(name, t);
            g.record_crash_at(name, t);
        }
        assert!(g.record_crash_at("Wine Cellar", t + WINDOW).quarantined);
        assert!(g.on_user_retry("Wine Cellar"));
        assert!(g.record_crash_at("Tech Collections", t + WINDOW).quarantined);
        assert!(g.can_load("Wine Cellar"));
    }

    #[test]
    fn reset_all_clears_all_plugins() {
        let mut guard = HealthGuard::new();
        let t0 = Instant::now();

        for name in ["PluginB", "PluginA"] {
            for offset in [0, 1, 2] {
                guard.record_crash_at(name, t0 + Duration::from_secs(offset));
            }
        }
        assert_eq!(guard.quarantined_plugins(), vec!["PluginA", "PluginB"]);

        guard.reset_all();
        assert!(guard.quarantined_plugins().is_empty());
        assert!(guard.can_load("PluginA"));
        assert!(guard.can_load("PluginB"));
    }

    #[test]
    fn disconnect_recovery_follows_500_1500_4000_schedule_and_bounds_retries() {
        let mut recovery = DisconnectRecovery::new();
        let t0 = Instant::now();
        assert_eq!(recovery.poll(t0), RecoveryDecision::Ready);

        // Attempt 1: 500ms
        assert_eq!(
            recovery.record_failure(Failure::Interrupted, t0),
            Some(Duration::from_millis(500))
        );
        assert_eq!(recovery.attempts(), 1);
        assert_eq!(
            recovery.poll(t0 + Duration::from_millis(200)),
            RecoveryDecision::Wait {
                remaining: Duration::from_millis(300),
                attempt: 1,
            }
        );
        assert_eq!(
            recovery.poll(t0 + Duration::from_millis(500)),
            RecoveryDecision::RetryNow { attempt: 1 }
        );
        recovery.on_attempt_started();
        assert_eq!(recovery.poll(t0 + Duration::from_millis(500)), RecoveryDecision::Ready);

        // Attempt 2: 1500ms
        let t1 = t0 + Duration::from_millis(500);
        assert_eq!(
            recovery.record_failure(Failure::Timeout, t1),
            Some(Duration::from_millis(1_500))
        );
        assert_eq!(recovery.attempts(), 2);
        assert_eq!(
            recovery.poll(t1 + Duration::from_millis(1_499)),
            RecoveryDecision::Wait {
                remaining: Duration::from_millis(1),
                attempt: 2,
            }
        );
        assert_eq!(
            recovery.poll(t1 + Duration::from_millis(1_500)),
            RecoveryDecision::RetryNow { attempt: 2 }
        );
        recovery.on_attempt_started();

        // Attempt 3: 4000ms
        let t2 = t1 + Duration::from_millis(1_500);
        assert_eq!(
            recovery.record_failure(Failure::Busy, t2),
            Some(Duration::from_millis(4_000))
        );
        assert_eq!(recovery.attempts(), 3);
        assert_eq!(
            recovery.poll(t2 + Duration::from_millis(4_000)),
            RecoveryDecision::RetryNow { attempt: 3 }
        );
        recovery.on_attempt_started();

        // 4th failure exhausts automatic retries -> ManualRequired (no infinite loop).
        let t3 = t2 + Duration::from_millis(4_000);
        assert_eq!(recovery.record_failure(Failure::Interrupted, t3), None);
        assert_eq!(
            recovery.poll(t3 + Duration::from_secs(60)),
            RecoveryDecision::ManualRequired
        );
    }

    #[test]
    fn disconnect_recovery_resets_immediately_on_manual_reconnect_and_hard_yields_to_steam() {
        let mut recovery = DisconnectRecovery::new();
        let t0 = Instant::now();

        // Hard yield when official Steam is running: never schedules automatic retry.
        assert_eq!(recovery.record_failure(Failure::Steam, t0), None);
        assert!(recovery.is_yielded_to_steam());
        assert_eq!(recovery.last_failure(), Some(Failure::Steam));
        assert_eq!(
            recovery.poll(t0 + Duration::from_secs(300)),
            RecoveryDecision::YieldedToSteam
        );

        // Auth failure requires manual intervention immediately (no auto-retry spam).
        recovery.on_manual_reconnect();
        assert!(!recovery.is_yielded_to_steam());
        assert_eq!(recovery.poll(t0), RecoveryDecision::Ready);
        assert_eq!(recovery.record_failure(Failure::Auth, t0), None);
        assert_eq!(recovery.poll(t0), RecoveryDecision::ManualRequired);

        // Manual "Reconnect Decky" resets backoff and restores fresh 500ms first step.
        recovery.on_manual_reconnect();
        assert_eq!(recovery.attempts(), 0);
        assert_eq!(recovery.last_failure(), None);
        assert_eq!(recovery.poll(t0), RecoveryDecision::Ready);
        assert_eq!(
            recovery.record_failure(Failure::Interrupted, t0),
            Some(Duration::from_millis(500))
        );

        // Successful connection clears all disconnect state.
        recovery.on_connected();
        assert_eq!(recovery.attempts(), 0);
        assert_eq!(recovery.last_failure(), None);
        assert_eq!(recovery.poll(t0), RecoveryDecision::Ready);
    }
}

#[cfg(test)]
mod wave4_budget_tests {
    use super::*;
    #[test]
    fn sustained_rpc_outage_pauses_only_its_owner_until_explicit_retry() {
        let t = Instant::now();
        let mut g = HealthGuard::new();
        for i in 0..5 {
            for _ in 0..300 {
                assert!(g.record_rpc_timeout_at("Sample", t + Duration::from_secs(12 * i)).can_load());
            }
        }
        assert!(!g.on_user_retry("Sample")); // an unrelated or stale review cannot erase a healthy budget
        let stopped = g.record_rpc_timeout_at("Sample", t + Duration::from_secs(60));
        assert_eq!(stopped.notice, Some(RPC_QUARANTINE_NOTICE_KEY));
        assert!(!stopped.can_load());
        assert!(g.can_load("Sibling"));
        let later = g.health_at("Sample", t + Duration::from_secs(600));
        assert_eq!(later.rpc_timeouts_in_window, 0);
        assert_eq!(later.notice, stopped.notice); // the reason outlives the sliding window
        assert!(!g.on_plugin_reload("Sample"));
        assert!(!g.can_load("Sample"));
        assert!(g.on_user_retry("Sample"));
        assert!(g.can_load("Sample") && !g.on_user_retry("Sample"));
    }

    #[test]
    fn timeout_telemetry_stays_bounded_without_releasing_a_crash_quarantine() {
        let mut guard = HealthGuard::with_limits(2, Duration::from_secs(10));
        let t = Instant::now();
        guard.record_crash_at("Flaky", t);
        guard.record_crash_at("Flaky", t);
        for _ in 0..300 { guard.record_rpc_timeout_at("Slow", t); }
        assert_eq!(guard.rpc_timeout_count_at("Slow", t), 256);
        assert!(guard.is_quarantined("Flaky"));
        assert!(guard.can_load("Slow"));
    }

    #[test]
    fn w53_m28w_actionable_notice_and_recovery_boundaries_stay_continuous() {
        let mut guard = HealthGuard::new();
        let t0 = Instant::now();

        // Missing/untracked plugin reports clean loadable state with no stale notice.
        let missing = guard.health_at("MissingFrameGenPlugin", t0);
        assert!(!missing.quarantined);
        assert_eq!(missing.current_quarantine_notice(), None);
        assert!(!guard.reset_plugin("MissingFrameGenPlugin"));

        // Crash quarantine preserves actionable notice across window expiry and resets on manual retry.
        for step in 0..MAX_CRASHES {
            guard.record_crash_at("LSFG-VK + SGSR", t0 + Duration::from_secs(step as u64 * 10));
        }
        let expired = guard.health_at("LSFG-VK + SGSR", t0 + WINDOW * 2);
        assert!(expired.quarantined);
        assert_eq!(expired.crashes_in_window, 0);
        assert_eq!(expired.current_quarantine_notice(), Some(QUARANTINE_NOTICE_KEY));
        assert!(guard.on_user_retry("LSFG-VK + SGSR"));
        assert_eq!(guard.health_at("LSFG-VK + SGSR", t0 + WINDOW * 2).current_quarantine_notice(), None);

        // DisconnectRecovery: exhausted retries require manual reconnect; Steam preempts even after exhaustion.
        let mut rec = DisconnectRecovery::new();
        for _ in 0..RECONNECT_BACKOFF_SCHEDULE.len() {
            assert!(rec.record_failure(Failure::Unreachable, t0).is_some());
            rec.on_attempt_started();
        }
        assert_eq!(rec.record_failure(Failure::Unreachable, t0), None);
        assert_eq!(rec.poll(t0), RecoveryDecision::ManualRequired);
        assert_eq!(rec.record_failure(Failure::Steam, t0), None);
        assert_eq!(rec.poll(t0), RecoveryDecision::YieldedToSteam);
        rec.on_connected();
        assert_eq!(rec.poll(t0), RecoveryDecision::Ready);
    }
}

#[cfg(test)]
mod m46z_outage_tests {
    use super::*;

    #[test]
    fn transient_disconnect_recovery_observes_real_deadlines_and_gets_a_fresh_budget_after_success() {
        let mut recovery = DisconnectRecovery::new();
        let first = Instant::now();
        let first_deadline = first + RECONNECT_BACKOFF_SCHEDULE[0];
        assert_eq!(recovery.record_failure(Failure::Interrupted, first), Some(RECONNECT_BACKOFF_SCHEDULE[0]));
        // A suspended panel may paint no frames during the wait. Re-entry
        // polls the original deadline; every repaint is still the same retry.
        for t in [first, first + Duration::from_millis(200), first_deadline - Duration::from_millis(1)] {
            assert_eq!(recovery.poll(t), RecoveryDecision::Wait {
                remaining: first_deadline.duration_since(t),
                attempt: 1,
            });
        }
        let reentry = first_deadline + Duration::from_millis(20);
        assert_eq!(recovery.poll(reentry), RecoveryDecision::RetryNow { attempt: 1 });
        assert_eq!(recovery.poll(reentry), RecoveryDecision::RetryNow { attempt: 1 });
        recovery.on_attempt_started();
        assert_eq!(recovery.poll(reentry), RecoveryDecision::Ready);

        // The retry itself drops before its worker can return a snapshot.
        // Panel::collect maps this real outcome to Failure::Interrupted.
        let second = reentry + Duration::from_millis(30);
        assert_eq!(recovery.record_failure(Failure::Interrupted, second), Some(RECONNECT_BACKOFF_SCHEDULE[1]));
        let second_deadline = second + RECONNECT_BACKOFF_SCHEDULE[1];
        assert_eq!(recovery.poll(second_deadline - Duration::from_millis(1)), RecoveryDecision::Wait {
            remaining: Duration::from_millis(1),
            attempt: 2,
        });
        assert_eq!(recovery.poll(second_deadline), RecoveryDecision::RetryNow { attempt: 2 });
        recovery.on_attempt_started();

        // Only the worker's actual successful result starts a clean episode.
        recovery.on_connected();
        let fresh = second_deadline + Duration::from_secs(1);
        assert_eq!(recovery.record_failure(Failure::Unreachable, fresh), Some(RECONNECT_BACKOFF_SCHEDULE[0]));
        assert_eq!(recovery.poll(fresh + RECONNECT_BACKOFF_SCHEDULE[0]), RecoveryDecision::RetryNow { attempt: 1 });
    }

    #[test]
    fn reconnect_does_not_unquarantine_a_sustained_outage_or_erase_a_siblings_budget() {
        let mut guard = HealthGuard::new();
        let mut recovery = DisconnectRecovery::new();
        let t = Instant::now();
        let affected = "Synthetic RPC plugin";
        let sibling = "Synthetic sibling";
        let unseen = "Synthetic untouched plugin";
        let vote_gap = WINDOW / 10;
        for step in 0..MIN_TIMEOUT_OBSERVATIONS {
            let sample = t + vote_gap * step as u32;
            let outcome = guard.record_rpc_timeout_at(affected, sample);
            assert_eq!(outcome.quarantined, step + 1 >= MIN_TIMEOUT_OBSERVATIONS);
            if step < MAX_CRASHES - 1 {
                assert!(guard.record_crash_at(sibling, sample).can_load());
            }
        }
        let disconnected = t + vote_gap * (MIN_TIMEOUT_OBSERVATIONS as u32 - 1);
        assert!(!guard.can_load(affected));
        assert!(guard.can_load(sibling));
        assert!(guard.can_load(unseen));
        assert_eq!(recovery.record_failure(Failure::Interrupted, disconnected), Some(RECONNECT_BACKOFF_SCHEDULE[0]));
        let retry_at = disconnected + RECONNECT_BACKOFF_SCHEDULE[0];
        assert_eq!(recovery.poll(retry_at), RecoveryDecision::RetryNow { attempt: 1 });
        recovery.on_attempt_started();
        recovery.on_connected();
        assert_eq!(recovery.poll(retry_at), RecoveryDecision::Ready);

        // Loader recovery and a reviewed plugin reload do not grant
        // a quarantined RPC backend a fresh start without explicit retry.
        assert!(!guard.on_plugin_reload(affected));
        assert_eq!(guard.health_at(affected, retry_at).current_quarantine_notice(), Some(RPC_QUARANTINE_NOTICE_KEY));
        assert!(guard.on_user_retry(affected));
        assert!(!guard.on_user_retry(affected));
        assert_eq!(guard.health_at(affected, retry_at).rpc_timeouts_in_window, 0);
        assert_eq!(guard.health_at(affected, retry_at).current_quarantine_notice(), None);

        // Manual retry of the owner must not erase pre-existing faults
        // or transfer its telemetry to a sibling.
        assert_eq!(guard.health_at(sibling, retry_at).crashes_in_window, MAX_CRASHES - 1);
        assert_eq!(guard.health_at(sibling, retry_at).rpc_timeouts_in_window, 0);
        assert!(guard.record_crash_at(sibling, retry_at).quarantined);
        assert!(guard.can_load(affected));
        assert!(guard.can_load(unseen));
    }

    #[test]
    fn transient_rpc_votes_expire_while_the_picker_is_away_even_after_manual_reconnect() {
        let first = Instant::now();
        let millis = Duration::from_millis(1);
        let target = "Synthetic intermittent RPC plugin";
        let sibling = "Synthetic healthy sibling";

        // The same first five spaced observations lead to opposite outcomes
        // at the inclusive window boundary and one millisecond after it.
        for (reentry, should_quarantine) in [(first + WINDOW, true), (first + WINDOW + millis, false)] {
            let mut guard = HealthGuard::new();
            let mut recovery = DisconnectRecovery::new();
            for i in 0..MIN_TIMEOUT_OBSERVATIONS - 1 {
                let at = first + (WINDOW / 10) * i as u32;
                assert!(guard.record_rpc_timeout_at(target, at).can_load());
            }

            let outage = reentry - Duration::from_secs(1);
            assert_eq!(
                recovery.record_failure(Failure::Timeout, outage),
                Some(RECONNECT_BACKOFF_SCHEDULE[0]),
            );
            let retry_at = outage + RECONNECT_BACKOFF_SCHEDULE[0];
            assert_eq!(recovery.poll(retry_at), RecoveryDecision::RetryNow { attempt: 1 });
            recovery.on_attempt_started();
            assert_eq!(
                recovery.record_failure(Failure::Interrupted, retry_at),
                Some(RECONNECT_BACKOFF_SCHEDULE[1]),
            );
            assert_eq!(recovery.attempts(), 2);
            recovery.on_manual_reconnect();
            assert_eq!(recovery.poll(reentry), RecoveryDecision::Ready);
            recovery.on_connected();

            // Repeated re-entry projections are readbacks, not new timeout
            // observations; reconnect does not erase a still-live plugin vote.
            let expected_live = MIN_TIMEOUT_OBSERVATIONS - 1 - usize::from(!should_quarantine);
            for _ in 0..3 {
                let h = guard.health_at(target, reentry);
                assert_eq!(h.rpc_timeouts_in_window, expected_live);
                assert_eq!(h.current_quarantine_notice(), None);
            }
            let h = guard.record_rpc_timeout_at(target, reentry);
            assert_eq!(h.rpc_timeouts_in_window, expected_live + 1);
            let expected_notice = should_quarantine.then_some(RPC_QUARANTINE_NOTICE_KEY);
            assert_eq!(h.current_quarantine_notice(), expected_notice);
            assert_eq!(guard.can_load(target), !should_quarantine);
            assert!(guard.can_load(sibling));

            // Expiry cannot discharge a genuine quarantine, but the expired
            // partial burst must never strand the otherwise loadable plugin.
            let later = reentry + WINDOW + millis;
            let h = guard.health_at(target, later);
            assert_eq!(h.rpc_timeouts_in_window, 0);
            assert_eq!(h.current_quarantine_notice(), expected_notice);
            assert_eq!(guard.can_load(target), !should_quarantine);
        }
    }
}

#[cfg(test)]
mod m49w_health_churn_tests {
    use super::*;

    #[test]
    fn fault_record_cleanup_preserves_quarantine_and_live_sibling_budget_until_owner_retry() {
        let mut guard = HealthGuard::new();
        let start = Instant::now();
        let paused = "paused renderer";
        let sibling = "active renderer";
        for _ in 0..MAX_CRASHES {
            guard.record_crash_at(paused, start);
        }
        // Simulate already-seen plugins that are no longer active when a new
        // plugin fails mid-load. This takes the real insertion/prune branch.
        for id in 0..62 {
            guard.record_crash_at(&format!("expired plugin {id}"), start);
        }
        let admission = start + WINDOW + Duration::from_millis(1);
        for _ in 0..MAX_CRASHES - 1 {
            assert!(guard.record_crash_at(sibling, admission).can_load());
        }
        assert!(guard.record_rpc_timeout_at("new loading plugin", admission).can_load());
        assert!(!guard.plugins.contains_key("expired plugin 0"));
        assert_eq!(guard.health_at(paused, admission).crashes_in_window, 0);
        assert_eq!(
            guard.health_at(paused, admission).current_quarantine_notice(),
            Some(QUARANTINE_NOTICE_KEY),
        );
        assert!(!guard.can_load(paused));
        assert!(guard.can_load(sibling));
        assert!(guard.on_user_retry(paused));
        assert!(guard.can_load(paused));
        // A fresh failure on the retried view does not reuse old events, and
        // retrying it must not forgive the still-live failures of its sibling.
        assert!(guard.record_crash_at(paused, admission).can_load());
        assert!(!guard.record_crash_at(sibling, admission).can_load());
        assert!(guard.can_load("new loading plugin"));
    }
}

#[cfg(test)]
mod m55k_plugin_state_tests {
    use super::*;

    #[test]
    fn rapid_plugin_turnover_uses_exact_current_health_and_keeps_error_recovery_local() {
        let mut guard = HealthGuard::new();
        let mut loader = DisconnectRecovery::new();
        let t = Instant::now();
        let a = "Synthetic plugin";
        let b = "Synthetic plugin extended";
        let a_initial = guard.health_at(a, t);
        let b_initial = guard.health_at(b, t);
        assert!(a_initial.can_load() && b_initial.can_load());

        // Interleave distinct fault kinds while rapidly visiting both pages.
        // The loader can recover independently while the plugin health
        // reasons remain tied to their exact names.
        for step in 0..MIN_TIMEOUT_OBSERVATIONS {
            let now = t + (WINDOW / 10) * step as u32;
            if step < MAX_CRASHES {
                guard.record_crash_at(a, now);
            }
            guard.record_rpc_timeout_at(b, now);
        }
        let now = t + (WINDOW / 10) * (MIN_TIMEOUT_OBSERVATIONS as u32 - 1);
        let a_error = guard.health_at(a, now);
        let b_error = guard.health_at(b, now);
        assert_eq!(a_error.current_quarantine_notice(), Some(QUARANTINE_NOTICE_KEY));
        assert_eq!(b_error.current_quarantine_notice(), Some(RPC_QUARANTINE_NOTICE_KEY));
        assert!(!a_error.can_load() && !b_error.can_load());
        assert!(a_initial.can_load() && b_initial.can_load()); // old observations are not current grants

        assert_eq!(loader.record_failure(Failure::Interrupted, now), Some(RECONNECT_BACKOFF_SCHEDULE[0]));
        let connected = now + RECONNECT_BACKOFF_SCHEDULE[0];
        assert_eq!(loader.poll(connected), RecoveryDecision::RetryNow { attempt: 1 });
        loader.on_attempt_started();
        loader.on_connected();
        assert_eq!(loader.poll(connected), RecoveryDecision::Ready);
        for name in [b, a, b, a] {
            let health = guard.health_at(name, connected);
            assert_eq!(health.current_quarantine_notice(), if name == a {
                Some(QUARANTINE_NOTICE_KEY)
            } else { Some(RPC_QUARANTINE_NOTICE_KEY) });
            assert!(!health.can_load());
        }
        // Even a reviewed lifecycle receipt for B cannot establish RPC
        // recovery. Retrying A explicitly must not clear its prefix sibling.
        assert!(!guard.on_plugin_reload(b));
        assert!(guard.on_user_retry(a));
        assert!(!guard.on_user_retry(a));
        assert!(guard.health_at(a, connected).can_load());
        assert_eq!(guard.health_at(b, connected), b_error);
        assert_eq!(guard.quarantine_notice(b), Some(RPC_QUARANTINE_NOTICE_KEY));

        // A fresh failure episode for the recovered A can now independently
        // reach quarantine; a delayed page repaint of B's old snapshot is
        // merely history. Only B's explicit review grants its own fresh start.
        for _ in 0..MAX_CRASHES {
            guard.record_crash_at(a, connected);
        }
        assert!(guard.on_user_retry(b));
        assert!(!guard.on_user_retry(b));
        assert!(guard.health_at(b, connected).can_load());
        assert_eq!(guard.health_at(a, connected).current_quarantine_notice(), Some(QUARANTINE_NOTICE_KEY));
        assert_eq!(b_error.current_quarantine_notice(), Some(RPC_QUARANTINE_NOTICE_KEY));
        assert!(guard.on_plugin_reload(a));
        assert!(guard.health_at(a, connected).can_load());
        assert!(guard.health_at(b, connected).can_load());
    }
}
