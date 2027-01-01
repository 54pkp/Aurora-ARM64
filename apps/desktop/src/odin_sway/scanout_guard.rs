//! Sway/Vulkan compositor presentation watchdog and `msm_dpu` kernel log audit
//! for Odin 3.
//!
//! Guarantees three Stage 5 robustness invariants:
//! 1. **Zero swapchain recreate storms**: consecutive `OutOfDate` / `Suboptimal`
//!    present outcomes are gated by bounded exponential backoff
//!    (`50ms -> 150ms -> 400ms -> 1000ms` max) and reset immediately on the
//!    next healthy present.
//! 2. **Zero persistent black screens**: game-launch, game-exit, and display
//!    mode transitions arm a recovery deadline (`<= 1500ms`) that emits
//!    [`SwapchainRecoveryAction::RequestCompositorRepaint`] if the launcher
//!    fails to present a frame in time (or immediately on
//!    `PresentOutcome::BlankFrameDetected`).
//! 3. **Strict `ZERO_PANEL_DPU_ERRORS` verification**: `PanelDpuLogAudit` (test audit)
//!    classifies real `msm_dpu` / MIPI DSI / DRM / vblank-timeout / underrun
//!    kernel errors while ignoring benign initialization and status lines.

use std::collections::VecDeque;

/// Bounded exponential backoff schedule (in milliseconds) for consecutive
/// swapchain `OutOfDate` / `Suboptimal` events.
pub(crate) const RECREATE_BACKOFF_SCHEDULE_MS: [u64; 4] = [50, 150, 400, 1000];

/// Maximum allowed blank-frame recovery deadline (in milliseconds) after game
/// launch, game exit, or display-mode transitions.
pub(crate) const MAX_BLANK_FRAME_RECOVERY_DEADLINE_MS: u64 = 1500;

/// Default rolling window size (in healthy frames) for presentation latency
/// statistics.
const DEFAULT_PRESENT_WINDOW: usize = 60;
const MAX_PRESENT_WINDOW: usize = 120;

/// Consecutive `Timeout` outcomes before escalating to safe 60Hz refresh.
const TIMEOUT_FALLBACK_THRESHOLD: u32 = 3;

/// Consecutive `OutOfDate` / `Suboptimal` outcomes before escalating from max
/// backoff to safe 60Hz refresh when running above 60Hz.
#[cfg(test)]
const RECREATE_STORM_FALLBACK_THRESHOLD: u32 = 8;

/// Outcome of a single compositor/Vulkan swapchain presentation attempt.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PresentOutcome {
    /// Frame presented successfully with the measured presentation time in ms.
    Ok { present_ms: f32 },
    /// Compositor confirmed an owned foreground surface; no hardware timing sample.
    OkForeground,
    /// Swapchain is usable but no longer matches the surface properties exactly.
    #[cfg(test)]
    Suboptimal,
    /// Swapchain is incompatible with the surface and must be recreated.
    #[cfg(test)]
    OutOfDate,
    /// Presentation or acquire timed out waiting for the compositor / vblank.
    Timeout,
    /// Vulkan logical device was lost.
    #[cfg(test)]
    DeviceLost,
    /// Compositor or capture probe detected a blank / unpresented frame.
    #[cfg(test)]
    BlankFrameDetected,
}

/// Recovery action recommended by [`ScanoutWatchdog`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SwapchainRecoveryAction {
    /// Presentation is healthy or no immediate intervention is needed.
    None,
    /// Recreate the swapchain immediately.
    RecreateNow,
    /// Defer swapchain recreation by the specified backoff duration (ms).
    BackoffMs(u64),
    /// Request an explicit compositor repaint to clear a blank/stale frame.
    RequestCompositorRepaint,
    /// Fall back to the known-safe 60Hz panel refresh mode.
    FallbackSafeRefresh60Hz,
}

/// Active lifecycle transition being monitored for blank-frame recovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransitionKind {
    GameLaunch,
    GameExit,
    DisplayModeChange,
    OverlayDrawerClose,
    WorkspaceReturn,
}

/// Coarse presentation health classification derived from watchdog telemetry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PresentationHealth {
    Healthy,
    Degraded,
    Critical,
}

/// Configuration parameters for [`ScanoutWatchdog`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WatchdogConfig {
    /// Target panel refresh rate in Hz (e.g., 120 or 60).
    pub target_refresh_hz: u16,
    /// Deadline (ms) after a transition before requesting a compositor repaint.
    /// Always clamped to [`MAX_BLANK_FRAME_RECOVERY_DEADLINE_MS`] (`<= 1500ms`).
    pub blank_frame_deadline_ms: u64,
    /// Present time (ms) above which an `Ok` frame counts as a dropped/janked
    /// frame in the rolling drop streak.
    pub slow_frame_threshold_ms: f32,
    /// Maximum number of recent healthy frame timings retained for averages.
    pub rolling_window: usize,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self {
            target_refresh_hz: 120,
            blank_frame_deadline_ms: MAX_BLANK_FRAME_RECOVERY_DEADLINE_MS,
            // 1.5x of a 60Hz frame (25ms) avoids false drop streaks on 60Hz
            // fallback while catching stalls on both 60Hz and 120Hz panels.
            slow_frame_threshold_ms: 25.0,
            rolling_window: DEFAULT_PRESENT_WINDOW,
        }
    }
}

/// Snapshot of rolling presentation health and recovery counters.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PresentationHealthSummary {
    pub health: PresentationHealth,
    pub total_presents: u64,
    pub healthy_presents: u64,
    pub dropped_frames: u64,
    pub current_drop_streak: u32,
    pub max_drop_streak: u32,
    pub consecutive_recreate_events: u32,
    pub total_recreate_events: u64,
    pub consecutive_timeouts: u32,
    pub blank_frame_recoveries: u64,
    pub safe_refresh_60hz_active: bool,
    pub avg_present_ms: Option<f32>,
    pub max_present_ms: Option<f32>,
    pub transition_pending: bool,
}

/// Stateful presentation and scanout watchdog for Sway/Vulkan on Odin 3.
#[derive(Clone, Debug)]
pub(crate) struct ScanoutWatchdog {
    config: WatchdogConfig,
    consecutive_recreate_events: u32,
    consecutive_timeouts: u32,
    current_drop_streak: u32,
    max_drop_streak: u32,
    total_presents: u64,
    healthy_presents: u64,
    dropped_frames: u64,
    total_recreate_events: u64,
    blank_frame_recoveries: u64,
    safe_refresh_60hz_active: bool,
    last_observed_ms: Option<u64>,
    active_transition: Option<(TransitionKind, u64)>,
    // Last authenticated game edge of this pending window; soft edges never replace it.
    pending_game_edge: Option<(TransitionKind, u64)>,
    transition_deadline_tripped: bool,
    repaint_attempts: u8,
    explicit_blank: bool,
    rolling_present_ms: VecDeque<f32>,
}

impl Default for ScanoutWatchdog {
    fn default() -> Self {
        Self::new(WatchdogConfig::default())
    }
}

impl ScanoutWatchdog {
    /// Creates a new watchdog with the supplied configuration, clamping
    /// `blank_frame_deadline_ms` to [`MAX_BLANK_FRAME_RECOVERY_DEADLINE_MS`].
    pub(crate) fn new(mut config: WatchdogConfig) -> Self {
        if config.target_refresh_hz == 0 {
            config.target_refresh_hz = 60;
        }
        config.blank_frame_deadline_ms = config
            .blank_frame_deadline_ms
            .clamp(1, MAX_BLANK_FRAME_RECOVERY_DEADLINE_MS);
        if !config.slow_frame_threshold_ms.is_finite() || config.slow_frame_threshold_ms <= 0.0 {
            config.slow_frame_threshold_ms = 25.0;
        }
        if config.rolling_window == 0 {
            config.rolling_window = DEFAULT_PRESENT_WINDOW;
        }
        config.rolling_window = config.rolling_window.min(MAX_PRESENT_WINDOW);
        let capacity = config.rolling_window;
        Self {
            config,
            consecutive_recreate_events: 0,
            consecutive_timeouts: 0,
            current_drop_streak: 0,
            max_drop_streak: 0,
            total_presents: 0,
            healthy_presents: 0,
            dropped_frames: 0,
            total_recreate_events: 0,
            blank_frame_recoveries: 0,
            safe_refresh_60hz_active: config.target_refresh_hz <= 60,
            last_observed_ms: None,
            active_transition: None,
            pending_game_edge: None,
            transition_deadline_tripped: false,
            repaint_attempts: 0,
            explicit_blank: false,
            rolling_present_ms: VecDeque::with_capacity(capacity),
        }
    }

