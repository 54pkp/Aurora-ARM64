//! Startup critical-path profiler and non-blocking deferred init scheduler.
//!
//! Keeps Big Picture's cold boot under the 150ms first-frame budget by gating
//! work into three phases:
//! - `Phase0FirstFrame`: minimal local state needed before first paint.
//! - `Phase1Interactive`: non-blocking system/input hooks released on frame 1.
//! - `Phase2Background`: network, Decky, and disk maintenance staggered with
//!   configurable millisecond offsets to prevent a cold-boot stampede.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fmt;

/// Default target budget for rendering the first interactive Home frame.
pub(crate) const DEFAULT_FIRST_FRAME_BUDGET_MS: u64 = 150;

/// Ordered startup phases enforced by [`StartupScheduler`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum StartupPhase {
    /// Minimal local state required before the first Home frame can paint.
    Phase0FirstFrame = 0,
    /// Non-blocking interactive services released immediately on frame 1.
    Phase1Interactive = 1,
    /// Deferred background work staggered after first paint.
    Phase2Background = 2,
}

impl StartupPhase {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Phase0FirstFrame => "phase0-first-frame",
            Self::Phase1Interactive => "phase1-interactive",
            Self::Phase2Background => "phase2-background",
        }
    }
}

/// Every tracked initialization task during Aurora Big Picture startup.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum StartupTaskId {
    LoadLocalConfigAndSkin,
    LoadCachedLibraryIndex,
    ConnectInputPlumber,
    ConnectSwayIpc,
    ProbeAudioAndBacklight,
    RunClockRecoveryCheck,
    ConnectSteamSession,
    ProbeDeckyLoader,
    HydrateWishlistAndStore,
    PruneStaleImageCache,
}

impl StartupTaskId {
    /// Canonical list of all startup tasks in phase and dispatch order.
    pub(crate) const ALL: [Self; 10] = [
        Self::LoadLocalConfigAndSkin,
        Self::LoadCachedLibraryIndex,
        Self::ConnectInputPlumber,
        Self::ConnectSwayIpc,
        Self::ProbeAudioAndBacklight,
        Self::RunClockRecoveryCheck,
        Self::ConnectSteamSession,
        Self::ProbeDeckyLoader,
        Self::HydrateWishlistAndStore,
        Self::PruneStaleImageCache,
    ];

    /// The startup phase to which this task belongs.
    pub(crate) const fn phase(self) -> StartupPhase {
        match self {
            Self::LoadLocalConfigAndSkin | Self::LoadCachedLibraryIndex => {
                StartupPhase::Phase0FirstFrame
            }
            Self::ConnectInputPlumber
            | Self::ConnectSwayIpc
            | Self::ProbeAudioAndBacklight
            | Self::RunClockRecoveryCheck => StartupPhase::Phase1Interactive,
            Self::ConnectSteamSession
            | Self::ProbeDeckyLoader
            | Self::HydrateWishlistAndStore
            | Self::PruneStaleImageCache => StartupPhase::Phase2Background,
        }
    }

    /// Default post-first-paint stagger offset in milliseconds.
    ///
    /// Phase 0 and Phase 1 tasks always have an offset of `0`. Phase 2 tasks
    /// are staggered so network, Decky, and disk maintenance never collide.
    pub(crate) const fn default_stagger_offset_ms(self) -> u64 {
        match self {
            Self::LoadLocalConfigAndSkin
            | Self::LoadCachedLibraryIndex
            | Self::ConnectInputPlumber
            | Self::ConnectSwayIpc
            | Self::ProbeAudioAndBacklight
            | Self::RunClockRecoveryCheck => 0,
            Self::ConnectSteamSession => 250,
            Self::ProbeDeckyLoader => 600,
            Self::HydrateWishlistAndStore => 1_200,
            Self::PruneStaleImageCache => 2_500,
        }
    }

    /// Default timeout in milliseconds before a running task is marked timed out.
    pub(crate) const fn default_timeout_ms(self) -> u64 {
        match self {
            Self::LoadLocalConfigAndSkin => 100,
            Self::LoadCachedLibraryIndex => 120,
            Self::ConnectInputPlumber => 1_500,
            Self::ConnectSwayIpc => 1_500,
            Self::ProbeAudioAndBacklight => 1_000,
            Self::RunClockRecoveryCheck => 1_000,
            Self::ConnectSteamSession => 10_000,
            Self::ProbeDeckyLoader => 5_000,
            Self::HydrateWishlistAndStore => 15_000,
            Self::PruneStaleImageCache => 30_000,
        }
    }

