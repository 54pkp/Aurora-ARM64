//! Stage 4 Performance — Smart Idle Repaint Coalescer & Zero-Spin 120Hz Frame Pacer.
//!
//! Keeps 120 Hz (8.33 ms) smooth animation during interaction while dropping
//! immediately to 0% idle CPU (`RepaintPlan::WaitForEvent` or the next clock
//! minute boundary <= 60_000 ms) with zero spin-loops, coalesced background
//! telemetry wakeups, and zero-allocation rolling frametime jitter metrics.

#![allow(dead_code)]

use std::time::Duration;

/// Target frame interval for a 120 Hz panel (`1_000_000 / 120 = 8333.33 us`).
pub const FRAME_INTERVAL_120HZ_US: u64 = 8_333;
/// Target frame interval for a 60 Hz panel (`1_000_000 / 60 = 16666.67 us`).
pub const FRAME_INTERVAL_60HZ_US: u64 = 16_667;
/// Default minimum coalesce window for background telemetry/network wakeups
/// when the UI is otherwise idle (caps background redraws at <= 4 Hz).
pub const DEFAULT_TELEMETRY_COALESCE_MS: u64 = 250;
/// Maximum sleep interval when waiting for the top-bar clock minute rollover.
pub const MAX_CLOCK_BOUNDARY_MS: u64 = 60_000;
/// Default fallback delay when a toast is visible without an explicit expiry.
pub const DEFAULT_TOAST_REPAINT_MS: u64 = 1_000;
/// Fixed ring-buffer capacity for rolling frametime jitter metrics.
/// Stored inline in `FramePacerState` for zero heap allocations per frame.
pub const METRICS_WINDOW: usize = 128;

/// Reason a Big Picture frame may need a subsequent repaint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RepaintReason {
    UserInput,
    ActiveAnimation,
    ScrollMomentum,
    LiveDownloadOrVideo,
    ClockMinuteBoundary,
    TelemetryTick,
    ToastVisible,
}

impl RepaintReason {
    const fn bit(self) -> u8 {
        match self {
            Self::UserInput => 1 << 0,
            Self::ActiveAnimation => 1 << 1,
            Self::ScrollMomentum => 1 << 2,
            Self::LiveDownloadOrVideo => 1 << 3,
            Self::ClockMinuteBoundary => 1 << 4,
            Self::TelemetryTick => 1 << 5,
            Self::ToastVisible => 1 << 6,
        }
    }

    /// Returns `true` when this reason requires continuous panel-rate pacing
    /// (120 Hz or 60 Hz) rather than idle sleep or coalesced timers.
    pub const fn requires_immediate_frame(self) -> bool {
        matches!(
            self,
            Self::UserInput
                | Self::ActiveAnimation
                | Self::ScrollMomentum
                | Self::LiveDownloadOrVideo
        )
    }
}

/// Zero-allocation bitset of `RepaintReason` flags for a single frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RepaintReasons(u8);

impl RepaintReasons {
    const IMMEDIATE_MASK: u8 = RepaintReason::UserInput.bit()
        | RepaintReason::ActiveAnimation.bit()
        | RepaintReason::ScrollMomentum.bit()
        | RepaintReason::LiveDownloadOrVideo.bit();

    pub const fn empty() -> Self {
        Self(0)
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn insert(&mut self, reason: RepaintReason) {
        self.0 |= reason.bit();
    }

    pub const fn contains(self, reason: RepaintReason) -> bool {
        (self.0 & reason.bit()) != 0
    }

    pub const fn has_immediate(self) -> bool {
        (self.0 & Self::IMMEDIATE_MASK) != 0
    }

    pub fn clear(&mut self) {
        self.0 = 0;
    }
}

/// Active display refresh mode used to compute frame budgets and drop counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PanelRefreshMode {
    #[default]
    Hz120,
    Hz60,
}

impl PanelRefreshMode {
    /// Exact target frame interval in microseconds (`8333` at 120 Hz, `16667` at 60 Hz).
    pub const fn target_frame_interval_us(self) -> u64 {
        match self {
            Self::Hz120 => FRAME_INTERVAL_120HZ_US,
            Self::Hz60 => FRAME_INTERVAL_60HZ_US,
        }
    }

