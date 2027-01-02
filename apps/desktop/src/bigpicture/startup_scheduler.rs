//! Startup critical-path non-blocking deferred init scheduler.
//!
//! Keeps deferred work off Big Picture's first-frame critical path by gating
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

    /// Records that the first interactive root frame has been painted at `now_ms`.
    pub(crate) fn observe_first_root_paint(&mut self, now_ms: u64, visible_root: bool) -> bool {
        if !visible_root || self.first_frame_painted_at_ms.is_some() || !self.is_first_frame_ready() {
            return false;
        }
        let rel_now = self.relative_ms(now_ms);
        self.first_frame_painted_at_ms = Some(rel_now);
        true
    }

    /// Optional adjacent art must not compete with the first visible cards.
    /// Reevaluate on each live Home draw: do not queue work for an old page
    /// or an offline session, and resume naturally on the next eligible draw.
    pub(crate) fn may_warm_home_art(&self, online: bool, active_home: bool) -> bool {
        self.first_frame_painted_at_ms.is_some() && online && active_home
    }

    /// Delay for a pending background task. The host requests a wake only
    /// for tasks with real work to do; never wake just to retire placeholders.
    pub(crate) fn background_due_in_ms(&self, id: StartupTaskId, now_ms: u64) -> Option<u64> {
        let painted_ms = self.first_frame_painted_at_ms?;
        let rec = self.tasks.get(&id)?;
        if rec.phase != StartupPhase::Phase2Background || rec.status != StartupTaskStatus::Pending {
            return None;
        }
        Some(
            painted_ms
                .saturating_add(rec.stagger_offset_ms)
                .saturating_sub(self.relative_ms(now_ms)),
        )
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
    fn m56w_ready_cache_survives_offline_first_paint_and_background_failure() {
        use StartupTaskId::*;
        use StartupTaskStatus::*;

        let boot = 10_000;
        let painted = boot + 25;
        let mut sched = StartupScheduler::new_at(boot, StartupSchedulerConfig::default());
        assert_eq!(
            sched.poll_due_tasks(boot),
            vec![LoadLocalConfigAndSkin, LoadCachedLibraryIndex]
        );
        assert!(sched.complete_task(LoadCachedLibraryIndex, boot + 15));
        assert!(!sched.observe_first_root_paint(boot + 16, true));
        assert!(sched.fail_task(LoadLocalConfigAndSkin, boot + 24, "local init"));
        assert!(sched.is_first_frame_ready());
        assert!(!sched.may_warm_home_art(true, true));
        assert!(sched.observe_first_root_paint(painted, true));
        assert_eq!(
            sched.poll_due_tasks(painted),
            vec![
                ConnectInputPlumber,
                ConnectSwayIpc,
                ProbeAudioAndBacklight,
                RunClockRecoveryCheck,
            ]
        );
        for id in [
            ConnectInputPlumber,
            ConnectSwayIpc,
            ProbeAudioAndBacklight,
            RunClockRecoveryCheck,
        ] {
            assert!(sched.complete_task(id, painted));
        }

        // An unchanged offline frame must not redispatch work or slide its
        // deadline. Reconnecting while Library is active must not warm Home art.
        for frame in [painted, painted + 1, painted + 249] {
            assert!(!sched.observe_first_root_paint(frame, true));
            assert!(sched.poll_due_tasks(frame).is_empty());
            assert!(!sched.may_warm_home_art(false, true));
            assert!(!sched.may_warm_home_art(true, false));
            assert_eq!(
                sched.background_due_in_ms(ConnectSteamSession, frame),
                Some(painted + 250 - frame)
            );
        }

        assert_eq!(
            sched.poll_due_tasks(painted + 250),
            vec![ConnectSteamSession]
        );
        assert!(sched.fail_task(ConnectSteamSession, painted + 250, "deferred init"));
        assert!(sched.is_first_frame_ready());
        assert!(sched.is_interactive_ready());
        assert_eq!(sched.tasks[&LoadCachedLibraryIndex].status, Succeeded);
        assert_eq!(sched.tasks[&LoadLocalConfigAndSkin].status, Failed);
        assert!(!sched.may_warm_home_art(true, false));
        assert!(sched.may_warm_home_art(true, true));
        assert!(!sched.may_warm_home_art(false, true));
    }

    #[test]
    fn m56w_older_deadline_does_not_replace_newer_normal_completion() {
        use StartupTaskId::*;
        use StartupTaskStatus::*;

        let boot = 100_000;
        let painted = boot + 20;
        let mut sched = StartupScheduler::new_at(boot, StartupSchedulerConfig::default());
        for id in sched.poll_due_tasks(boot) {
            assert!(sched.complete_task(id, boot + 15));
        }
        assert!(sched.observe_first_root_paint(painted, true));
        for id in sched.poll_due_tasks(painted) {
            assert!(sched.complete_task(id, painted));
        }
        let theme_due = painted + 250;
        let decky_due = painted + 600;
        let decky_deadline = decky_due + 5_000;
        let theme_deadline = theme_due + 10_000;
        assert_eq!(sched.poll_due_tasks(theme_due), vec![ConnectSteamSession]);
        assert_eq!(sched.poll_due_tasks(decky_due), vec![ProbeDeckyLoader]);
        // Complete the theme task normally while the other worker is still running.
        assert!(sched.complete_task(ConnectSteamSession, decky_due + 1));
        for id in [HydrateWishlistAndStore, PruneStaleImageCache] {
            let due = painted + id.default_stagger_offset_ms();
            assert_eq!(sched.poll_due_tasks(due), vec![id]);
            assert!(sched.complete_task(id, due));
        }

        assert!(sched.poll_due_tasks(decky_deadline - 1).is_empty());
        assert_eq!(sched.tasks[&ProbeDeckyLoader].status, Running);
        assert!(!sched.is_all_done());
        // A real timeout must still fire once, precisely at the start-relative
        // boundary, without changing a different task's recorded success.
        assert_eq!(
            sched.expire_timed_out_tasks(decky_deadline),
            vec![ProbeDeckyLoader]
        );
        assert!(!sched.complete_task(ProbeDeckyLoader, decky_deadline));
        assert!(!sched.fail_task(ProbeDeckyLoader, decky_deadline, "late worker failure"));
        assert!(sched.expire_timed_out_tasks(theme_deadline).is_empty());
        assert!(!sched.fail_task(ConnectSteamSession, theme_deadline, "late failure"));
        assert_eq!(sched.tasks[&ConnectSteamSession].status, Succeeded);
        assert_eq!(sched.tasks[&ProbeDeckyLoader].status, TimedOut);
        assert!(sched.is_all_done());
    }

    #[test]
    fn m49g_shared_tick_releases_next_phase_once_and_preserves_terminal_states() {
        use StartupTaskId::*;
        use StartupTaskStatus::*;

        let boot = 1_000;
        let painted = boot + 10;
        let boundary = painted + 25;
        let config = StartupSchedulerConfig::default()
            .with_timeout(ConnectSwayIpc, 25)
            .with_phase2_offset(ConnectSteamSession, 25);
        let mut sched = StartupScheduler::new_at(boot, config);

        assert_eq!(
            sched.poll_due_tasks(boot),
            vec![LoadLocalConfigAndSkin, LoadCachedLibraryIndex],
        );
        assert!(sched.complete_task(LoadLocalConfigAndSkin, boot + 1));
        assert!(sched.complete_task(LoadCachedLibraryIndex, boot + 2));
        assert!(sched.observe_first_root_paint(painted, true));
        assert_eq!(
            sched.poll_due_tasks(painted),
            vec![
                ConnectInputPlumber,
                ConnectSwayIpc,
                ProbeAudioAndBacklight,
                RunClockRecoveryCheck,
            ],
        );

        assert_eq!(
            sched.background_due_in_ms(ConnectSteamSession, boundary - 1),
            Some(1)
        );
        assert!(sched.poll_due_tasks(boundary - 1).is_empty());
        assert_eq!(sched.tasks[&ConnectSwayIpc].status, Running);

        // Match the host's poll-first order: expire a phase-one worker on
        // the same tick that phase two becomes due, then deliver callbacks.
        assert_eq!(sched.poll_due_tasks(boundary), vec![ConnectSteamSession]);
        assert_eq!(sched.tasks[&ConnectSwayIpc].status, TimedOut);
        assert_eq!(sched.tasks[&ConnectSteamSession].started_at_ms, Some(35));
        assert_eq!(
            sched.background_due_in_ms(ConnectSteamSession, boundary),
            None
        );
        assert!(sched.complete_task(ConnectInputPlumber, boundary));
        assert!(sched.fail_task(ConnectSteamSession, boundary, "worker disconnected"));
        assert!(!sched.complete_task(ConnectSwayIpc, boundary));
        assert!(!sched.fail_task(ConnectSwayIpc, boundary, "late cancellation"));
        assert!(!sched.complete_task(ConnectSteamSession, boundary));
        assert!(!sched.fail_task(ConnectSteamSession, boundary, "duplicate disconnect"));
        assert!(!sched.fail_task(ConnectInputPlumber, boundary, "late cancellation"));

        assert!(sched.poll_due_tasks(boundary).is_empty());
        assert!(sched.expire_timed_out_tasks(boundary).is_empty());
        assert_eq!(sched.tasks[&ConnectInputPlumber].status, Succeeded);
        assert_eq!(sched.tasks[&ConnectSwayIpc].status, TimedOut);
        assert_eq!(sched.tasks[&ConnectSteamSession].status, Failed);
        assert!(!sched.is_interactive_ready());
        assert!(sched.complete_task(ProbeAudioAndBacklight, boundary));
        assert!(sched.complete_task(RunClockRecoveryCheck, boundary));
        assert!(sched.is_interactive_ready());

        assert_eq!(
            sched.poll_due_tasks(painted + 2_500),
            vec![
                ProbeDeckyLoader,
                HydrateWishlistAndStore,
                PruneStaleImageCache
            ],
        );
        for task in [
            ProbeDeckyLoader,
            HydrateWishlistAndStore,
            PruneStaleImageCache,
        ] {
            assert!(sched.complete_task(task, painted + 2_500));
        }
        assert!(sched.is_all_done());
        assert!(sched.poll_due_tasks(painted + 30_000).is_empty());
        assert_eq!(sched.tasks[&ConnectSteamSession].status, Failed);
        assert_eq!(sched.tasks[&ConnectSwayIpc].status, TimedOut);
    }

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
        assert!(!sched.observe_first_root_paint(10, true));

        // Even after one Phase 0 task finishes, first frame is not ready yet.
        assert!(sched.complete_task(StartupTaskId::LoadLocalConfigAndSkin, 18));
        assert!(!sched.is_first_frame_ready());
        assert!(sched.poll_due_tasks(20).is_empty());
        assert!(!sched.observe_first_root_paint(20, true));

        // Once all Phase 0 tasks finish, first frame is ready, but Phase 1/2
        // still wait for the first visible root paint.
        assert!(sched.complete_task(StartupTaskId::LoadCachedLibraryIndex, 42));
        assert!(sched.is_first_frame_ready());
        assert!(sched.poll_due_tasks(500).is_empty());

        // First paint succeeds and unlocks Phase 1 on frame 1 (non-blocking).
        assert!(sched.observe_first_root_paint(48, true));
        assert!(!sched.observe_first_root_paint(60, true)); // idempotent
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
        assert!(sched.observe_first_root_paint(60, true));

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
    fn detached_or_covered_passes_do_not_advance_cold_start() {
        let config = StartupSchedulerConfig::default()
            .with_phase2_offset(StartupTaskId::ConnectSteamSession, 75);
        let mut sched = StartupScheduler::new_at(1_000, config);
        let task = StartupTaskId::ConnectSteamSession;
        for id in sched.poll_due_tasks(1_000) {
            assert!(sched.complete_task(id, 1_012));
        }

        // Detached/auxiliary/covered frames and a long sleep cannot open phase 1/2.
        for t in [1_020, 1_100, 9_000] {
            assert!(!sched.observe_first_root_paint(t, false));
            assert_eq!(sched.background_due_in_ms(task, t), None);
            assert!(sched.poll_due_tasks(t).is_empty());
            assert!(!sched.may_warm_home_art(true, true));
        }

        assert!(sched.observe_first_root_paint(9_003, true));
        assert!(!sched.observe_first_root_paint(9_004, true));
        assert_eq!(sched.background_due_in_ms(task, 9_003), Some(75));
        assert_eq!(sched.poll_due_tasks(9_004).len(), 4);
        assert_eq!(sched.background_due_in_ms(task, 9_077), Some(1));
        assert!(sched.poll_due_tasks(9_077).is_empty());

        // Repaint may arrive late after sleep: dispatch exactly once, never re-arm.
        assert_eq!(sched.background_due_in_ms(task, 9_200), Some(0));
        assert_eq!(sched.poll_due_tasks(9_200), vec![task]);
        assert_eq!(sched.background_due_in_ms(task, 9_200), None);
        assert!(sched.poll_due_tasks(9_201).is_empty());
    }

    #[test]
    fn cold_home_warm_count_drops_without_delaying_visible_work_or_background_init() {
        let mut sched = StartupScheduler::new();
        for id in sched.poll_due_tasks(0) {
            assert!(sched.complete_task(id, 0));
        }
        let mut visible = 0;
        let mut old_warm = 0;
        let mut new_warm = 0;

        // First draw, quick navigation to Library, offline return, online Home.
        // Only the last is a current, online Home past a genuine root paint.
        for (t, home, online) in [(10, true, true), (11, false, true), (20, true, false), (30, true, true)] {
            visible += usize::from(home);
            old_warm += usize::from(home);
            new_warm += usize::from(sched.may_warm_home_art(online, home));
            sched.observe_first_root_paint(t, true);
        }
        assert_eq!((visible, old_warm, new_warm), (3, 3, 1));

        // The real deferred background deadline does not depend on Home or login.
        let task = StartupTaskId::ConnectSteamSession;
        assert_eq!(sched.background_due_in_ms(task, 30), Some(230));
        assert!(sched.poll_due_tasks(260).contains(&task));
        assert!(sched.complete_task(task, 260));
        assert_eq!(sched.background_due_in_ms(task, 261), None);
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
        assert!(sched.observe_first_root_paint(30, true));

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
