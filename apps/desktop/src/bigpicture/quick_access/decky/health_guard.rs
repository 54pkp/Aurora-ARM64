//! Per-plugin fault isolation guard (`D04`) for Decky plugin WebKit/renderer
//! crashes and backend RPC timeouts.
//!
//! Tracks crash and RPC timeout timestamps per plugin inside a sliding window
//! (`WINDOW_SECS = 120`). Once a plugin reaches `MAX_CRASHES = 3` crashes
//! within the window, it is quarantined with an actionable zh-CN notice while
//! all other Decky plugins remain unaffected. Quarantine persists until
//! explicitly cleared via manual user retry or plugin reload.

#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// Maximum number of WebKit/renderer crashes allowed within [`WINDOW_SECS`]
/// before a plugin is quarantined.
pub(crate) const MAX_CRASHES: usize = 3;

/// Sliding window length in seconds for tracking plugin crashes and RPC timeouts.
pub(crate) const WINDOW_SECS: u64 = 120;

/// Sliding window duration corresponding to [`WINDOW_SECS`].
pub(crate) const WINDOW: Duration = Duration::from_secs(WINDOW_SECS);

/// Actionable zh-CN notice displayed when a crash-looping plugin is quarantined.
pub(crate) const QUARANTINE_NOTICE_ZH: &str =
    "该插件连续异常退出，已暂时暂停加载以保护掌机界面，可手动重试";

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
    /// Actionable zh-CN notice when quarantined.
    pub notice: Option<&'static str>,
}

impl PluginHealth {
    /// Returns `true` when the plugin is allowed to load or open.
    pub(crate) const fn can_load(self) -> bool {
        !self.quarantined
    }
}

#[derive(Debug, Default)]
struct PluginRecord {
    crashes: VecDeque<Instant>,
    rpc_timeouts: VecDeque<Instant>,
    quarantined_at: Option<Instant>,
}

impl PluginRecord {
    fn prune(&mut self, now: Instant, window: Duration) {
        self.crashes
            .retain(|&ts| now.saturating_duration_since(ts) <= window);
        self.rpc_timeouts
            .retain(|&ts| now.saturating_duration_since(ts) <= window);
    }

    fn snapshot(&self) -> PluginHealth {
        let quarantined = self.quarantined_at.is_some();
        PluginHealth {
            crashes_in_window: self.crashes.len(),
            rpc_timeouts_in_window: self.rpc_timeouts.len(),
            quarantined,
            notice: quarantined.then_some(QUARANTINE_NOTICE_ZH),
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
        let entry = self.plugins.entry(plugin.to_owned()).or_default();
        entry.prune(now, self.window);
        match kind {
            FaultKind::RendererCrash => {
                entry.crashes.push_back(now);
                if entry.crashes.len() >= self.max_crashes && entry.quarantined_at.is_none() {
                    entry.quarantined_at = Some(now);
                }
            }
            FaultKind::RpcTimeout => {
                entry.rpc_timeouts.push_back(now);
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

    /// Returns the actionable zh-CN notice if `plugin` is quarantined.
    pub(crate) fn quarantine_notice(&self, plugin: &str) -> Option<&'static str> {
        self.is_quarantined(plugin).then_some(QUARANTINE_NOTICE_ZH)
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
    pub(crate) fn crash_count_at(&mut self, plugin: &str, now: Instant) -> usize {
        self.health_at(plugin, now).crashes_in_window
    }

    /// Returns the number of RPC timeouts for `plugin` within the sliding window at `now`.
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

    /// Manually unquarantines `plugin` and clears its fault window.
    ///
    /// Returns `true` if `plugin` was quarantined prior to unquarantine.
    pub(crate) fn unquarantine(&mut self, plugin: &str) -> bool {
        self.reset_plugin(plugin)
    }

    /// Clears quarantine and fault history when the user triggers a manual retry.
    ///
    /// Returns `true` if `plugin` was quarantined prior to retry.
    pub(crate) fn on_user_retry(&mut self, plugin: &str) -> bool {
        self.reset_plugin(plugin)
    }

    /// Clears quarantine and fault history when `plugin` is reloaded.
    ///
    /// Returns `true` if `plugin` was quarantined prior to reload.
    pub(crate) fn on_plugin_reload(&mut self, plugin: &str) -> bool {
        self.reset_plugin(plugin)
    }

    /// Clears all tracked plugin health state and quarantines.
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
        assert_eq!(h3.notice, Some(QUARANTINE_NOTICE_ZH));
        assert_eq!(
            guard.quarantine_notice("Crashy"),
            Some("该插件连续异常退出，已暂时暂停加载以保护掌机界面，可手动重试")
        );
        assert!(guard.is_quarantined("Crashy"));
        assert!(!guard.can_load("Crashy"));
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
        assert_eq!(h4.notice, Some(QUARANTINE_NOTICE_ZH));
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
        assert_eq!(later.notice, Some(QUARANTINE_NOTICE_ZH));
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
}