    /// Target frame interval as a `Duration`.
    pub const fn target_frame_duration(self) -> Duration {
        Duration::from_micros(self.target_frame_interval_us())
    }

    /// Nominal refresh rate in Hertz.
    pub const fn hz(self) -> u32 {
        match self {
            Self::Hz120 => 120,
            Self::Hz60 => 60,
        }
    }

    /// Map a detected display refresh rate (Hz) to the closest supported pacer mode.
    pub const fn from_hz(hz: u32) -> Self {
        if hz >= 90 { Self::Hz120 } else { Self::Hz60 }
    }

    /// Returns `true` when `frametime_us` strictly exceeds this mode's frame budget.
    pub const fn is_frame_dropped(self, frametime_us: u64) -> bool {
        frametime_us > self.target_frame_interval_us()
    }

    /// Remaining pacing sleep budget in microseconds after spending `render_us`
    /// rendering the current frame (saturates at `0` when over budget).
    pub const fn sleep_budget_us(self, render_us: u64) -> u64 {
        self.target_frame_interval_us().saturating_sub(render_us)
    }
}

/// Repaint schedule emitted at the end of a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RepaintPlan {
    /// Render again on the next VSync (active interaction/animation/video).
    ImmediateNextFrame,
    /// Sleep until at least the specified number of milliseconds have elapsed.
    AfterDurationMs(u64),
    /// Sleep indefinitely at 0% CPU until an OS, input, or external event arrives.
    WaitForEvent,
}

impl RepaintPlan {
    /// Apply this repaint plan to an `egui::Context`.
    pub fn apply(self, ctx: &egui::Context) {
        match self {
            Self::ImmediateNextFrame => ctx.request_repaint(),
            Self::AfterDurationMs(ms) => {
                ctx.request_repaint_after(Duration::from_millis(ms.max(1)));
            }
            Self::WaitForEvent => {}
        }
    }

    pub const fn is_immediate(self) -> bool {
        matches!(self, Self::ImmediateNextFrame)
    }

    pub const fn is_wait_for_event(self) -> bool {
        matches!(self, Self::WaitForEvent)
    }
}

/// Rolling frametime jitter summary computed without heap allocation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JitterMetrics {
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    /// Total frames recorded that exceeded the active frame budget at record time.
    pub dropped_frames: u64,
    /// Frames currently in the rolling ring buffer exceeding the current mode's budget.
    pub window_dropped_frames: usize,
    /// Number of valid samples currently stored in the ring buffer (`<= METRICS_WINDOW`).
    pub sample_count: usize,
    /// Total frames recorded since creation or last `reset_metrics()`.
    pub total_frames: u64,
}

/// Stateful frame pacer, idle repaint coalescer, and zero-alloc jitter tracker.
#[derive(Clone, Debug)]
pub struct FramePacerState {
    refresh_mode: PanelRefreshMode,
    telemetry_coalesce_ms: u64,
    last_telemetry_paint_ms: Option<u64>,
    pending_telemetry: bool,
    active_reasons: RepaintReasons,
    clock_boundary_ms: Option<u64>,
    toast_remaining_ms: Option<u64>,
    ring: [u64; METRICS_WINDOW],
    ring_head: usize,
    ring_len: usize,
    total_frames: u64,
    dropped_frames: u64,
}

impl Default for FramePacerState {
    fn default() -> Self {
        Self::new(PanelRefreshMode::Hz120)
    }
}

impl FramePacerState {
    /// Construct a new pacer for the given panel refresh mode.
    pub const fn new(refresh_mode: PanelRefreshMode) -> Self {
        Self {
            refresh_mode,
            telemetry_coalesce_ms: DEFAULT_TELEMETRY_COALESCE_MS,
            last_telemetry_paint_ms: None,
            pending_telemetry: false,
            active_reasons: RepaintReasons::empty(),
            clock_boundary_ms: None,
            toast_remaining_ms: None,
            ring: [0; METRICS_WINDOW],
            ring_head: 0,
            ring_len: 0,
            total_frames: 0,
            dropped_frames: 0,
        }
    }

    /// Builder helper to override the idle telemetry coalesce window (in ms).
    pub const fn with_telemetry_coalesce_ms(mut self, coalesce_ms: u64) -> Self {
        self.telemetry_coalesce_ms = if coalesce_ms == 0 { 1 } else { coalesce_ms };
        self
    }