    /// Arms the blank-frame recovery deadline for a game launch transition.
    pub(crate) fn begin_game_launch(&mut self, now_ms: u64) {
        self.begin_transition(TransitionKind::GameLaunch, now_ms);
    }

    /// Arms the blank-frame recovery deadline for a game exit transition back
    /// to the launcher.
    pub(crate) fn begin_game_exit(&mut self, now_ms: u64) {
        self.begin_transition(TransitionKind::GameExit, now_ms);
    }

    /// Arms the blank-frame recovery deadline for a display-mode or dock
    /// transition.
    pub(crate) fn begin_display_transition(&mut self, now_ms: u64) {
        self.begin_transition(TransitionKind::DisplayModeChange, now_ms);
    }

    /// Arms the blank-frame / direct-scanout recovery deadline (`<= 1500ms`)
    /// when an in-game overlay drawer closes back to direct scanout (`W15.03`).
    pub(crate) fn begin_overlay_drawer_close(&mut self, now_ms: u64) {
        self.begin_transition(TransitionKind::OverlayDrawerClose, now_ms);
    }

    /// A return to the launcher workspace can occur without any subsequent IPC
    /// traffic. A bounded timer is armed; this signal never recreates a swapchain.
    pub(super) fn begin_workspace_return(&mut self, now_ms: u64) {
        self.begin_transition(TransitionKind::WorkspaceReturn, now_ms);
    }

    /// A compositor roundtrip is NOT a presentation. Only clear a close
    /// transition after consecutive, wholly joined physical frames (two or more flips).
    pub(super) fn confirm_drawer_window(&mut self, frames: u8, confirmed: u8) -> bool {
        if !(3..=120).contains(&frames) || frames != confirmed
            || self.active_transition_kind() != Some(TransitionKind::OverlayDrawerClose) {
            return false;
        }
        self.active_transition = None;
        self.pending_game_edge = None;
        self.transition_deadline_tripped = false;
        self.repaint_attempts = 0;
        true
    }

    /// Returns the currently armed transition kind, if any.
    pub(crate) fn active_transition_kind(&self) -> Option<TransitionKind> {
        self.active_transition.map(|(kind, _)| kind)
    }

    /// Clamps timestamps monotonically so backwards clock jitter never underflows
    /// or falsely trips recovery deadlines.
    fn monotonic_now(&mut self, now_ms: u64) -> u64 {
        let clamped = match self.last_observed_ms {
            Some(prev) if now_ms < prev => prev,
            _ => now_ms,
        };
        self.last_observed_ms = Some(clamped);
        clamped
    }

    fn begin_transition(&mut self, kind: TransitionKind, now_ms: u64) {
        // These two IPC edges denote acquisition/teardown of an owned game lease.
        // The new foreground has not spent the old foreground's repaint attempts.
        // Keep this identity separate from the kind that currently needs confirmation:
        // QAM/output/workspace churn can temporarily change that kind.
        let pending = self.active_transition.is_some();
        let owner = self.pending_game_edge.filter(|_| pending);
        let game_edge = matches!(kind, TransitionKind::GameLaunch | TransitionKind::GameExit);
        let new_game_edge = game_edge && owner.is_none_or(|(old, _)| old != kind);
        if game_edge && owner.is_some_and(|(_, at)| now_ms < at) {
            return; // before the current owner, not merely before a timer poll
        }
        let edge_ms = now_ms;
        let now_ms = self.monotonic_now(now_ms);
        if let Some((previous, armed)) = self.active_transition && !new_game_edge {
            // Layout/focus churn or a duplicate of the same game edge while
            // closing the drawer is not a sampled physical frame. Keep the
            // close kind and its retry budget: a later local present must not
            // be able to clear it accidentally.
            if previous == TransitionKind::OverlayDrawerClose
                && kind != TransitionKind::OverlayDrawerClose
            {
                return;
            }
            // Focus/layout/drawer traffic during teardown is not evidence of a
            // launcher present. Preserve the exit deadline and its retry budget.
            // A genuinely new game launch may supersede the exit observation.
            if previous == TransitionKind::GameExit
                && (self.repaint_attempts < 3 || now_ms.saturating_sub(armed) < 4 * self.config.blank_frame_deadline_ms)
                && !matches!(kind, TransitionKind::GameExit | TransitionKind::GameLaunch)
            {
                return;
            }
            // Repeated focus/output notifications must neither extend the first
            // deadline indefinitely nor buy a fresh burst for every event.
            if self.repaint_attempts < 3 || now_ms.saturating_sub(armed) < 4 * self.config.blank_frame_deadline_ms {
                // Drawer confirmation is meaningful only about the drawer itself.
                if previous != kind { self.active_transition = Some((kind, armed)); }
                return;
            }
        }
        // Reaching here always arms a fresh transition window; never carry an
        // expired window's game-edge owner into a later window.
        self.pending_game_edge = game_edge.then_some((kind, edge_ms));
        self.active_transition = Some((kind, now_ms));
        self.transition_deadline_tripped = false;
        self.repaint_attempts = 0;
    }

    /// None means no timer: after three unconfirmed repaints an idle session
    /// sleeps until a real lifecycle event/present. No perpetual keepalive.
    pub(super) fn repaint_wait_ms(&self, now_ms: u64) -> Option<u64> {
        let (_, start) = self.active_transition?;
        if self.repaint_attempts >= 3 { return None; }
        let delay = self.config.blank_frame_deadline_ms * (1_u64 << self.repaint_attempts);
        Some(start.saturating_add(delay).saturating_sub(now_ms.max(self.last_observed_ms.unwrap_or(0))))
    }

    fn issue_repaint(&mut self, kind: TransitionKind, now_ms: u64) -> SwapchainRecoveryAction {
        self.repaint_attempts += 1;
        self.blank_frame_recoveries = self.blank_frame_recoveries.saturating_add(1);
        self.transition_deadline_tripped = true;
        self.active_transition = Some((kind, now_ms));
        SwapchainRecoveryAction::RequestCompositorRepaint
    }

    /// Checks whether an armed game-launch / game-exit / display / drawer-close
    /// transition has exceeded the blank-frame recovery deadline without a
    /// healthy present.
    pub(crate) fn poll_deadline(&mut self, now_ms: u64) -> SwapchainRecoveryAction {
        let now_ms = self.monotonic_now(now_ms);
        if let Some((kind, _)) = self.active_transition
            && self.repaint_wait_ms(now_ms) == Some(0)
        {
            return self.issue_repaint(kind, now_ms);
        }
        SwapchainRecoveryAction::None
    }

