//! Startup critical-path non-blocking deferred init scheduler.
//!
//! Keeps Big Picture's cold boot under the 150ms first-frame budget by gating
//! work into three phases:
//! - `Phase0FirstFrame`: minimal local state needed before first paint.
//! - `Phase1Interactive`: non-blocking system/input hooks released on frame 1.
//! - `Phase2Background`: network, Decky, and disk maintenance staggered with
//!   configurable millisecond offsets to prevent a cold-boot stampede.

use std::collections::BTreeMap;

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
}

/// Lifecycle state of an individual startup task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StartupTaskStatus {
    Pending,
    Running,
    Succeeded,
    Failed,
    TimedOut,
}

impl StartupTaskStatus {
    pub(crate) fn is_terminal(&self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::TimedOut)
    }
}

/// Per-task execution record tracked by [`StartupScheduler`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StartupTaskRecord {
    pub(crate) id: StartupTaskId,
    pub(crate) phase: StartupPhase,
    pub(crate) stagger_offset_ms: u64,
    pub(crate) timeout_ms: u64,
    pub(crate) status: StartupTaskStatus,
    /// Start timestamp in milliseconds relative to scheduler boot.
    pub(crate) started_at_ms: Option<u64>,
}

/// Configuration for [`StartupScheduler`] stagger offsets and timeouts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StartupSchedulerConfig {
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
            phase2_offsets_ms,
            task_timeouts_ms,
        }
    }
}

#[cfg(test)]
impl StartupSchedulerConfig {
    /// Overrides the post-first-paint stagger offset for a `Phase2Background` task.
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

/// Non-blocking startup critical-path scheduler.
#[derive(Clone, Debug)]
pub(crate) struct StartupScheduler {
    boot_ms: u64,
    tasks: BTreeMap<StartupTaskId, StartupTaskRecord>,
    first_frame_painted_at_ms: Option<u64>,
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
    #[cfg(test)]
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
                },
            );
        }
        Self {
            boot_ms,
            tasks,
            first_frame_painted_at_ms: None,
        }
    }

    fn relative_ms(&self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.boot_ms)
    }

    /// Returns `true` once every `Phase0FirstFrame` task has reached a terminal
    /// state (succeeded, failed, or timed out).
    pub(crate) fn is_first_frame_ready(&self) -> bool {
        self.tasks
            .values()
            .filter(|rec| rec.phase == StartupPhase::Phase0FirstFrame)
            .all(|rec| rec.status.is_terminal())
    }

    /// Returns `true` once the first Home frame has been painted.
    #[cfg(test)]
    pub(crate) fn is_first_frame_painted(&self) -> bool {
        self.first_frame_painted_at_ms.is_some()
    }

    /// Returns `true` once first paint has occurred and all `Phase1Interactive`
    /// tasks have reached a terminal state.
    #[cfg(test)]
    pub(crate) fn is_interactive_ready(&self) -> bool {
        self.first_frame_painted_at_ms.is_some()
            && self
                .tasks
                .values()
                .filter(|rec| rec.phase == StartupPhase::Phase1Interactive)
                .all(|rec| rec.status.is_terminal())
    }

    /// Returns `true` when every tracked startup task has reached a terminal state.
    #[cfg(test)]
    pub(crate) fn is_all_done(&self) -> bool {
        self.tasks.values().all(|rec| rec.status.is_terminal())
    }

    /// Records that the first Home frame has been painted at `now_ms`.
    pub(crate) fn mark_first_frame_painted(&mut self, now_ms: u64) -> bool {
        if self.first_frame_painted_at_ms.is_some() || !self.is_first_frame_ready() {
            return false;
        }
        let rel_now = self.relative_ms(now_ms);
        self.first_frame_painted_at_ms = Some(rel_now);
        true
    }

    /// Expires any running tasks whose elapsed time has reached their timeout.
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
                    expired.push(rec.id);
                }
            }
        }
        expired
    }

    /// Advances the scheduler at `now_ms`, expiring timed-out tasks and
    /// returning the tasks that should be dispatched now.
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
    pub(crate) fn complete_task(&mut self, id: StartupTaskId, now_ms: u64) -> bool {
        let _ = self.relative_ms(now_ms);
        if let Some(rec) = self.tasks.get_mut(&id) {
            if matches!(rec.status, StartupTaskStatus::Running) {
                rec.status = StartupTaskStatus::Succeeded;
                return true;
            }
        }
        false
    }

    /// Marks a currently running task as failed at `now_ms` without blocking
    /// the UI thread or preventing later phases from running.
    pub(crate) fn fail_task(
        &mut self,
        id: StartupTaskId,
        now_ms: u64,
        error: impl Into<String>,
    ) -> bool {
        let _ = self.relative_ms(now_ms);
        if let Some(rec) = self.tasks.get_mut(&id) {
            if matches!(rec.status, StartupTaskStatus::Running) {
                let reason = error.into();
                tracing::warn!(?id, %reason, "startup task failed");
                rec.status = StartupTaskStatus::Failed;
                return true;
            }
        }
        false
    }

    /// Returns the milliseconds remaining until the next staggered
    /// `Phase2Background` task becomes due, or `None` if first paint has not
    /// happened yet or no pending background tasks remain.
    #[cfg(test)]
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

        // Late completion after timeout is ignored.
        assert!(!sched.complete_task(StartupTaskId::ProbeDeckyLoader, 500));

        // Completing remaining Phase 2 tasks finishes the schedule.
        let _ = sched.poll_due_tasks(3_000);
        assert!(sched.complete_task(StartupTaskId::ConnectSteamSession, 3_100));
        assert!(sched.complete_task(StartupTaskId::HydrateWishlistAndStore, 3_200));
        assert!(sched.complete_task(StartupTaskId::PruneStaleImageCache, 3_300));
        assert!(sched.is_all_done());
    }
}