    pub const fn refresh_mode(&self) -> PanelRefreshMode {
        self.refresh_mode
    }

    pub fn set_refresh_mode(&mut self, mode: PanelRefreshMode) {
        self.refresh_mode = mode;
    }

    /// Exact target frame interval in microseconds (`8333` at 120 Hz, `16667` at 60 Hz).
    pub const fn target_frame_interval_us(&self) -> u64 {
        self.refresh_mode.target_frame_interval_us()
    }

    pub const fn telemetry_coalesce_ms(&self) -> u64 {
        self.telemetry_coalesce_ms
    }

    pub fn set_telemetry_coalesce_ms(&mut self, coalesce_ms: u64) {
        self.telemetry_coalesce_ms = coalesce_ms.max(1);
    }

    /// Returns `true` when no immediate (interaction/animation/scroll/video)
    /// repaint reason is active for the current frame.
    pub const fn is_idle(&self) -> bool {
        !self.active_reasons.has_immediate()
    }

    /// Returns `true` when a background telemetry tick is coalesced and awaiting
    /// the next coalesce window edge.
    pub const fn has_pending_telemetry(&self) -> bool {
        self.pending_telemetry
    }

    /// Remaining frame pacing sleep duration for the active 60/120 Hz mode
    /// after spending `render_us` microseconds on the current frame.
    pub const fn pacing_sleep_duration(&self, render_us: u64) -> Duration {
        Duration::from_micros(self.refresh_mode.sleep_budget_us(render_us))
    }

    /// Clear any deferred telemetry wakeup (e.g. when entering deep idle or suspend).
    pub fn clear_pending_telemetry(&mut self) {
        self.pending_telemetry = false;
    }

    /// Reset per-frame repaint reasons at the start of a new frame.
    ///
    /// Preserves telemetry coalescing timestamps and the rolling jitter buffer.
    pub fn begin_frame(&mut self) {
        self.active_reasons.clear();
        self.clock_boundary_ms = None;
        self.toast_remaining_ms = None;
    }

    /// Record a repaint reason observed during the current frame.
    pub fn mark_reason(&mut self, reason: RepaintReason) {
        self.active_reasons.insert(reason);
    }

    /// Schedule a top-bar clock rollover wakeup at the next minute boundary
    /// (clamped strictly to `1..=60_000` ms). Multiple calls within the same
    /// frame retain the earliest deadline.
    pub fn set_clock_boundary_ms(&mut self, ms_until_next_minute: u64) {
        self.active_reasons.insert(RepaintReason::ClockMinuteBoundary);
        let clamped = ms_until_next_minute.clamp(1, MAX_CLOCK_BOUNDARY_MS);
        self.clock_boundary_ms = Some(min_opt(self.clock_boundary_ms, clamped));
    }

    /// Schedule a wakeup for when an active toast notification should dismiss.
    /// Multiple calls within the same frame retain the earliest expiry.
    pub fn set_toast_remaining_ms(&mut self, remaining_ms: u64) {
        self.active_reasons.insert(RepaintReason::ToastVisible);
        let clamped = remaining_ms.max(1);
        self.toast_remaining_ms = Some(min_opt(self.toast_remaining_ms, clamped));
    }

    /// Coalesce a background telemetry or network wakeup arriving outside an
    /// active animation frame.
    ///
    /// Returns `RepaintPlan::ImmediateNextFrame` only when at least
    /// `telemetry_coalesce_ms` has elapsed since the previous telemetry paint;
    /// otherwise returns `RepaintPlan::AfterDurationMs(remaining)` so bursty
    /// background polling never wakes the GPU at 120 Hz.
    pub fn request_telemetry_wakeup(&mut self, now_ms: u64) -> RepaintPlan {
        match self.last_telemetry_paint_ms {
            None => {
                self.last_telemetry_paint_ms = Some(now_ms);
                self.pending_telemetry = false;
                RepaintPlan::ImmediateNextFrame
            }
            Some(last) if now_ms < last => {
                // Guard against non-monotonic clock jump without spinning or stalling.
                self.last_telemetry_paint_ms = Some(now_ms);
                self.pending_telemetry = true;
                RepaintPlan::AfterDurationMs(self.telemetry_coalesce_ms.max(1))
            }
            Some(last) => {
                let elapsed = now_ms.saturating_sub(last);
                if elapsed >= self.telemetry_coalesce_ms {
                    self.last_telemetry_paint_ms = Some(now_ms);
                    self.pending_telemetry = false;
                    RepaintPlan::ImmediateNextFrame
                } else {
                    self.pending_telemetry = true;
                    let wait = self.telemetry_coalesce_ms.saturating_sub(elapsed).max(1);
                    RepaintPlan::AfterDurationMs(wait)
                }
            }
        }
    }