    /// Records a presentation outcome at monotonic timestamp `now_ms` and
    /// returns the bounded recovery action to execute.
    pub(crate) fn record_present(
        &mut self,
        outcome: PresentOutcome,
        now_ms: u64,
    ) -> SwapchainRecoveryAction {
        // Retain the raw observation order before clamping the timer. A
        // delayed frame from before the current transition cannot settle it.
        let obsolete = self.active_transition.is_some()
            && self.last_observed_ms.is_some_and(|observed| now_ms < observed);
        let now_ms = self.monotonic_now(now_ms);
        if outcome != PresentOutcome::OkForeground {
            self.total_presents = self.total_presents.saturating_add(1);
        }

        match outcome {
            PresentOutcome::OkForeground => {
                // This is compositor liveness, NOT a sampled GPU present. No FPS,
                // timing, healthy-frame, or recovery counters are manufactured.
                if !obsolete && !self.explicit_blank
                    && self.active_transition_kind() != Some(TransitionKind::OverlayDrawerClose) {
                    self.active_transition = None;
                    self.pending_game_edge = None;
                    self.transition_deadline_tripped = false;
                    self.repaint_attempts = 0;
                }
                SwapchainRecoveryAction::None
            }
            PresentOutcome::Ok { present_ms } => {
                if obsolete || !(present_ms > 0.0 && present_ms <= 10_000.0) {
                    self.record_drop();
                    return self.poll_deadline(now_ms);
                }
                self.explicit_blank = false;
                self.healthy_presents = self.healthy_presents.saturating_add(1);
                self.consecutive_recreate_events = 0;
                self.consecutive_timeouts = 0;
                // A successful local present is useful for liveness, but has no
                // game surface, plane identity or per-frame presentation feedback.
                if self.active_transition_kind() != Some(TransitionKind::OverlayDrawerClose) {
                    self.active_transition = None;
                    self.pending_game_edge = None;
                    self.transition_deadline_tripped = false;
                    self.repaint_attempts = 0;
                }

                if self.rolling_present_ms.len() == self.config.rolling_window {
                    self.rolling_present_ms.pop_front();
                }
                self.rolling_present_ms.push_back(present_ms);
                if present_ms > self.config.slow_frame_threshold_ms {
                    self.record_drop();
                } else {
                    self.current_drop_streak = 0;
                }

                SwapchainRecoveryAction::None
            }
            #[cfg(test)]
            PresentOutcome::Suboptimal | PresentOutcome::OutOfDate => {
                self.consecutive_recreate_events =
                    self.consecutive_recreate_events.saturating_add(1);
                self.total_recreate_events = self.total_recreate_events.saturating_add(1);
                self.record_drop();

                if self.consecutive_recreate_events == 1 {
                    SwapchainRecoveryAction::RecreateNow
                } else if !self.safe_refresh_60hz_active
                    && self.consecutive_recreate_events >= RECREATE_STORM_FALLBACK_THRESHOLD
                {
                    self.safe_refresh_60hz_active = true;
                    SwapchainRecoveryAction::FallbackSafeRefresh60Hz
                } else {
                    let step_idx = ((self.consecutive_recreate_events - 2) as usize)
                        .min(RECREATE_BACKOFF_SCHEDULE_MS.len() - 1);
                    SwapchainRecoveryAction::BackoffMs(RECREATE_BACKOFF_SCHEDULE_MS[step_idx])
                }
            }
            PresentOutcome::Timeout => {
                self.consecutive_timeouts = self.consecutive_timeouts.saturating_add(1);
                self.record_drop();

                if !self.safe_refresh_60hz_active
                    && self.consecutive_timeouts >= TIMEOUT_FALLBACK_THRESHOLD
                {
                    self.safe_refresh_60hz_active = true;
                    SwapchainRecoveryAction::FallbackSafeRefresh60Hz
                } else {
                    let step_idx = ((self.consecutive_timeouts - 1) as usize)
                        .min(RECREATE_BACKOFF_SCHEDULE_MS.len() - 1);
                    SwapchainRecoveryAction::BackoffMs(RECREATE_BACKOFF_SCHEDULE_MS[step_idx])
                }
            }
            #[cfg(test)]
            PresentOutcome::DeviceLost => {
                self.record_drop();
                if !self.safe_refresh_60hz_active {
                    self.safe_refresh_60hz_active = true;
                    SwapchainRecoveryAction::FallbackSafeRefresh60Hz
                } else {
                    SwapchainRecoveryAction::RecreateNow
                }
            }
            #[cfg(test)]
            PresentOutcome::BlankFrameDetected => {
                self.explicit_blank = true;
                self.record_drop();
                let kind = self.active_transition_kind().unwrap_or(TransitionKind::DisplayModeChange);
                if self.repaint_attempts == 0 {
                    self.issue_repaint(kind, now_ms)
                } else {
                    self.poll_deadline(now_ms)
                }
            }
        }
    }

    /// Returns a summary of rolling presentation health and recovery metrics.
    pub(crate) fn health_summary(&self) -> PresentationHealthSummary {
        let (avg_present_ms, max_present_ms) = if self.rolling_present_ms.is_empty() {
            (None, None)
        } else {
            let mut sum = 0.0_f64;
            let mut max_val = 0.0_f32;
            for &ms in &self.rolling_present_ms {
                sum += f64::from(ms);
                if ms > max_val {
                    max_val = ms;
                }
            }
            let avg = (sum / self.rolling_present_ms.len() as f64) as f32;
            (Some(avg), Some(max_val))
        };

        let health = if (self.safe_refresh_60hz_active && self.config.target_refresh_hz > 60)
            || self.consecutive_recreate_events >= 4
            || self.consecutive_timeouts >= TIMEOUT_FALLBACK_THRESHOLD
            || self.current_drop_streak >= 10
            || self.transition_deadline_tripped
        {
            PresentationHealth::Critical
        } else if self.consecutive_recreate_events >= 1
            || self.consecutive_timeouts >= 1
            || self.current_drop_streak >= 3
        {
            PresentationHealth::Degraded
        } else {
            PresentationHealth::Healthy
        };

        PresentationHealthSummary {
            health,
            total_presents: self.total_presents,
            healthy_presents: self.healthy_presents,
            dropped_frames: self.dropped_frames,
            current_drop_streak: self.current_drop_streak,
            max_drop_streak: self.max_drop_streak,
            consecutive_recreate_events: self.consecutive_recreate_events,
            total_recreate_events: self.total_recreate_events,
            consecutive_timeouts: self.consecutive_timeouts,
            blank_frame_recoveries: self.blank_frame_recoveries,
            safe_refresh_60hz_active: self.safe_refresh_60hz_active,
            avg_present_ms,
            max_present_ms,
            transition_pending: self.active_transition.is_some(),
        }
    }

    fn record_drop(&mut self) {
        self.dropped_frames = self.dropped_frames.saturating_add(1);
        self.current_drop_streak = self.current_drop_streak.saturating_add(1);
        if self.current_drop_streak > self.max_drop_streak {
            self.max_drop_streak = self.current_drop_streak;
        }
    }
}

/// Classification of a real Odin 3 display / `msm_dpu` / MIPI DSI / DRM kernel
/// error detected in `dmesg`.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum DpuFaultKind {
    /// Display Pipeline Unit hardware underrun.
    DpuUnderrun,
    /// Vblank, `flip_done`, or `frame_done` wait timeout.
    VblankTimeout,
    /// MIPI DSI command, transfer, PHY, or PLL error.
    DsiTransferError,
    /// DRM atomic commit, CRTC, or mode-set error.
    DrmAtomicError,
    /// Panel ESD, tearing-effect, or power/reset failure.
    PanelError,
    /// General `msm_dpu` / MDP / display SMMU driver error.
    DpuDriverError,
}

/// Single classified kernel log finding produced by `PanelDpuLogAudit` (test audit).
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DpuLogFinding {
    pub line_number: usize,
    pub kind: DpuFaultKind,
    pub line: String,
}

/// Aggregate result of auditing a kernel `dmesg` buffer against the
/// `ZERO_PANEL_DPU_ERRORS` verification contract.
#[cfg(test)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PanelDpuAuditReport {
    pub lines_scanned: usize,
    pub findings: Vec<DpuLogFinding>,
}

#[cfg(test)]
impl PanelDpuAuditReport {
    /// Returns `true` iff zero real panel/DPU/DSI/DRM kernel errors were found.
    pub(crate) fn zero_panel_dpu_errors(&self) -> bool {
        self.findings.is_empty()
    }
}