    /// Stable diagnostic name for telemetry and startup reports.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::LoadLocalConfigAndSkin => "load_local_config_and_skin",
            Self::LoadCachedLibraryIndex => "load_cached_library_index",
            Self::ConnectInputPlumber => "connect_input_plumber",
            Self::ConnectSwayIpc => "connect_sway_ipc",
            Self::ProbeAudioAndBacklight => "probe_audio_and_backlight",
            Self::RunClockRecoveryCheck => "run_clock_recovery_check",
            Self::ConnectSteamSession => "connect_steam_session",
            Self::ProbeDeckyLoader => "probe_decky_loader",
            Self::HydrateWishlistAndStore => "hydrate_wishlist_and_store",
            Self::PruneStaleImageCache => "prune_stale_image_cache",
        }
    }
}

/// Lifecycle state of an individual startup task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StartupTaskStatus {
    Pending,
    Running,
    Succeeded,
    Failed(String),
    TimedOut,
}

impl StartupTaskStatus {
    pub(crate) fn is_terminal(&self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed(_) | Self::TimedOut)
    }

    pub(crate) fn is_failed(&self) -> bool {
        matches!(self, Self::Failed(_) | Self::TimedOut)
    }
}

/// Per-task execution and timing record tracked by [`StartupScheduler`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StartupTaskRecord {
    pub(crate) id: StartupTaskId,
    pub(crate) phase: StartupPhase,
    pub(crate) stagger_offset_ms: u64,
    pub(crate) timeout_ms: u64,
    pub(crate) status: StartupTaskStatus,
    /// Start timestamp in milliseconds relative to scheduler boot.
    pub(crate) started_at_ms: Option<u64>,
    /// Completion/failure/timeout timestamp in milliseconds relative to boot.
    pub(crate) finished_at_ms: Option<u64>,
    /// Recorded task duration in milliseconds once terminal.
    pub(crate) elapsed_ms: Option<u64>,
}

impl StartupTaskRecord {
    /// Returns the final elapsed duration if finished, or in-flight elapsed
    /// duration at `rel_now_ms` if currently running.
    pub(crate) fn elapsed_at(&self, rel_now_ms: u64) -> Option<u64> {
        if let Some(elapsed) = self.elapsed_ms {
            return Some(elapsed);
        }
        if matches!(self.status, StartupTaskStatus::Running) {
            return self
                .started_at_ms
                .map(|started| rel_now_ms.saturating_sub(started));
        }
        None
    }
}

/// Configuration for [`StartupScheduler`] budgets, stagger offsets, and timeouts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StartupSchedulerConfig {
    pub(crate) first_frame_budget_ms: u64,
    pub(crate) phase2_offsets_ms: BTreeMap<StartupTaskId, u64>,
    pub(crate) task_timeouts_ms: BTreeMap<StartupTaskId, u64>,
}

impl Default for StartupSchedulerConfig {
    fn default() -> Self {
        let mut phase2_offsets_ms = BTreeMap::new();
        let mut task_timeouts_ms = BTreeMap::new();
        for id in StartupTaskId::ALL {
            if id.phase() == StartupPhase::Phase2Background {
                phase2_offsets_ms.insert(id, id.default_stagger_offset_ms());
            }
            task_timeouts_ms.insert(id, id.default_timeout_ms());
        }
        Self {
            first_frame_budget_ms: DEFAULT_FIRST_FRAME_BUDGET_MS,
            phase2_offsets_ms,
            task_timeouts_ms,
        }
    }
}

impl StartupSchedulerConfig {
    /// Overrides the first-frame performance budget in milliseconds.
    pub(crate) fn with_first_frame_budget_ms(mut self, budget_ms: u64) -> Self {
        self.first_frame_budget_ms = budget_ms;
        self
    }