    /// Compute the optimal repaint plan for the current frame at monotonic time
    /// `now_ms` (milliseconds).
    ///
    /// - Active interaction, animation, scroll momentum, or live video/download
    ///   returns `RepaintPlan::ImmediateNextFrame` (and lets any pending
    ///   telemetry piggyback on the frame for free).
    /// - Otherwise, the pacer settles immediately to idle: coalescing any
    ///   in-window telemetry ticks, honoring toast expiry or clock minute
    ///   boundaries (`<= 60_000` ms), or returning `RepaintPlan::WaitForEvent`.
    pub fn plan_repaint(&mut self, now_ms: u64) -> RepaintPlan {
        if self.active_reasons.has_immediate() {
            if self.pending_telemetry || self.active_reasons.contains(RepaintReason::TelemetryTick) {
                self.last_telemetry_paint_ms = Some(now_ms);
                self.pending_telemetry = false;
            }
            return RepaintPlan::ImmediateNextFrame;
        }

        let mut min_delay_ms: Option<u64> = None;

        if self.active_reasons.contains(RepaintReason::TelemetryTick) || self.pending_telemetry {
            match self.last_telemetry_paint_ms {
                None => {
                    // First telemetry paint after idle: satisfied by this frame.
                    self.last_telemetry_paint_ms = Some(now_ms);
                    self.pending_telemetry = false;
                }
                Some(last) if now_ms < last => {
                    // Non-monotonic clock jump: re-anchor and defer by one coalesce window.
                    self.last_telemetry_paint_ms = Some(now_ms);
                    self.pending_telemetry = true;
                    min_delay_ms = Some(min_opt(min_delay_ms, self.telemetry_coalesce_ms.max(1)));
                }
                Some(last) => {
                    let elapsed = now_ms.saturating_sub(last);
                    if elapsed >= self.telemetry_coalesce_ms {
                        // Coalesce window expired: satisfied by this frame.
                        self.last_telemetry_paint_ms = Some(now_ms);
                        self.pending_telemetry = false;
                    } else {
                        // Still inside the coalesce window: defer to window edge.
                        self.pending_telemetry = true;
                        let wait = self.telemetry_coalesce_ms.saturating_sub(elapsed).max(1);
                        min_delay_ms = Some(min_opt(min_delay_ms, wait));
                    }
                }
            }
        }

        if self.active_reasons.contains(RepaintReason::ToastVisible) {
            let toast_ms = self
                .toast_remaining_ms
                .unwrap_or(DEFAULT_TOAST_REPAINT_MS)
                .max(1);
            min_delay_ms = Some(min_opt(min_delay_ms, toast_ms));
        }

        if self.active_reasons.contains(RepaintReason::ClockMinuteBoundary) {
            let clock_ms = self
                .clock_boundary_ms
                .unwrap_or(MAX_CLOCK_BOUNDARY_MS)
                .clamp(1, MAX_CLOCK_BOUNDARY_MS);
            min_delay_ms = Some(min_opt(min_delay_ms, clock_ms));
        }

        match min_delay_ms {
            Some(ms) => RepaintPlan::AfterDurationMs(ms.max(1)),
            None => RepaintPlan::WaitForEvent,
        }
    }

    /// Convenience helper that resets frame reasons, marks every reason in
    /// `reasons`, and computes the resulting `RepaintPlan` without allocating.
    pub fn plan_repaint_for(&mut self, reasons: &[RepaintReason], now_ms: u64) -> RepaintPlan {
        self.begin_frame();
        for &reason in reasons {
            self.mark_reason(reason);
        }
        self.plan_repaint(now_ms)
    }