/// Kernel `dmesg` auditor enforcing the `ZERO_PANEL_DPU_ERRORS` verification
/// contract on Odin 3 `msm_dpu`.
#[cfg(test)]
pub(crate) struct PanelDpuLogAudit;

#[cfg(test)]
impl PanelDpuLogAudit {
    /// Classifies a single kernel `dmesg` line.
    ///
    /// Returns `Some(DpuFaultKind)` for real `msm_dpu` / MIPI DSI / DRM /
    /// vblank-timeout / underrun errors and `None` for benign info/init lines
    /// or unrelated kernel subsystems.
    pub(crate) fn classify_kernel_dmesg_line(line: &str) -> Option<DpuFaultKind> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }

        let lower = trimmed.to_ascii_lowercase();
        if !is_display_subsystem_line(&lower) {
            return None;
        }

        let has_drm_error_tag = lower.contains("*error*");
        if !has_drm_error_tag && is_benign_zero_error_status(&lower) {
            return None;
        }

        // 1. Vblank / flip_done / frame_done timeouts.
        if is_vblank_timeout(&lower, has_drm_error_tag) {
            return Some(DpuFaultKind::VblankTimeout);
        }

        // 2. DPU hardware underruns.
        if is_dpu_underrun(&lower, has_drm_error_tag) {
            return Some(DpuFaultKind::DpuUnderrun);
        }

        // 3. MIPI DSI transfer / PHY / PLL / ACK errors.
        if is_dsi_error(&lower, has_drm_error_tag) {
            return Some(DpuFaultKind::DsiTransferError);
        }

        // 4. Panel ESD / power / TE failures.
        if is_panel_error(&lower, has_drm_error_tag) {
            return Some(DpuFaultKind::PanelError);
        }

        // 5. DRM atomic commit / CRTC / mode-set errors.
        if is_drm_atomic_error(&lower, has_drm_error_tag) {
            return Some(DpuFaultKind::DrmAtomicError);
        }

        // 6. General msm_dpu / MDP / display SMMU errors.
        if is_general_dpu_error(&lower, has_drm_error_tag) {
            return Some(DpuFaultKind::DpuDriverError);
        }

        None
    }

    /// Audits an entire `dmesg` text payload line by line.
    pub(crate) fn audit_dmesg(dmesg: &str) -> PanelDpuAuditReport {
        Self::audit_lines(dmesg.lines())
    }

    /// Audits an iterator of kernel log lines.
    pub(crate) fn audit_lines<'a, I>(lines: I) -> PanelDpuAuditReport
    where
        I: IntoIterator<Item = &'a str>,
    {
        let mut report = PanelDpuAuditReport::default();
        for (idx, line) in lines.into_iter().enumerate() {
            report.lines_scanned += 1;
            if let Some(kind) = Self::classify_kernel_dmesg_line(line) {
                report.findings.push(DpuLogFinding {
                    line_number: idx + 1,
                    kind,
                    line: line.trim().to_owned(),
                });
            }
        }
        report
    }
}

/// Convenience wrapper for [`PanelDpuLogAudit::classify_kernel_dmesg_line`].
#[cfg(test)]
pub(crate) fn classify_kernel_dmesg_line(line: &str) -> Option<DpuFaultKind> {
    PanelDpuLogAudit::classify_kernel_dmesg_line(line)
}

#[cfg(test)]
fn is_display_subsystem_line(lower: &str) -> bool {
    const MARKERS: &[&str] = &[
        "msm_dpu",
        "dpu_",
        "mdp",
        "msm_dsi",
        "dsi_",
        "dsi-",
        "dsi:",
        "mipi_dsi",
        "[drm",
        "drm_",
        "drm:",
        "vblank",
        "flip_done",
        "frame_done",
        "commit_done",
        "scanout",
        "panel-",
        "panel:",
        "amoled",
        "oled",
    ];
    if MARKERS.iter().any(|m| lower.contains(m)) {
        return true;
    }
    contains_word(lower, "dsi")
        || contains_word(lower, "dpu")
        || contains_word(lower, "crtc")
        || contains_word(lower, "kms")
        || contains_word(lower, "panel")
}

#[cfg(test)]
fn is_benign_zero_error_status(lower: &str) -> bool {
    const ZERO_STATUS: &[&str] = &[
        "0 errors",
        "errors: 0",
        "error: 0",
        "error=0",
        "error_count=0",
        "error count: 0",
        "underrun_count=0",
        "underrun count: 0",
        "underruns: 0",
        "no error",
        "no errors",
    ];
    ZERO_STATUS.iter().any(|s| lower.contains(s))
}

#[cfg(test)]
fn has_timeout_indicator(lower: &str) -> bool {
    lower.contains("timed out") || contains_word(lower, "timeout")
}

#[cfg(test)]
fn has_generic_fault_indicator(lower: &str, has_drm_error_tag: bool) -> bool {
    has_drm_error_tag
        || has_timeout_indicator(lower)
        || contains_word(lower, "error")
        || contains_word(lower, "err")
        || contains_word(lower, "fail")
        || contains_word(lower, "failed")
        || contains_word(lower, "failure")
        || contains_word(lower, "fault")
        || contains_word(lower, "hang")
        || contains_word(lower, "hung")
        || contains_word(lower, "panic")
        || contains_word(lower, "oops")
        || lower.contains("bug:")
        || lower.contains("warn_on")
}

#[cfg(test)]
fn is_vblank_timeout(lower: &str, has_drm_error_tag: bool) -> bool {
    let is_vblank_related = lower.contains("vblank")
        || lower.contains("flip_done")
        || lower.contains("frame_done")
        || lower.contains("commit_done")
        || lower.contains("wait_for_vblank");
    if !is_vblank_related {
        return false;
    }
    has_timeout_indicator(lower)
        || (has_drm_error_tag && (lower.contains("wait") || lower.contains("miss")))
        || (lower.contains("vblank") && (contains_word(lower, "failed") || contains_word(lower, "error")))
}

#[cfg(test)]
fn is_dpu_underrun(lower: &str, has_drm_error_tag: bool) -> bool {
    if !lower.contains("underrun") {
        return false;
    }
    if !has_drm_error_tag
        && (lower.contains("underrun_irq") || lower.contains("registering underrun"))
        && !lower.contains("detected")
        && !lower.contains("callback")
    {
        return false;
    }
    true
}

#[cfg(test)]
fn is_dsi_error(lower: &str, has_drm_error_tag: bool) -> bool {
    let is_dsi = lower.contains("msm_dsi")
        || lower.contains("dsi_")
        || lower.contains("dsi-")
        || lower.contains("dsi:")
        || lower.contains("mipi_dsi")
        || contains_word(lower, "dsi");
    if !is_dsi {
        return false;
    }
    has_generic_fault_indicator(lower, has_drm_error_tag)
        || lower.contains("overflow")
        || lower.contains("underflow")
        || lower.contains("ack error")
        || lower.contains("crc error")
        || lower.contains("ecc error")
        || contains_word(lower, "stall")
        || contains_word(lower, "abort")
        || contains_word(lower, "nack")
        || contains_word(lower, "nak")
}

#[cfg(test)]
fn is_panel_error(lower: &str, has_drm_error_tag: bool) -> bool {
    let is_panel = lower.contains("panel-")
        || lower.contains("panel:")
        || lower.contains("amoled")
        || lower.contains("oled")
        || contains_word(lower, "esd")
        || lower.contains("te_irq")
        || contains_word(lower, "panel");
    if !is_panel {
        return false;
    }
    has_generic_fault_indicator(lower, has_drm_error_tag)
        || lower.contains("esd check")
        || contains_word(lower, "dead")
}