    /// Overrides the post-first-paint stagger offset for a `Phase2Background` task.
    ///
    /// Non-Phase-2 tasks ignore stagger overrides so Phase 0 and Phase 1 gating
    /// invariants cannot be weakened.
    pub(crate) fn with_phase2_offset(mut self, id: StartupTaskId, offset_ms: u64) -> Self {
        if id.phase() == StartupPhase::Phase2Background {
            self.phase2_offsets_ms.insert(id, offset_ms);
        }
        self
    }

    /// Overrides the non-blocking timeout threshold for a specific task.
    pub(crate) fn with_timeout(mut self, id: StartupTaskId, timeout_ms: u64) -> Self {
        self.task_timeouts_ms.insert(id, timeout_ms);
        self
    }
}

/// Summary of a task that failed or timed out during startup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FailedTaskSummary {
    pub(crate) id: StartupTaskId,
    pub(crate) phase: StartupPhase,
    pub(crate) elapsed_ms: Option<u64>,
    pub(crate) reason: String,
}

/// Concise diagnostic report for real-device startup performance verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StartupTimingReport {
    pub(crate) time_to_first_frame_ms: Option<u64>,
    pub(crate) time_to_interactive_ms: Option<u64>,
    pub(crate) slowest_task: Option<(StartupTaskId, u64)>,
    pub(crate) failed_tasks: Vec<FailedTaskSummary>,
    pub(crate) first_frame_budget_ms: u64,
    pub(crate) met_first_frame_budget: bool,
    pub(crate) completed_tasks: usize,
    pub(crate) total_tasks: usize,
}

impl StartupTimingReport {
    /// Formats a concise single-line diagnostic summary for logs/telemetry.
    pub(crate) fn format_summary(&self) -> String {
        let ttff = match self.time_to_first_frame_ms {
            Some(ms) => format!("{ms}ms"),
            None => "pending".to_owned(),
        };
        let tti = match self.time_to_interactive_ms {
            Some(ms) => format!("{ms}ms"),
            None => "pending".to_owned(),
        };
        let slowest = match self.slowest_task {
            Some((id, ms)) => format!("{}({ms}ms)", id.name()),
            None => "none".to_owned(),
        };
        let budget_state = if self.time_to_first_frame_ms.is_none() {
            "pending"
        } else if self.met_first_frame_budget {
            "pass"
        } else {
            "over-budget"
        };
        format!(
            "startup: ttff={ttff} (budget<{}ms:{budget_state}), tti={tti}, slowest={slowest}, done={}/{}, failed={}",
            self.first_frame_budget_ms,
            self.completed_tasks,
            self.total_tasks,
            self.failed_tasks.len(),
        )
    }
}

impl fmt::Display for StartupTimingReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format_summary())
    }
}

/// Non-blocking startup critical-path scheduler and profiler.
///
/// All timestamps are expressed in monotonic milliseconds. Callers can either
/// pass elapsed milliseconds since startup (using [`StartupScheduler::new`]) or
/// raw monotonic clock milliseconds (using [`StartupScheduler::new_at`]).
#[derive(Clone, Debug)]
pub(crate) struct StartupScheduler {
    boot_ms: u64,
    config: StartupSchedulerConfig,
    tasks: BTreeMap<StartupTaskId, StartupTaskRecord>,
    first_frame_painted_at_ms: Option<u64>,
    interactive_ready_at_ms: Option<u64>,
}

impl Default for StartupScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl StartupScheduler {
    /// Creates a scheduler anchored at `boot_ms = 0` with default configuration.
    pub(crate) fn new() -> Self {
        Self::new_at(0, StartupSchedulerConfig::default())
    }

    /// Creates a scheduler anchored at `boot_ms = 0` with custom configuration.
    pub(crate) fn with_config(config: StartupSchedulerConfig) -> Self {
        Self::new_at(0, config)
    }