    /// Record an active frame's render/present duration in microseconds into
    /// the fixed-size ring buffer (zero heap allocations).
    ///
    /// Increments `dropped_frames` whenever `frametime_us` exceeds the active
    /// `PanelRefreshMode::target_frame_interval_us()`.
    pub fn record_frame_time_us(&mut self, frametime_us: u64) {
        self.ring[self.ring_head] = frametime_us;
        self.ring_head = (self.ring_head + 1) % METRICS_WINDOW;
        if self.ring_len < METRICS_WINDOW {
            self.ring_len += 1;
        }
        self.total_frames = self.total_frames.saturating_add(1);
        if frametime_us > self.refresh_mode.target_frame_interval_us() {
            self.dropped_frames = self.dropped_frames.saturating_add(1);
        }
    }

    /// Record an active frame's `Duration` into the rolling jitter ring buffer.
    pub fn record_frame_duration(&mut self, duration: Duration) {
        let us = u64::try_from(duration.as_micros()).unwrap_or(u64::MAX);
        self.record_frame_time_us(us);
    }

    /// Compute rolling p50/p95/p99 frametime percentiles and drop counts using
    /// a stack-allocated scratch buffer (zero heap allocations).
    pub fn metrics(&self) -> JitterMetrics {
        if self.ring_len == 0 {
            return JitterMetrics {
                dropped_frames: self.dropped_frames,
                total_frames: self.total_frames,
                ..JitterMetrics::default()
            };
        }

        let mut scratch = [0u64; METRICS_WINDOW];
        let active = &mut scratch[..self.ring_len];
        active.copy_from_slice(&self.ring[..self.ring_len]);
        active.sort_unstable();

        let budget_us = self.refresh_mode.target_frame_interval_us();
        let window_dropped_frames = active.iter().filter(|&&us| us > budget_us).count();

        JitterMetrics {
            p50_us: percentile_sorted(active, 50),
            p95_us: percentile_sorted(active, 95),
            p99_us: percentile_sorted(active, 99),
            dropped_frames: self.dropped_frames,
            window_dropped_frames,
            sample_count: self.ring_len,
            total_frames: self.total_frames,
        }
    }

    /// Clear the rolling frametime ring buffer and frame/drop counters.
    pub fn reset_metrics(&mut self) {
        self.ring = [0; METRICS_WINDOW];
        self.ring_head = 0;
        self.ring_len = 0;
        self.total_frames = 0;
        self.dropped_frames = 0;
    }
}

#[inline]
fn min_opt(current: Option<u64>, candidate: u64) -> u64 {
    match current {
        Some(existing) => existing.min(candidate),
        None => candidate,
    }
}