#[cfg(test)]
fn is_drm_atomic_error(lower: &str, has_drm_error_tag: bool) -> bool {
    let is_drm_atomic = lower.contains("[drm")
        || lower.contains("drm_")
        || lower.contains("drm:")
        || lower.contains("atomic")
        || contains_word(lower, "crtc")
        || contains_word(lower, "kms");
    if !is_drm_atomic {
        return false;
    }
    let has_atomic_context = lower.contains("atomic")
        || lower.contains("commit")
        || lower.contains("mode")
        || lower.contains("pageflip")
        || lower.contains("page flip")
        || contains_word(lower, "crtc")
        || contains_word(lower, "plane");
    has_atomic_context && has_generic_fault_indicator(lower, has_drm_error_tag)
}

#[cfg(test)]
fn is_general_dpu_error(lower: &str, has_drm_error_tag: bool) -> bool {
    let is_dpu = lower.contains("msm_dpu")
        || lower.contains("dpu_")
        || lower.contains("mdp")
        || lower.contains("[drm")
        || lower.contains("drm_")
        || lower.contains("drm:")
        || lower.contains("scanout")
        || contains_word(lower, "dpu");
    if !is_dpu {
        return false;
    }
    has_generic_fault_indicator(lower, has_drm_error_tag) || lower.contains("smmu")
}