    /// Creates a scheduler anchored at an arbitrary monotonic `boot_ms`.
    pub(crate) fn new_at(boot_ms: u64, config: StartupSchedulerConfig) -> Self {
        let mut tasks = BTreeMap::new();
        for id in StartupTaskId::ALL {
            let phase = id.phase();
            let stagger_offset_ms = if phase == StartupPhase::Phase2Background {
                config
                    .phase2_offsets_ms
                    .get(&id)
                    .copied()
                    .unwrap_or_else(|| id.default_stagger_offset_ms())
            } else {
                0
            };
            let timeout_ms = config
                .task_timeouts_ms
                .get(&id)
                .copied()
                .unwrap_or_else(|| id.default_timeout_ms());
            tasks.insert(
                id,
                StartupTaskRecord {
                    id,
                    phase,
                    stagger_offset_ms,
                    timeout_ms,
                    status: StartupTaskStatus::Pending,
                    started_at_ms: None,
                    finished_at_ms: None,
                    elapsed_ms: None,
                },
            );
        }
        Self {
            boot_ms,
            config,
            tasks,
            first_frame_painted_at_ms: None,
            interactive_ready_at_ms: None,
        }
    }

    fn relative_ms(&self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.boot_ms)
    }

    /// Returns `true` once every `Phase0FirstFrame` task has reached a terminal
    /// state (succeeded, failed, or timed out).
    ///
    /// Failed or timed-out Phase 0 tasks never deadlock first paint so the UI
    /// can render a fallback Home state immediately.
    pub(crate) fn is_first_frame_ready(&self) -> bool {
        self.tasks
            .values()
            .filter(|rec| rec.phase == StartupPhase::Phase0FirstFrame)
            .all(|rec| rec.status.is_terminal())
    }

    /// Returns `true` once the first Home frame has been painted.
    pub(crate) fn is_first_frame_painted(&self) -> bool {
        self.first_frame_painted_at_ms.is_some()
    }

    /// Returns `true` once first paint has occurred and all `Phase1Interactive`
    /// tasks have reached a terminal state.
    pub(crate) fn is_interactive_ready(&self) -> bool {
        self.first_frame_painted_at_ms.is_some()
            && self
                .tasks
                .values()
                .filter(|rec| rec.phase == StartupPhase::Phase1Interactive)
                .all(|rec| rec.status.is_terminal())
    }

    /// Returns `true` when every tracked startup task has reached a terminal state.
    pub(crate) fn is_all_done(&self) -> bool {
        self.tasks.values().all(|rec| rec.status.is_terminal())
    }

    /// Records that the first Home frame has been painted at `now_ms`.
    ///
    /// Returns `false` if Phase 0 tasks are not yet ready or if the first frame
    /// was already recorded. Once painted, frame 1 will release
    /// `Phase1Interactive` tasks and begin the `Phase2Background` stagger clock.
    pub(crate) fn mark_first_frame_painted(&mut self, now_ms: u64) -> bool {
        if self.first_frame_painted_at_ms.is_some() || !self.is_first_frame_ready() {
            return false;
        }
        let rel_now = self.relative_ms(now_ms);
        self.first_frame_painted_at_ms = Some(rel_now);
        self.update_interactive_milestone(rel_now);
        true
    }

    /// Expires any running tasks whose elapsed time has reached their timeout.
    ///
    /// Returns the IDs of tasks that transitioned to [`StartupTaskStatus::TimedOut`]
    /// during this call.
    pub(crate) fn expire_timed_out_tasks(&mut self, now_ms: u64) -> Vec<StartupTaskId> {
        let rel_now = self.relative_ms(now_ms);
        let mut expired = Vec::new();
        for rec in self.tasks.values_mut() {
            if !matches!(rec.status, StartupTaskStatus::Running) {
                continue;
            }
            if let Some(started_at) = rec.started_at_ms {
                let elapsed = rel_now.saturating_sub(started_at);
                if elapsed >= rec.timeout_ms {
                    rec.status = StartupTaskStatus::TimedOut;
                    rec.finished_at_ms = Some(rel_now);
                    rec.elapsed_ms = Some(elapsed);
                    expired.push(rec.id);
                }
            }
        }
        if !expired.is_empty() {
            self.update_interactive_milestone(rel_now);
        }
        expired
    }

    /// Advances the scheduler at `now_ms`, expiring timed-out tasks and
    /// returning the tasks that should be dispatched now.
    ///
    /// Gating rules:
    /// - Before first paint: ONLY `Phase0FirstFrame` tasks are released.
    /// - After first paint (frame 1+): `Phase1Interactive` tasks are released
    ///   immediately without blocking, and `Phase2Background` tasks are
    ///   released once `first_frame_painted_at_ms + stagger_offset_ms` has
    ///   elapsed.
    pub(crate) fn poll_due_tasks(&mut self, now_ms: u64) -> Vec<StartupTaskId> {
        let _ = self.expire_timed_out_tasks(now_ms);
        let rel_now = self.relative_ms(now_ms);
        let painted_at = self.first_frame_painted_at_ms;
        let mut due = Vec::new();

        for rec in self.tasks.values_mut() {
            if !matches!(rec.status, StartupTaskStatus::Pending) {
                continue;
            }
            let can_release = match rec.phase {
                StartupPhase::Phase0FirstFrame => true,
                StartupPhase::Phase1Interactive => painted_at.is_some(),
                StartupPhase::Phase2Background => match painted_at {
                    Some(painted_ms) => {
                        rel_now >= painted_ms.saturating_add(rec.stagger_offset_ms)
                    }
                    None => false,
                },
            };
            if can_release {
                rec.status = StartupTaskStatus::Running;
                rec.started_at_ms = Some(rel_now);
                due.push(rec.id);
            }
        }

        due
    }

    /// Marks a currently running task as succeeded at `now_ms`.
    ///
    /// Returns `false` if the task is not currently `Running` (for example,
    /// if it was never dispatched or already timed out/failed).
    pub(crate) fn complete_task(&mut self, id: StartupTaskId, now_ms: u64) -> bool {
        let rel_now = self.relative_ms(now_ms);
        let updated = if let Some(rec) = self.tasks.get_mut(&id) {
            if matches!(rec.status, StartupTaskStatus::Running) {
                let elapsed = rec
                    .started_at_ms
                    .map(|started| rel_now.saturating_sub(started))
                    .unwrap_or(0);
                rec.status = StartupTaskStatus::Succeeded;
                rec.finished_at_ms = Some(rel_now);
                rec.elapsed_ms = Some(elapsed);
                true
            } else {
                false
            }
        } else {
            false
        };
        if updated {
            self.update_interactive_milestone(rel_now);
        }
        updated
    }

    /// Marks a currently running task as failed at `now_ms` without blocking
    /// the UI thread or preventing later phases from running.
    ///
    /// Returns `false` if the task is not currently `Running`.
    pub(crate) fn fail_task(
        &mut self,
        id: StartupTaskId,
        now_ms: u64,
        error: impl Into<String>,
    ) -> bool {
        let rel_now = self.relative_ms(now_ms);
        let updated = if let Some(rec) = self.tasks.get_mut(&id) {
            if matches!(rec.status, StartupTaskStatus::Running) {
                let elapsed = rec
                    .started_at_ms
                    .map(|started| rel_now.saturating_sub(started))
                    .unwrap_or(0);
                rec.status = StartupTaskStatus::Failed(error.into());
                rec.finished_at_ms = Some(rel_now);
                rec.elapsed_ms = Some(elapsed);
                true
            } else {
                false
            }
        } else {
            false
        };
        if updated {
            self.update_interactive_milestone(rel_now);
        }
        updated
    }

    /// Returns the milliseconds remaining until the next staggered
    /// `Phase2Background` task becomes due, or `None` if first paint has not
    /// happened yet or no pending background tasks remain.
    pub(crate) fn next_background_wakeup_ms(&self, now_ms: u64) -> Option<u64> {
        let painted_ms = self.first_frame_painted_at_ms?;
        let rel_now = self.relative_ms(now_ms);
        self.tasks
            .values()
            .filter(|rec| {
                rec.phase == StartupPhase::Phase2Background
                    && matches!(rec.status, StartupTaskStatus::Pending)
            })
            .map(|rec| {
                painted_ms
                    .saturating_add(rec.stagger_offset_ms)
                    .saturating_sub(rel_now)
            })
            .min()
    }

    /// Looks up the current record for a specific task.
    pub(crate) fn task(&self, id: StartupTaskId) -> Option<&StartupTaskRecord> {
        self.tasks.get(&id)
    }

    /// Returns all task records belonging to `phase` in canonical order.
    pub(crate) fn tasks_in_phase(&self, phase: StartupPhase) -> Vec<&StartupTaskRecord> {
        self.tasks
            .values()
            .filter(|rec| rec.phase == phase)
            .collect()
    }

    /// Builds a concise diagnostic timing report from the current state.
    pub(crate) fn report(&self) -> StartupTimingReport {
        let mut slowest_task: Option<(StartupTaskId, u64)> = None;
        let mut failed_tasks = Vec::new();
        let mut completed_tasks = 0usize;

        for rec in self.tasks.values() {
            if rec.status.is_terminal() {
                completed_tasks += 1;
            }
            if let Some(elapsed) = rec.elapsed_ms {
                match slowest_task {
                    Some((_, best)) if elapsed <= best => {}
                    _ => slowest_task = Some((rec.id, elapsed)),
                }
            }
            match &rec.status {
                StartupTaskStatus::Failed(reason) => {
                    failed_tasks.push(FailedTaskSummary {
                        id: rec.id,
                        phase: rec.phase,
                        elapsed_ms: rec.elapsed_ms,
                        reason: reason.clone(),
                    });
                }
                StartupTaskStatus::TimedOut => {
                    let elapsed = rec.elapsed_ms.unwrap_or(rec.timeout_ms);
                    failed_tasks.push(FailedTaskSummary {
                        id: rec.id,
                        phase: rec.phase,
                        elapsed_ms: rec.elapsed_ms,
                        reason: format!(
                            "timed out after {elapsed}ms (limit {}ms)",
                            rec.timeout_ms
                        ),
                    });
                }
                StartupTaskStatus::Pending
                | StartupTaskStatus::Running
                | StartupTaskStatus::Succeeded => {}
            }
        }

        let met_first_frame_budget = self
            .first_frame_painted_at_ms
            .is_some_and(|ms| ms < self.config.first_frame_budget_ms);

        StartupTimingReport {
            time_to_first_frame_ms: self.first_frame_painted_at_ms,
            time_to_interactive_ms: self.interactive_ready_at_ms,
            slowest_task,
            failed_tasks,
            first_frame_budget_ms: self.config.first_frame_budget_ms,
            met_first_frame_budget,
            completed_tasks,
            total_tasks: self.tasks.len(),
        }
    }

    fn update_interactive_milestone(&mut self, rel_now: u64) {
        if self.interactive_ready_at_ms.is_none() && self.is_interactive_ready() {
            let latest_phase1_ms = self
                .tasks
                .values()
                .filter(|rec| rec.phase == StartupPhase::Phase1Interactive)
                .filter_map(|rec| rec.finished_at_ms)
                .max()
                .unwrap_or(0);
            let milestone_ms = self
                .first_frame_painted_at_ms
                .unwrap_or(0)
                .max(latest_phase1_ms)
                .max(rel_now);
            self.interactive_ready_at_ms = Some(milestone_ms);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase0_gates_all_other_phases_until_first_paint() {
        let mut sched = StartupScheduler::new();

        // First poll releases ONLY Phase 0 tasks.
        let due0 = sched.poll_due_tasks(0);
        assert_eq!(
            due0,
            vec![
                StartupTaskId::LoadLocalConfigAndSkin,
                StartupTaskId::LoadCachedLibraryIndex,
            ]
        );
        assert!(!sched.is_first_frame_ready());
        assert!(!sched.mark_first_frame_painted(10));

        // Even after one Phase 0 task finishes, first frame is not ready yet.
        assert!(sched.complete_task(StartupTaskId::LoadLocalConfigAndSkin, 18));
        assert!(!sched.is_first_frame_ready());
        assert!(sched.poll_due_tasks(20).is_empty());
        assert!(!sched.mark_first_frame_painted(20));

        // Once all Phase 0 tasks finish, first frame is ready, but Phase 1/2
        // still wait until mark_first_frame_painted() is called.
        assert!(sched.complete_task(StartupTaskId::LoadCachedLibraryIndex, 42));
        assert!(sched.is_first_frame_ready());
        assert!(sched.poll_due_tasks(500).is_empty());

        // First paint succeeds and unlocks Phase 1 on frame 1 (non-blocking).
        assert!(sched.mark_first_frame_painted(48));
        assert!(!sched.mark_first_frame_painted(60)); // idempotent
        assert!(sched.is_first_frame_painted());

        let due1 = sched.poll_due_tasks(50);
        assert_eq!(
            due1,
            vec![
                StartupTaskId::ConnectInputPlumber,
                StartupTaskId::ConnectSwayIpc,
                StartupTaskId::ProbeAudioAndBacklight,
                StartupTaskId::RunClockRecoveryCheck,
            ]
        );
    }

    #[test]
    fn phase2_tasks_stagger_relative_to_first_paint_without_stampede() {
        let config = StartupSchedulerConfig::default()
            .with_phase2_offset(StartupTaskId::ConnectSteamSession, 200)
            .with_phase2_offset(StartupTaskId::ProbeDeckyLoader, 500)
            .with_phase2_offset(StartupTaskId::HydrateWishlistAndStore, 900)
            .with_phase2_offset(StartupTaskId::PruneStaleImageCache, 1_500);
        let mut sched = StartupScheduler::with_config(config);

        // Complete Phase 0 and paint first frame at t = 60ms.
        let _ = sched.poll_due_tasks(0);
        assert!(sched.complete_task(StartupTaskId::LoadLocalConfigAndSkin, 20));
        assert!(sched.complete_task(StartupTaskId::LoadCachedLibraryIndex, 55));
        assert!(sched.mark_first_frame_painted(60));

        // Frame 1 at t = 62ms releases Phase 1 only; next Phase 2 due at 60 + 200 = 260ms.
        let _ = sched.poll_due_tasks(62);
        assert_eq!(sched.next_background_wakeup_ms(62), Some(198));

        // Just before first Phase 2 offset (t = 259ms): nothing released.
        assert!(sched.poll_due_tasks(259).is_empty());

        // At t = 260ms: only ConnectSteamSession is released.
        assert_eq!(
            sched.poll_due_tasks(260),
            vec![StartupTaskId::ConnectSteamSession]
        );
        assert_eq!(sched.next_background_wakeup_ms(260), Some(300));

        // At t = 560ms (60 + 500): only ProbeDeckyLoader is released.
        assert_eq!(
            sched.poll_due_tasks(560),
            vec![StartupTaskId::ProbeDeckyLoader]
        );

        // At t = 960ms (60 + 900): only HydrateWishlistAndStore is released.
        assert_eq!(
            sched.poll_due_tasks(960),
            vec![StartupTaskId::HydrateWishlistAndStore]
        );

        // At t = 1560ms (60 + 1500): PruneStaleImageCache is released.
        assert_eq!(
            sched.poll_due_tasks(1_560),
            vec![StartupTaskId::PruneStaleImageCache]
        );
        assert_eq!(sched.next_background_wakeup_ms(1_560), None);
    }

    #[test]
    fn failed_and_timed_out_tasks_never_block_ui_or_later_phases() {
        let config = StartupSchedulerConfig::default()
            .with_timeout(StartupTaskId::ProbeDeckyLoader, 300)
            .with_phase2_offset(StartupTaskId::ProbeDeckyLoader, 100);
        let mut sched = StartupScheduler::with_config(config);

        let _ = sched.poll_due_tasks(0);
        assert!(sched.complete_task(StartupTaskId::LoadLocalConfigAndSkin, 15));
        // Corrupted cache fails Phase 0 task, but first frame must still proceed.
        assert!(sched.fail_task(
            StartupTaskId::LoadCachedLibraryIndex,
            25,
            "corrupt library cache"
        ));
        assert!(sched.is_first_frame_ready());
        assert!(sched.mark_first_frame_painted(30));

        // Frame 1: one Phase 1 task fails, others succeed; interactive still finishes.
        let _ = sched.poll_due_tasks(32);
        assert!(sched.complete_task(StartupTaskId::ConnectInputPlumber, 45));
        assert!(sched.fail_task(
            StartupTaskId::ConnectSwayIpc,
            50,
            "sway socket absent"
        ));
        assert!(sched.complete_task(StartupTaskId::ProbeAudioAndBacklight, 55));
        assert!(sched.complete_task(StartupTaskId::RunClockRecoveryCheck, 60));
        assert!(sched.is_interactive_ready());

        // Phase 2: ProbeDeckyLoader starts at t = 130ms and hangs past its 300ms timeout.
        assert_eq!(
            sched.poll_due_tasks(130),
            vec![StartupTaskId::ProbeDeckyLoader]
        );
        let expired = sched.expire_timed_out_tasks(430);
        assert_eq!(expired, vec![StartupTaskId::ProbeDeckyLoader]);

        // Late completion after timeout is ignored so report stays truthful.
        assert!(!sched.complete_task(StartupTaskId::ProbeDeckyLoader, 500));

        let report = sched.report();
        assert_eq!(report.time_to_first_frame_ms, Some(30));
        assert_eq!(report.time_to_interactive_ms, Some(60));
        assert!(report.met_first_frame_budget);
        assert_eq!(report.failed_tasks.len(), 3);
        assert_eq!(
            report.failed_tasks[0].id,
            StartupTaskId::LoadCachedLibraryIndex
        );
        assert_eq!(report.failed_tasks[0].reason, "corrupt library cache");
        assert_eq!(report.failed_tasks[1].id, StartupTaskId::ConnectSwayIpc);
        assert_eq!(report.failed_tasks[1].reason, "sway socket absent");
        assert_eq!(report.failed_tasks[2].id, StartupTaskId::ProbeDeckyLoader);
        assert!(report.failed_tasks[2].reason.contains("timed out"));
    }

    #[test]
    fn timing_report_accuracy_and_budget_evaluation() {
        // Non-zero monotonic boot clock (t0 = 10_000ms).
        let mut sched = StartupScheduler::new_at(10_000, StartupSchedulerConfig::default());

        let _ = sched.poll_due_tasks(10_000);
        assert!(sched.complete_task(StartupTaskId::LoadLocalConfigAndSkin, 10_022));
        assert!(sched.complete_task(StartupTaskId::LoadCachedLibraryIndex, 10_088));
        assert!(sched.mark_first_frame_painted(10_095));

        let _ = sched.poll_due_tasks(10_100);
        assert!(sched.complete_task(StartupTaskId::ConnectInputPlumber, 10_130));
        assert!(sched.complete_task(StartupTaskId::ConnectSwayIpc, 10_120));
        assert!(sched.complete_task(StartupTaskId::ProbeAudioAndBacklight, 10_145));
        assert!(sched.complete_task(StartupTaskId::RunClockRecoveryCheck, 10_115));

        // Release and finish all Phase 2 tasks.
        let _ = sched.poll_due_tasks(13_000);
        assert!(sched.complete_task(StartupTaskId::ConnectSteamSession, 13_420));
        assert!(sched.complete_task(StartupTaskId::ProbeDeckyLoader, 13_090));
        assert!(sched.complete_task(StartupTaskId::HydrateWishlistAndStore, 13_650));
        assert!(sched.complete_task(StartupTaskId::PruneStaleImageCache, 13_180));
        assert!(sched.is_all_done());

        let report = sched.report();
        assert_eq!(report.time_to_first_frame_ms, Some(95));
        assert_eq!(report.time_to_interactive_ms, Some(145));
        assert_eq!(
            report.slowest_task,
            Some((StartupTaskId::HydrateWishlistAndStore, 650))
        );
        assert!(report.failed_tasks.is_empty());
        assert!(report.met_first_frame_budget);
        assert_eq!(report.completed_tasks, 10);
        assert_eq!(report.total_tasks, 10);

        let summary = report.to_string();
        assert!(summary.contains("ttff=95ms"));
        assert!(summary.contains("tti=145ms"));
        assert!(summary.contains("hydrate_wishlist_and_store(650ms)"));
        assert!(summary.contains("done=10/10"));
        assert!(summary.contains("failed=0"));

        // Over-budget check (>= 150ms fails the <150ms budget).
        let mut slow_sched = StartupScheduler::new();
        let _ = slow_sched.poll_due_tasks(0);
        assert!(slow_sched.complete_task(StartupTaskId::LoadLocalConfigAndSkin, 60));
        assert!(slow_sched.complete_task(StartupTaskId::LoadCachedLibraryIndex, 145));
        assert!(slow_sched.mark_first_frame_painted(150));
        let slow_report = slow_sched.report();
        assert_eq!(slow_report.time_to_first_frame_ms, Some(150));
        assert!(!slow_report.met_first_frame_budget);
        assert!(slow_report.format_summary().contains("over-budget"));
    }
}