/// Nearest-rank percentile over a non-empty, ascending-sorted slice.
#[inline]
fn percentile_sorted(sorted: &[u64], pct: usize) -> u64 {
    debug_assert!(!sorted.is_empty());
    let len = sorted.len();
    let rank = (len * pct).div_ceil(100);
    let idx = rank.saturating_sub(1).min(len - 1);
    sorted[idx]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_animation_and_interaction_pace_at_120hz() {
        let mut pacer = FramePacerState::new(PanelRefreshMode::Hz120);
        assert_eq!(pacer.target_frame_interval_us(), 8_333);
        assert_eq!(pacer.refresh_mode().hz(), 120);
        assert_eq!(
            pacer.refresh_mode().target_frame_duration(),
            Duration::from_micros(8_333)
        );

        for reason in [
            RepaintReason::UserInput,
            RepaintReason::ActiveAnimation,
            RepaintReason::ScrollMomentum,
            RepaintReason::LiveDownloadOrVideo,
        ] {
            let plan = pacer.plan_repaint_for(&[reason], 1_000);
            assert_eq!(
                plan,
                RepaintPlan::ImmediateNextFrame,
                "reason {reason:?} should request immediate next frame"
            );
            assert!(plan.is_immediate());
            assert!(!plan.is_wait_for_event());
        }
    }

    #[test]
    fn immediate_settle_to_idle_wait_for_event_and_clock_boundary() {
        let mut pacer = FramePacerState::new(PanelRefreshMode::Hz120);

        // Frame 1: active scroll momentum -> immediate 120Hz cadence.
        assert_eq!(
            pacer.plan_repaint_for(&[RepaintReason::ScrollMomentum], 1_000),
            RepaintPlan::ImmediateNextFrame
        );

        // Frame 2: scroll settled, no timers -> immediately WaitForEvent (0% idle CPU).
        pacer.begin_frame();
        let idle_plan = pacer.plan_repaint(1_008);
        assert_eq!(idle_plan, RepaintPlan::WaitForEvent);
        assert!(idle_plan.is_wait_for_event());

        // Frame 3: idle with top-bar clock minute boundary -> sleeps until rollover (<= 60_000 ms).
        pacer.begin_frame();
        pacer.set_clock_boundary_ms(37_500);
        assert_eq!(
            pacer.plan_repaint(1_016),
            RepaintPlan::AfterDurationMs(37_500)
        );

        // Clock boundary is strictly clamped to 1..=60_000 ms (no 0ms spin, no >60s drift).
        pacer.begin_frame();
        pacer.set_clock_boundary_ms(0);
        assert_eq!(pacer.plan_repaint(2_000), RepaintPlan::AfterDurationMs(1));

        pacer.begin_frame();
        pacer.set_clock_boundary_ms(180_000);
        assert_eq!(
            pacer.plan_repaint(2_000),
            RepaintPlan::AfterDurationMs(MAX_CLOCK_BOUNDARY_MS)
        );
    }

    #[test]
    fn toast_expiry_takes_precedence_over_longer_clock_boundary() {
        let mut pacer = FramePacerState::new(PanelRefreshMode::Hz120);

        pacer.begin_frame();
        pacer.set_clock_boundary_ms(45_000);
        pacer.set_toast_remaining_ms(1_800);
        assert_eq!(
            pacer.plan_repaint(5_000),
            RepaintPlan::AfterDurationMs(1_800)
        );

        // Once toast clears, falls back to the clock boundary.
        pacer.begin_frame();
        pacer.set_clock_boundary_ms(43_200);
        assert_eq!(
            pacer.plan_repaint(6_800),
            RepaintPlan::AfterDurationMs(43_200)
        );
    }

    #[test]
    fn telemetry_wakeup_coalescing_prevents_120hz_background_wakeups() {
        let mut pacer = FramePacerState::new(PanelRefreshMode::Hz120)
            .with_telemetry_coalesce_ms(250);

        // First wakeup after idle is allowed immediately.
        assert_eq!(
            pacer.request_telemetry_wakeup(1_000),
            RepaintPlan::ImmediateNextFrame
        );

        // Bursty polling every 8ms (120Hz) inside the 250ms window must NEVER
        // schedule ImmediateNextFrame; it coalesces to the remaining window.
        assert_eq!(
            pacer.request_telemetry_wakeup(1_008),
            RepaintPlan::AfterDurationMs(242)
        );
        assert_eq!(
            pacer.request_telemetry_wakeup(1_050),
            RepaintPlan::AfterDurationMs(200)
        );
        assert_eq!(
            pacer.request_telemetry_wakeup(1_249),
            RepaintPlan::AfterDurationMs(1)
        );

        // End-of-frame plan at t=1100 still defers to t=1250 (150ms remaining),
        // even when a longer clock boundary is also set.
        pacer.begin_frame();
        pacer.set_clock_boundary_ms(50_000);
        assert_eq!(pacer.plan_repaint(1_100), RepaintPlan::AfterDurationMs(150));

        // Once t=1250 arrives (elapsed == 250ms), the coalesced tick flushes
        // during this frame and immediately settles back to the clock boundary.
        pacer.begin_frame();
        pacer.set_clock_boundary_ms(49_850);
        assert_eq!(
            pacer.plan_repaint(1_250),
            RepaintPlan::AfterDurationMs(49_850)
        );

        // With no clock boundary and no pending telemetry, settles to WaitForEvent.
        pacer.begin_frame();
        assert_eq!(pacer.plan_repaint(1_260), RepaintPlan::WaitForEvent);
    }

    #[test]
    fn active_frame_piggybacks_pending_telemetry_without_extra_wakeup() {
        let mut pacer = FramePacerState::new(PanelRefreshMode::Hz120)
            .with_telemetry_coalesce_ms(250);

        // Prime telemetry window at t=1000 and queue a coalesced tick at t=1020.
        assert_eq!(
            pacer.request_telemetry_wakeup(1_000),
            RepaintPlan::ImmediateNextFrame
        );
        assert_eq!(
            pacer.request_telemetry_wakeup(1_020),
            RepaintPlan::AfterDurationMs(230)
        );

        // User input arrives at t=1040 -> immediate frame absorbs pending telemetry.
        assert_eq!(
            pacer.plan_repaint_for(&[RepaintReason::UserInput], 1_040),
            RepaintPlan::ImmediateNextFrame
        );

        // Next frame at t=1048 has no input and no pending telemetry -> WaitForEvent.
        pacer.begin_frame();
        assert_eq!(pacer.plan_repaint(1_048), RepaintPlan::WaitForEvent);
    }

    #[test]
    fn refresh_mode_budget_switching_60hz_vs_120hz() {
        let mut pacer = FramePacerState::new(PanelRefreshMode::Hz120);
        assert_eq!(pacer.target_frame_interval_us(), FRAME_INTERVAL_120HZ_US);

        // 10_000 us exceeds 120Hz budget (8_333 us) -> dropped frame.
        pacer.record_frame_time_us(8_000);
        pacer.record_frame_time_us(10_000);
        let m120 = pacer.metrics();
        assert_eq!(m120.dropped_frames, 1);
        assert_eq!(m120.window_dropped_frames, 1);

        // Switch panel to 60Hz (16_667 us budget).
        pacer.set_refresh_mode(PanelRefreshMode::Hz60);
        assert_eq!(pacer.target_frame_interval_us(), FRAME_INTERVAL_60HZ_US);
        assert_eq!(pacer.refresh_mode().hz(), 60);

        // Existing 10_000 us sample is now within the 60Hz budget.
        let m60_before = pacer.metrics();
        assert_eq!(m60_before.window_dropped_frames, 0);
        assert_eq!(m60_before.dropped_frames, 1); // cumulative history preserved

        // 16_000 us fits in 60Hz; 17_000 us drops at 60Hz.
        pacer.record_frame_time_us(16_000);
        pacer.record_frame_time_us(17_000);
        let m60_after = pacer.metrics();
        assert_eq!(m60_after.dropped_frames, 2);
        assert_eq!(m60_after.window_dropped_frames, 1);
        assert_eq!(m60_after.total_frames, 4);
    }

    #[test]
    fn zero_alloc_ring_buffer_percentiles_and_wraparound() {
        let mut pacer = FramePacerState::new(PanelRefreshMode::Hz120);

        // Empty metrics are zeroed.
        assert_eq!(pacer.metrics(), JitterMetrics::default());

        // Insert 100 samples: 1_000, 2_000, ..., 100_000 us (in reverse order to
        // verify sorting does not depend on insertion order).
        for i in (1..=100u64).rev() {
            pacer.record_frame_time_us(i * 1_000);
        }
        let m = pacer.metrics();
        assert_eq!(m.sample_count, 100);
        assert_eq!(m.total_frames, 100);
        assert_eq!(m.p50_us, 50_000);
        assert_eq!(m.p95_us, 95_000);
        assert_eq!(m.p99_us, 99_000);
        // 1..=8 (8 samples) are <= 8_333 us; 9..=100 (92 samples) exceed 8_333 us.
        assert_eq!(m.dropped_frames, 92);
        assert_eq!(m.window_dropped_frames, 92);

        // Overwrite the entire METRICS_WINDOW (128 frames) with steady 8_000 us
        // frames plus 2 spikes (12_000 us and 15_000 us) to verify ring wraparound.
        for _ in 0..(METRICS_WINDOW - 2) {
            pacer.record_frame_duration(Duration::from_micros(8_000));
        }
        pacer.record_frame_time_us(12_000);
        pacer.record_frame_time_us(15_000);

        let wrapped = pacer.metrics();
        assert_eq!(wrapped.sample_count, METRICS_WINDOW);
        assert_eq!(wrapped.total_frames, 100 + METRICS_WINDOW as u64);
        assert_eq!(wrapped.p50_us, 8_000);
        assert_eq!(wrapped.p95_us, 8_000);
        assert_eq!(wrapped.p99_us, 12_000);
        assert_eq!(wrapped.window_dropped_frames, 2);
        assert_eq!(wrapped.dropped_frames, 92 + 2);

        // Reset clears both the ring buffer and cumulative counters.
        pacer.reset_metrics();
        assert_eq!(pacer.metrics(), JitterMetrics::default());
    }

    #[test]
    fn pacing_budgets_and_mode_detection_cover_60hz_and_120hz_boundaries() {
        assert_eq!(PanelRefreshMode::from_hz(120), PanelRefreshMode::Hz120);
        assert_eq!(PanelRefreshMode::from_hz(90), PanelRefreshMode::Hz120);
        assert_eq!(PanelRefreshMode::from_hz(60), PanelRefreshMode::Hz60);
        assert_eq!(PanelRefreshMode::from_hz(0), PanelRefreshMode::Hz60);

        // Exact budget boundary is not a dropped frame; +1 us is dropped.
        assert!(!PanelRefreshMode::Hz120.is_frame_dropped(FRAME_INTERVAL_120HZ_US));
        assert!(PanelRefreshMode::Hz120.is_frame_dropped(FRAME_INTERVAL_120HZ_US + 1));
        assert!(!PanelRefreshMode::Hz60.is_frame_dropped(FRAME_INTERVAL_60HZ_US));
        assert!(PanelRefreshMode::Hz60.is_frame_dropped(FRAME_INTERVAL_60HZ_US + 1));

        let mut pacer = FramePacerState::new(PanelRefreshMode::Hz120);
        assert_eq!(pacer.pacing_sleep_duration(3_333), Duration::from_micros(5_000));
        assert_eq!(pacer.pacing_sleep_duration(12_000), Duration::ZERO);

        pacer.set_refresh_mode(PanelRefreshMode::Hz60);
        assert_eq!(pacer.pacing_sleep_duration(6_667), Duration::from_micros(10_000));
        assert_eq!(pacer.pacing_sleep_duration(20_000), Duration::ZERO);
    }

    #[test]
    fn idle_wakeup_suppression_handles_multiple_deadlines_and_clock_rollback() {
        let mut pacer = FramePacerState::new(PanelRefreshMode::Hz60)
            .with_telemetry_coalesce_ms(250);

        // Multiple toast/clock deadlines in one frame retain the earliest expiry.
        pacer.begin_frame();
        pacer.set_toast_remaining_ms(4_000);
        pacer.set_toast_remaining_ms(600);
        pacer.set_toast_remaining_ms(2_500);
        pacer.set_clock_boundary_ms(50_000);
        pacer.set_clock_boundary_ms(12_000);
        assert!(pacer.is_idle());
        assert_eq!(pacer.plan_repaint(10_000), RepaintPlan::AfterDurationMs(600));

        // Consecutive idle TelemetryTick frames inside the coalesce window never spin.
        assert_eq!(
            pacer.plan_repaint_for(&[RepaintReason::TelemetryTick], 10_000),
            RepaintPlan::WaitForEvent
        );
        assert!(!pacer.has_pending_telemetry());
        assert_eq!(
            pacer.plan_repaint_for(&[RepaintReason::TelemetryTick], 10_016),
            RepaintPlan::AfterDurationMs(234)
        );
        assert!(pacer.has_pending_telemetry());

        // Non-monotonic clock jump (now_ms < last) re-anchors without spinning or stalling.
        assert_eq!(
            pacer.request_telemetry_wakeup(5_000),
            RepaintPlan::AfterDurationMs(250)
        );
        assert_eq!(
            pacer.request_telemetry_wakeup(5_250),
            RepaintPlan::ImmediateNextFrame
        );
        assert!(!pacer.has_pending_telemetry());

        // Clearing pending telemetry allows immediate WaitForEvent.
        assert_eq!(
            pacer.request_telemetry_wakeup(5_260),
            RepaintPlan::AfterDurationMs(240)
        );
        assert!(pacer.has_pending_telemetry());
        pacer.clear_pending_telemetry();
        pacer.begin_frame();
        assert_eq!(pacer.plan_repaint(5_270), RepaintPlan::WaitForEvent);
    }
}