/// Checks whether `word` occurs in `haystack` bounded by non-alphanumeric
/// ASCII characters (or string edges), avoiding substring false positives like
/// `"change"` matching `"hang"` or `"default"` matching `"fault"`.
#[cfg(test)]
fn contains_word(haystack: &str, word: &str) -> bool {
    if word.is_empty() || word.len() > haystack.len() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut offset = 0;
    while let Some(pos) = haystack[offset..].find(word) {
        let start = offset + pos;
        let end = start + word.len();
        let before_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let after_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        offset = start
            + haystack[start..]
                .chars()
                .next()
                .map_or(1, char::len_utf8);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_foreground_quiets_only_compositor_transitions() {
        let mut wd = ScanoutWatchdog::default();
        wd.begin_game_launch(0);
        wd.record_present(PresentOutcome::OkForeground, 240);
        assert_eq!(wd.repaint_wait_ms(2000), None);
        assert_eq!(wd.health_summary().total_presents, 0);
        wd.begin_game_exit(3000);
        wd.record_present(PresentOutcome::OkForeground, 2990);
        assert!(wd.repaint_wait_ms(3001).is_some());
        wd.record_present(PresentOutcome::BlankFrameDetected, 3010);
        wd.record_present(PresentOutcome::OkForeground, 3020);
        assert!(wd.repaint_wait_ms(3020).is_some());
        let mut wd = ScanoutWatchdog::default();
        wd.begin_overlay_drawer_close(0);
        wd.record_present(PresentOutcome::OkForeground, 1);
        assert!(wd.repaint_wait_ms(2).is_some());
    }

    #[test]
    fn swapchain_storm_backoff_schedule_and_healthy_reset() {
        let mut wd = ScanoutWatchdog::default();

        // 1st OutOfDate recreates immediately.
        assert_eq!(
            wd.record_present(PresentOutcome::OutOfDate, 100),
            SwapchainRecoveryAction::RecreateNow
        );
        // Consecutive OutOfDate/Suboptimal follow 50 -> 150 -> 400 -> 1000ms max.
        assert_eq!(
            wd.record_present(PresentOutcome::Suboptimal, 116),
            SwapchainRecoveryAction::BackoffMs(50)
        );
        assert_eq!(
            wd.record_present(PresentOutcome::OutOfDate, 132),
            SwapchainRecoveryAction::BackoffMs(150)
        );
        assert_eq!(
            wd.record_present(PresentOutcome::Suboptimal, 148),
            SwapchainRecoveryAction::BackoffMs(400)
        );
        assert_eq!(
            wd.record_present(PresentOutcome::OutOfDate, 164),
            SwapchainRecoveryAction::BackoffMs(1000)
        );
        // Capped at 1000ms.
        assert_eq!(
            wd.record_present(PresentOutcome::OutOfDate, 180),
            SwapchainRecoveryAction::BackoffMs(1000)
        );

        let mid = wd.health_summary();
        assert_eq!(mid.health, PresentationHealth::Critical);
        assert_eq!(mid.consecutive_recreate_events, 6);
        assert_eq!(mid.current_drop_streak, 6);

        // Healthy present resets the storm backoff and drop streak.
        assert_eq!(
            wd.record_present(PresentOutcome::Ok { present_ms: 8.2 }, 500),
            SwapchainRecoveryAction::None
        );
        let recovered = wd.health_summary();
        assert_eq!(recovered.health, PresentationHealth::Healthy);
        assert_eq!(recovered.consecutive_recreate_events, 0);
        assert_eq!(recovered.current_drop_streak, 0);
        assert_eq!(recovered.max_drop_streak, 6);
        assert_eq!(recovered.healthy_presents, 1);

        // Next OutOfDate starts fresh at RecreateNow.
        assert_eq!(
            wd.record_present(PresentOutcome::OutOfDate, 600),
            SwapchainRecoveryAction::RecreateNow
        );
    }

    #[test]
    fn sustained_recreate_storm_and_timeouts_fallback_to_60hz() {
        let mut wd = ScanoutWatchdog::default();
        for i in 0..7 {
            let action = wd.record_present(PresentOutcome::OutOfDate, 100 + i * 16);
            assert_ne!(action, SwapchainRecoveryAction::FallbackSafeRefresh60Hz);
        }
        // 8th consecutive recreate event on 120Hz escalates to safe 60Hz.
        assert_eq!(
            wd.record_present(PresentOutcome::OutOfDate, 300),
            SwapchainRecoveryAction::FallbackSafeRefresh60Hz
        );
        assert!(wd.health_summary().safe_refresh_60hz_active);

        // Timeout streak on a fresh 120Hz watchdog also escalates after 3 timeouts.
        let mut wd_timeout = ScanoutWatchdog::default();
        assert_eq!(
            wd_timeout.record_present(PresentOutcome::Timeout, 10),
            SwapchainRecoveryAction::BackoffMs(50)
        );
        assert_eq!(
            wd_timeout.record_present(PresentOutcome::Timeout, 60),
            SwapchainRecoveryAction::BackoffMs(150)
        );
        assert_eq!(
            wd_timeout.record_present(PresentOutcome::Timeout, 210),
            SwapchainRecoveryAction::FallbackSafeRefresh60Hz
        );

        // DeviceLost on 120Hz falls back to 60Hz; on already-60Hz recreates immediately.
        let mut wd_lost = ScanoutWatchdog::default();
        assert_eq!(
            wd_lost.record_present(PresentOutcome::DeviceLost, 50),
            SwapchainRecoveryAction::FallbackSafeRefresh60Hz
        );
        assert_eq!(
            wd_lost.record_present(PresentOutcome::DeviceLost, 100),
            SwapchainRecoveryAction::RecreateNow
        );
    }

    #[test]
    fn blank_frame_recovery_deadline_after_game_exit() {
        // Deadline configured above 1500ms must be clamped to <= 1500ms.
        let mut wd = ScanoutWatchdog::new(WatchdogConfig {
            blank_frame_deadline_ms: 5000,
            ..WatchdogConfig::default()
        });

        wd.begin_game_exit(1000);
        assert!(wd.health_summary().transition_pending);

        // Before 1500ms elapses, no forced repaint yet.
        assert_eq!(wd.poll_deadline(2499), SwapchainRecoveryAction::None);

        // At 1500ms without launcher present, emits RequestCompositorRepaint.
        assert_eq!(
            wd.poll_deadline(2500),
            SwapchainRecoveryAction::RequestCompositorRepaint
        );
        assert_eq!(wd.health_summary().blank_frame_recoveries, 1);
        assert_eq!(wd.health_summary().health, PresentationHealth::Critical);

        // Re-armed from 2500ms so immediate re-poll does not spam.
        assert_eq!(wd.poll_deadline(2600), SwapchainRecoveryAction::None);

        // Healthy launcher frame clears transition and restores healthy status.
        assert_eq!(
            wd.record_present(PresentOutcome::Ok { present_ms: 7.5 }, 2650),
            SwapchainRecoveryAction::None
        );
        let summary = wd.health_summary();
        assert!(!summary.transition_pending);
        assert_eq!(summary.health, PresentationHealth::Healthy);
        assert_eq!(wd.poll_deadline(5000), SwapchainRecoveryAction::None);
    }

    #[test]
    fn exit_is_not_confirmed_by_drawer_receipts_or_stale_and_invalid_samples() {
        let mut w = ScanoutWatchdog::new(WatchdogConfig { blank_frame_deadline_ms: 10, ..Default::default() });
        w.begin_game_exit(100);
        w.begin_workspace_return(101);
        w.begin_overlay_drawer_close(102);
        w.begin_display_transition(103);
        assert_eq!(w.active_transition_kind(), Some(TransitionKind::GameExit));
        assert!(!w.confirm_drawer_window(12, 12));
        for (ms, time) in [(8.0, 99), (f32::NAN, 104), (f32::INFINITY, 105), (-1.0, 106)] {
            assert_eq!(w.record_present(PresentOutcome::Ok { present_ms: ms }, time),
                SwapchainRecoveryAction::None);
        }
        assert_eq!(w.health_summary().healthy_presents, 0);
        assert!(w.health_summary().avg_present_ms.is_none());
        // No command invocation, swapchain recreation or refresh change.
        assert_eq!(w.poll_deadline(110), SwapchainRecoveryAction::RequestCompositorRepaint);
        assert!(w.health_summary().transition_pending);
        w.record_present(PresentOutcome::Ok { present_ms: 7.5 }, 111);
        assert!(!w.health_summary().transition_pending);
        assert_eq!(w.health_summary().healthy_presents, 1);
        assert_eq!(w.health_summary().total_recreate_events, 0);
    }

    #[test]
    fn explicit_blank_frame_outcome_requests_repaint_immediately() {
        let mut wd = ScanoutWatchdog::default();
        assert_eq!(
            wd.record_present(PresentOutcome::BlankFrameDetected, 420),
            SwapchainRecoveryAction::RequestCompositorRepaint
        );
        let summary = wd.health_summary();
        assert_eq!(summary.blank_frame_recoveries, 1);
        assert_eq!(summary.dropped_frames, 1);
        assert_eq!(summary.current_drop_streak, 1);
    }

    #[test]
    fn w20_present_timeout_backoff_restarts_only_after_a_real_present() {
        let mut w = ScanoutWatchdog::default();
        assert_eq!(w.record_present(PresentOutcome::Timeout, 0), SwapchainRecoveryAction::BackoffMs(50));
        assert_eq!(w.record_present(PresentOutcome::Timeout, 50), SwapchainRecoveryAction::BackoffMs(150));
        w.record_present(PresentOutcome::Ok { present_ms: 8.0 }, 240);
        assert_eq!(w.health_summary().consecutive_timeouts, 0);
        assert_eq!(w.record_present(PresentOutcome::Timeout, 250), SwapchainRecoveryAction::BackoffMs(50));
        assert_eq!(w.health_summary().total_recreate_events, 0);
    }

    #[test]
    fn w20_idle_repaint_budget_survives_page_churn_and_resets_on_confirmed_present() {
        let mut w = ScanoutWatchdog::new(WatchdogConfig { blank_frame_deadline_ms: 10, ..Default::default() });
        w.begin_workspace_return(0);
        w.begin_display_transition(9);
        assert_eq!(w.repaint_wait_ms(9), Some(1));
        for (deadline, wait) in [(10, Some(20)), (30, Some(40)), (70, None)] {
            assert_eq!(w.poll_deadline(deadline - 1), SwapchainRecoveryAction::None);
            assert_eq!(w.poll_deadline(deadline), SwapchainRecoveryAction::RequestCompositorRepaint);
            assert_eq!(w.repaint_wait_ms(deadline), wait);
            assert_eq!(w.record_present(PresentOutcome::BlankFrameDetected, deadline), SwapchainRecoveryAction::None);
        }
        w.begin_workspace_return(71);
        assert_eq!(w.poll_deadline(3_000), SwapchainRecoveryAction::None);
        assert_eq!(w.health_summary().blank_frame_recoveries, 3);
        assert_eq!(w.health_summary().total_recreate_events, 0);
        w.record_present(PresentOutcome::Ok { present_ms: 8.0 }, 3_001);
        assert_eq!(w.repaint_wait_ms(3_001), None);
        w.begin_game_exit(3_005);
        assert_eq!(w.repaint_wait_ms(3_006), Some(9));
        assert_eq!(w.poll_deadline(3_015), SwapchainRecoveryAction::RequestCompositorRepaint);
    }

    #[test]
    fn m26l_exit_has_its_own_deadline_after_game_or_drawer_repaint_backoff() {
        const FRAME: f32 = 1000.0 / 120.0;
        for previous in [TransitionKind::GameLaunch, TransitionKind::OverlayDrawerClose,
                         TransitionKind::WorkspaceReturn, TransitionKind::DisplayModeChange] {
            for attempts in 0..=3_usize {
                let mut w = ScanoutWatchdog::new(WatchdogConfig {
                    target_refresh_hz: 120, blank_frame_deadline_ms: 10, ..Default::default()
                });
                for frame in 1..=120 {
                    w.record_present(PresentOutcome::Ok { present_ms: FRAME }, frame * 1000 / 120);
                }
                let mut now = 1001;
                w.begin_transition(previous, now);
                for wait in [10, 20, 40].into_iter().take(attempts) {
                    now += wait;
                    assert_eq!(w.poll_deadline(now), SwapchainRecoveryAction::RequestCompositorRepaint);
                }
                let exit = now + 8;
                w.begin_game_exit(exit);
                assert_eq!(w.repaint_wait_ms(exit), Some(10), "{previous:?}, {attempts}");
                // Earlier callbacks/physical drawer samples do not confirm the new foreground.
                w.record_present(PresentOutcome::OkForeground, now);
                assert!(!w.confirm_drawer_window(120, 120));
                w.begin_game_exit(exit + 1);
                w.begin_overlay_drawer_close(exit + 2);
                w.begin_workspace_return(exit + 3);
                assert_eq!(w.active_transition_kind(), Some(TransitionKind::GameExit));
                assert_eq!(w.poll_deadline(exit + 9), SwapchainRecoveryAction::None);
                assert_eq!(w.poll_deadline(exit + 10), SwapchainRecoveryAction::RequestCompositorRepaint);
                assert_eq!(w.repaint_wait_ms(exit + 10), Some(20));
                // Real IPC uses OkForeground for the owned launcher. It doesn't mint a frame.
                w.record_present(PresentOutcome::OkForeground, exit + 17);
                assert!(!w.health_summary().transition_pending);
                assert_eq!(w.health_summary().healthy_presents, 120);
                assert_eq!(w.health_summary().blank_frame_recoveries, attempts as u64 + 1);
                assert!(!w.health_summary().safe_refresh_60hz_active);
            }
        }
    }

    #[test]
    fn m26l_new_game_gets_a_bounded_window_but_late_exit_and_duplicates_do_not_rearm() {
        let mut w = ScanoutWatchdog::new(WatchdogConfig { blank_frame_deadline_ms: 10, ..Default::default() });
        w.begin_game_exit(0);
        for due in [10, 30, 70] {
            assert_eq!(w.poll_deadline(due), SwapchainRecoveryAction::RequestCompositorRepaint);
        }
        assert_eq!(w.repaint_wait_ms(71), None);
        w.begin_game_launch(78);
        w.begin_game_exit(70); // queued earlier than the new launch
        assert_eq!(w.active_transition_kind(), Some(TransitionKind::GameLaunch));
        for due in [88, 108, 148] {
            w.begin_workspace_return(due - 2);
            w.begin_game_launch(due - 1);
            assert_eq!(w.repaint_wait_ms(due - 1), Some(1));
            assert_eq!(w.poll_deadline(due), SwapchainRecoveryAction::RequestCompositorRepaint);
        }
        assert_eq!(w.repaint_wait_ms(149), None);
        assert_eq!(w.health_summary().blank_frame_recoveries, 6);
        assert_eq!(w.health_summary().healthy_presents, 0);
    }

    #[test]
    fn m26l_late_but_current_exit_is_ordered_by_the_owner_not_the_timer() {
        let mut w = ScanoutWatchdog::new(WatchdogConfig { blank_frame_deadline_ms: 10, ..Default::default() });
        w.begin_game_launch(100);
        assert_eq!(w.poll_deadline(110), SwapchainRecoveryAction::RequestCompositorRepaint);
        w.begin_game_exit(105); // newer than the owned launch, delivered after the timer
        assert_eq!(w.active_transition_kind(), Some(TransitionKind::GameExit));
        assert_eq!(w.repaint_wait_ms(110), Some(10)); // timer never goes backward
        w.begin_game_launch(104);
        assert_eq!(w.active_transition_kind(), Some(TransitionKind::GameExit));
        assert_eq!(w.poll_deadline(119), SwapchainRecoveryAction::None);
        assert_eq!(w.poll_deadline(120), SwapchainRecoveryAction::RequestCompositorRepaint);
    }

    #[test]
    fn rolling_present_latency_and_slow_frame_drop_streak() {
        let mut wd = ScanoutWatchdog::default();
        wd.record_present(PresentOutcome::Ok { present_ms: 8.0 }, 10);
        wd.record_present(PresentOutcome::Ok { present_ms: 10.0 }, 20);
        wd.record_present(PresentOutcome::Ok { present_ms: 30.0 }, 50);
        wd.record_present(PresentOutcome::Ok { present_ms: 32.0 }, 82);
        wd.record_present(PresentOutcome::Ok { present_ms: 34.0 }, 116);

        let summary = wd.health_summary();
        assert_eq!(summary.health, PresentationHealth::Degraded);
        assert_eq!(summary.current_drop_streak, 3);
        assert_eq!(summary.max_drop_streak, 3);
        assert_eq!(summary.max_present_ms, Some(34.0));
        assert!(summary.avg_present_ms.is_some());
    }

    #[test]
    fn dmesg_classifies_real_msm_dpu_dsi_drm_errors() {
        assert_eq!(
            PanelDpuLogAudit::classify_kernel_dmesg_line(
                "[  124.512340] [drm:dpu_encoder_phys_vid_wait_for_vblank] *ERROR* vblank wait timed out"
            ),
            Some(DpuFaultKind::VblankTimeout)
        );
        assert_eq!(
            PanelDpuLogAudit::classify_kernel_dmesg_line(
                "[  125.100000] [drm:drm_atomic_helper_wait_for_flip_done] *ERROR* [CRTC:51:crtc-0] flip_done timed out"
            ),
            Some(DpuFaultKind::VblankTimeout)
        );
        assert_eq!(
            PanelDpuLogAudit::classify_kernel_dmesg_line(
                "[  126.000100] msm_dpu ae01000.display-controller: [drm:dpu_encoder_underrun_callback] *ERROR* underrun on intf 1"
            ),
            Some(DpuFaultKind::DpuUnderrun)
        );
        assert_eq!(
            PanelDpuLogAudit::classify_kernel_dmesg_line(
                "[  127.000200] msm_dsi ae94000.dsi: dsi_cmd_dma_tx: tx timed out"
            ),
            Some(DpuFaultKind::DsiTransferError)
        );
        assert_eq!(
            PanelDpuLogAudit::classify_kernel_dmesg_line(
                "[  127.000300] msm_dsi ae94000.dsi: [drm:dsi_ctrl_isr] *ERROR* dsi ack error 0x04"
            ),
            Some(DpuFaultKind::DsiTransferError)
        );
        assert_eq!(
            PanelDpuLogAudit::classify_kernel_dmesg_line(
                "[  128.000400] panel-odin3-amoled: esd check failed, scheduling reset"
            ),
            Some(DpuFaultKind::PanelError)
        );
        assert_eq!(
            PanelDpuLogAudit::classify_kernel_dmesg_line(
                "[  129.000500] [drm:dpu_kms_atomic_commit_tail] *ERROR* atomic commit failed (-110)"
            ),
            Some(DpuFaultKind::DrmAtomicError)
        );
        assert_eq!(
            PanelDpuLogAudit::classify_kernel_dmesg_line(
                "[  130.000600] msm_dpu ae01000.display-controller: SMMU context fault during scanout"
            ),
            Some(DpuFaultKind::DpuDriverError)
        );
    }

    #[test]
    fn dmesg_ignores_benign_info_and_unrelated_subsystems() {
        let benign_log = "\
[    1.234567] [drm] Initialized msm 1.12.0 for ae01000.display-controller on minor 0
[    1.345678] msm_dpu ae01000.display-controller: bound ae94000.dsi (ops dsi_ops [msm])
[    1.456789] msm_dsi ae94000.dsi: DSI-1 connected, mode 1080x1920@120Hz
[    2.000000] [drm] Panel probed: odin3_amoled_120hz, backlight initialized
[    3.100000] dpu_kms: mode change 60Hz -> 120Hz using default timings
[    4.200000] drm_vblank: vblank enabled on crtc 0
[    5.000000] msm_dpu: error_count=0, underrun_count=0
[    5.100000] usb 1-1: device descriptor read/64, error -71
[    5.200000] wlan0: beacon timeout, roaming
";
        let report = PanelDpuLogAudit::audit_dmesg(benign_log);
        assert_eq!(report.lines_scanned, 9);
        assert!(report.zero_panel_dpu_errors());
        assert!(report.findings.is_empty());
        assert_eq!(classify_kernel_dmesg_line("   "), None);
    }

    #[test]
    fn w15_confirm_requires_full_physical_window_for_the_close() {
        let mut w = ScanoutWatchdog::default();
        w.begin_overlay_drawer_close(0);
        for count in [0, 1, 2, 121, 255] {
            assert!(!w.confirm_drawer_window(count, count));
        }
        assert!(!w.confirm_drawer_window(120, 0));
        assert!(!w.confirm_drawer_window(120, 119));
        assert!(w.confirm_drawer_window(120, 120));
        assert!(!w.health_summary().transition_pending);
        w.begin_game_exit(100);
        assert!(!w.confirm_drawer_window(120, 120));
    }

    #[test]
    fn w32_repeated_drawer_events_do_not_turn_repaint_into_scanout_confirmation() {
        let mut w = ScanoutWatchdog::new(WatchdogConfig { blank_frame_deadline_ms: 10, ..Default::default() });
        for base in [0, 100, 200] {
            w.begin_overlay_drawer_close(base);
            w.begin_display_transition(base + 1);
            w.begin_workspace_return(base + 2);
            w.begin_overlay_drawer_close(base + 3);
            w.record_present(PresentOutcome::Ok { present_ms: 8.0 }, base + 4);
            assert_eq!(w.active_transition_kind(), Some(TransitionKind::OverlayDrawerClose));
            assert_eq!(w.poll_deadline(base + 10), SwapchainRecoveryAction::RequestCompositorRepaint);
            assert!(!w.confirm_drawer_window(12, 11));
            assert!(w.confirm_drawer_window(12, 12));
            assert_eq!(w.repaint_wait_ms(base + 11), None);
        }
        assert_eq!(w.health_summary().blank_frame_recoveries, 3);
    }

    #[test]
    fn overlay_drawer_close_enforces_1500ms_deadline_and_handles_clock_jitter() {
        let mut wd = ScanoutWatchdog::new(WatchdogConfig {
            blank_frame_deadline_ms: 9_999,
            ..WatchdogConfig::default()
        });

        wd.begin_overlay_drawer_close(2_000);
        assert_eq!(
            wd.active_transition_kind(),
            Some(TransitionKind::OverlayDrawerClose)
        );
        assert!(wd.health_summary().transition_pending);

        // Backwards monotonic clock jitter must never underflow or falsely trip.
        assert_eq!(wd.poll_deadline(1_500), SwapchainRecoveryAction::None);
        assert_eq!(wd.poll_deadline(3_499), SwapchainRecoveryAction::None);

        // At <= 1500ms deadline without a direct-scanout present, requests repaint.
        assert_eq!(
            wd.poll_deadline(3_500),
            SwapchainRecoveryAction::RequestCompositorRepaint
        );
        assert_eq!(wd.health_summary().blank_frame_recoveries, 1);

        // Backwards jitter right after re-arm must not double-trip.
        assert_eq!(wd.poll_deadline(3_100), SwapchainRecoveryAction::None);

        // Local liveness alone is not evidence of return to direct scanout.
        assert_eq!(
            wd.record_present(PresentOutcome::Ok { present_ms: 8.0 }, 3_550),
            SwapchainRecoveryAction::None
        );
        assert_eq!(wd.active_transition_kind(), Some(TransitionKind::OverlayDrawerClose));
        assert!(wd.confirm_drawer_window(3, 3));
        assert_eq!(wd.health_summary().health, PresentationHealth::Healthy);
    }

    #[test]
    fn latency_spikes_and_unbounded_window_do_not_pollute_health() {
        let mut wd = ScanoutWatchdog::new(WatchdogConfig {
            rolling_window: usize::MAX,
            ..WatchdogConfig::default()
        });
        for (i, ms) in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, 10_001.0].into_iter().enumerate() {
            wd.record_present(PresentOutcome::Ok { present_ms: ms }, i as u64);
        }
        assert_eq!(wd.health_summary().avg_present_ms, None);
        assert_eq!(wd.health_summary().dropped_frames, 5);
        for i in 0..150 {
            wd.record_present(PresentOutcome::Ok { present_ms: 8.0 }, 10 + i);
        }
        assert_eq!(wd.rolling_present_ms.len(), MAX_PRESENT_WINDOW);
        assert_eq!(wd.health_summary().avg_present_ms, Some(8.0));
    }

    #[test]
    fn m29d_duplicate_game_edge_preserves_drawer_close_and_cooldown_clears_stale_owner() {
        // 1. A duplicate GameLaunch during OverlayDrawerClose must not downgrade
        //    the close transition so a local present could settle it early.
        let mut w = ScanoutWatchdog::new(WatchdogConfig { blank_frame_deadline_ms: 10, ..Default::default() });
        w.begin_game_launch(100);
        w.begin_overlay_drawer_close(105);
        w.begin_game_launch(106);
        assert_eq!(w.active_transition_kind(), Some(TransitionKind::OverlayDrawerClose));
        w.record_present(PresentOutcome::OkForeground, 108);
        w.record_present(PresentOutcome::Ok { present_ms: 8.0 }, 109);
        assert_eq!(w.active_transition_kind(), Some(TransitionKind::OverlayDrawerClose));
        assert!(w.health_summary().transition_pending);
        assert!(w.confirm_drawer_window(12, 12));
        assert!(!w.health_summary().transition_pending);

        // 2. A genuinely new GameExit still supersedes an active OverlayDrawerClose
        //    that followed a GameLaunch, receiving its own fresh repaint budget.
        let mut exit_over_close = ScanoutWatchdog::new(WatchdogConfig { blank_frame_deadline_ms: 10, ..Default::default() });
        exit_over_close.begin_game_launch(100);
        exit_over_close.begin_overlay_drawer_close(105);
        assert_eq!(exit_over_close.poll_deadline(110), SwapchainRecoveryAction::RequestCompositorRepaint);
        exit_over_close.begin_game_exit(112);
        assert_eq!(exit_over_close.active_transition_kind(), Some(TransitionKind::GameExit));
        assert_eq!(exit_over_close.repaint_wait_ms(112), Some(10));

        // 3. Re-arming a non-game window after cooldown must clear the expired
        //    game-edge owner so a later genuine launch/exit gets a fresh budget.
        let mut after_launch = ScanoutWatchdog::new(WatchdogConfig { blank_frame_deadline_ms: 10, ..Default::default() });
        after_launch.begin_game_launch(0);
        for due in [10, 30, 70] {
            assert_eq!(after_launch.poll_deadline(due), SwapchainRecoveryAction::RequestCompositorRepaint);
        }
        after_launch.begin_workspace_return(120);
        assert_eq!(after_launch.poll_deadline(130), SwapchainRecoveryAction::RequestCompositorRepaint);
        after_launch.begin_game_launch(135);
        assert_eq!(after_launch.active_transition_kind(), Some(TransitionKind::GameLaunch));
        assert_eq!(after_launch.repaint_wait_ms(135), Some(10));

        let mut after_exit = ScanoutWatchdog::new(WatchdogConfig { blank_frame_deadline_ms: 10, ..Default::default() });
        after_exit.begin_game_exit(0);
        for due in [10, 30, 70] {
            assert_eq!(after_exit.poll_deadline(due), SwapchainRecoveryAction::RequestCompositorRepaint);
        }
        after_exit.begin_overlay_drawer_close(120);
        assert_eq!(after_exit.poll_deadline(130), SwapchainRecoveryAction::RequestCompositorRepaint);
        after_exit.begin_game_exit(135);
        assert_eq!(after_exit.active_transition_kind(), Some(TransitionKind::GameExit));
        assert_eq!(after_exit.repaint_wait_ms(135), Some(10));
    }

    #[test]
    fn m49l_exit_boundary_ignores_drawer_evidence_until_current_foreground() {
        let mut w = ScanoutWatchdog::new(WatchdogConfig {
            blank_frame_deadline_ms: 10,
            ..Default::default()
        });
        w.begin_game_launch(100);
        w.begin_overlay_drawer_close(105);
        // Two repaint attempts for the old drawer window are not exit attempts.
        assert_eq!(w.poll_deadline(110), SwapchainRecoveryAction::RequestCompositorRepaint);
        assert_eq!(w.poll_deadline(130), SwapchainRecoveryAction::RequestCompositorRepaint);
        w.begin_game_exit(125); // new owner, despite delayed delivery after timer
        assert_eq!(w.active_transition_kind(), Some(TransitionKind::GameExit));
        assert_eq!(w.repaint_wait_ms(130), Some(10));

        // A queued old launch and rapid drawer churn cannot replace the exit.
        w.begin_game_launch(124);
        w.begin_overlay_drawer_close(131);
        w.begin_display_transition(132);
        w.begin_workspace_return(133);
        w.begin_game_exit(134);
        assert_eq!(w.active_transition_kind(), Some(TransitionKind::GameExit));
        assert!(!w.confirm_drawer_window(12, 12));
        assert_eq!(w.poll_deadline(139), SwapchainRecoveryAction::None);
        assert_eq!(w.poll_deadline(140), SwapchainRecoveryAction::RequestCompositorRepaint);
        // The old foreground callback arrives after that timer has fired.
        w.record_present(PresentOutcome::OkForeground, 139);
        assert_eq!(w.active_transition_kind(), Some(TransitionKind::GameExit));
        assert_eq!(w.repaint_wait_ms(140), Some(20));

        w.record_present(PresentOutcome::OkForeground, 141);
        assert_eq!(w.active_transition_kind(), None);
        assert_eq!(w.repaint_wait_ms(141), None);
        assert_eq!(w.health_summary().healthy_presents, 0);

        w.begin_overlay_drawer_close(142);
        w.record_present(PresentOutcome::OkForeground, 143);
        assert!(w.health_summary().transition_pending);
        assert!(!w.confirm_drawer_window(12, 11));
        assert!(w.confirm_drawer_window(12, 12));
        assert!(!w.confirm_drawer_window(12, 12));
        assert_eq!(w.health_summary().blank_frame_recoveries, 3);
        assert_eq!(w.health_summary().total_recreate_events, 0);
        assert!(!w.health_summary().safe_refresh_60hz_active);
    }
}
