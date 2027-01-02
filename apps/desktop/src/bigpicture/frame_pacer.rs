//! Stage 4 Performance — Smart Idle Repaint Coalescer & Zero-Spin 120Hz Frame Pacer.
//!
//! Keeps 120 Hz (8.33 ms) smooth animation during interaction while dropping
//! immediately to 0% idle CPU (`RepaintPlan::WaitForEvent` or the next clock
//! minute boundary <= 60_000 ms) with zero spin-loops and coalesced background
//! telemetry wakeups.

use std::time::{Duration, Instant};

/// Native 120 Hz presentation budget, only for a visible changing surface.
/// Resident HUDs and a parked ROOT keep their independent sparse deadlines.
pub(super) const NATIVE_120HZ_INTERVAL: Duration = Duration::from_nanos(8_333_333);

/// Native notices use the original notice age (integer milliseconds) even
/// when moving between private surfaces. Anchor active samples to that phase,
/// not to the last compositor callback. An early/late callback counts as the
/// nearest refresh; skip missed samples instead of asking for a catch-up burst.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn native_notice_phase_wait(
    age_ms: u32,
    life_ms: u32,
    steam: bool,
    reduced: bool,
) -> Option<Duration> {
    let left = life_ms.checked_sub(age_ms).filter(|&ms| ms > 0)?;
    let ms = |v: u32| Duration::from_millis(u64::from(v));
    if reduced {
        return Some(ms(left));
    }

    let (enter, exit) = if steam {
        let phase = 300.min(life_ms / 2);
        (phase, life_ms - phase)
    } else {
        let max_phase = (life_ms / 3).max(1);
        (250.min(max_phase), life_ms.saturating_sub(400.min(max_phase)))
    };
    let (phase_age, phase_left) = if age_ms < enter {
        (age_ms, enter - age_ms)
    } else if age_ms < exit {
        return Some(ms(exit - age_ms)); // resident: only wake at fade-out
    } else {
        (age_ms - exit, left)
    };
    let period = NATIVE_120HZ_INTERVAL.as_nanos() as u64;
    let r = (u64::from(phase_age) * 1_000_000) % period;
    let until_tick = if r > period / 2 { 2 * period - r } else { period - r };
    Some(Duration::from_nanos(until_tick).min(ms(phase_left)))
}

#[cfg(test)]
#[test]
fn m25l_notice_jitter_skips_missed_refreshes_and_never_skips_phase_end() {
    let life = 5_000;
    for (steam, enter, exit) in [(false, 250, 4_600), (true, 300, 4_700)] {
        let wait = |age, reduced| native_notice_phase_wait(age, life, steam, reduced);
        assert_eq!(wait(0, false), Some(NATIVE_120HZ_INTERVAL));
        for age in 0..life {
            let remaining = Duration::from_millis(u64::from(life - age));
            assert_eq!(wait(age, true), Some(remaining));
            let d = wait(age, false).unwrap();
            if (enter..exit).contains(&age) {
                assert_eq!(d, Duration::from_millis(u64::from(exit - age)));
            } else {
                let phase_end = if age < enter { enter } else { life };
                let to_end = Duration::from_millis(u64::from(phase_end - age));
                assert!(d > Duration::ZERO && d <= to_end);
                if d != to_end {
                    assert!(d >= NATIVE_120HZ_INTERVAL / 2);
                    assert!(d < NATIVE_120HZ_INTERVAL * 2);
                    let phase_ms = if age < enter { age } else { age - exit };
                    let target = Duration::from_millis(u64::from(phase_ms)) + d;
                    assert_eq!(target.as_nanos() % NATIVE_120HZ_INTERVAL.as_nanos(), 0);
                }
            }
        }
        // A delayed callback during fade-out gets one future sample, not all
        // missed callbacks; the terminal clear never receives a new timer.
        assert_eq!(wait(exit + 41, false), Some(Duration::from_nanos(8_999_998)));
        assert_eq!(wait(life - 1, false), Some(Duration::from_millis(1)));
        for age in [life, life + 70, u32::MAX] {
            assert_eq!(wait(age, false), None);
            assert_eq!(wait(age, true), None);
        }
    }
}

/// Ready/Redraw already wakes layer logic when a real slot returns. While
/// blocked, no intermediate pose can be presented: use the same expiry-only
/// deadline as a static notice, without changing the motion used to paint it.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn native_notice_slot_wait(
    age_ms: u32, life_ms: u32, steam: bool, reduced: bool, drawable: bool,
) -> Option<Duration> {
    native_notice_phase_wait(age_ms, life_ms, steam, reduced || !drawable)
}

#[cfg(test)]
#[test]
fn m27v_notice_waits_for_ready_or_expiry_without_replaying_missed_poses() {
    let life = 5_000;
    for steam in [false, true] {
        let wait = |age, drawable| native_notice_slot_wait(age, life, steam, false, drawable);
        // A blocked surface has exactly one absolute deadline in every phase.
        for age in 0..life {
            assert_eq!(wait(age, false), Some(Duration::from_millis(u64::from(life - age))));
        }
        // A real Ready during fade-out samples the current pose, not the first
        // missed tick. The final millisecond still belongs to the animation.
        let resumed = wait(4_825, true).unwrap();
        assert!(resumed > Duration::ZERO && resumed < NATIVE_120HZ_INTERVAL * 2);
        assert_eq!(wait(4_999, true), Some(Duration::from_millis(1)));
        for drawable in [false, true] {
            assert_eq!(wait(life, drawable), None);
            assert_eq!(wait(life + 500, drawable), None);
        }
    }
}

/// Absolute-time, visible one-shot motion. A sparse competing timer must
/// not postpone the terminal sample; hidden/static motion supplies no wake.
pub(super) fn visible_motion_sample(elapsed: f64, duration: f64, cadence: Duration,
    visible: bool) -> (f32, Option<Duration>) {
    if !visible || !elapsed.is_finite() || !duration.is_finite() || duration <= 0.0
        || elapsed < 0.0 || elapsed >= duration {
        return (1.0, None);
    }
    // No zero-duration loop at fractional terminal timestamps. The ceil
    // avoids waking immediately before a representable terminal sample.
    let remaining = Duration::from_nanos(((duration - elapsed) * 1e9).ceil().max(1.0) as u64);
    ((elapsed / duration) as f32, Some(remaining.min(cadence.max(Duration::from_nanos(1)))))
}

#[cfg(test)]
#[test]
fn w52_visible_motion_wake_has_own_terminal_deadline_and_no_idle_loop() {
    let cadence = NATIVE_120HZ_INTERVAL;
    assert_eq!(visible_motion_sample(0.0,0.55,cadence,false),(1.0,None));
    assert_eq!(visible_motion_sample(f64::NAN,0.55,cadence,true),(1.0,None));
    let (phase, next) = visible_motion_sample(0.40,0.55,cadence,true);
    assert!(phase > 0.72 && phase < 0.73);
    assert_eq!(next,Some(cadence));
    let (phase, next) = visible_motion_sample(0.549,0.55,cadence,true);
    assert!(phase<1.0);
    assert!(next.unwrap() <= Duration::from_micros(1001));
    assert_eq!(visible_motion_sample(0.55,0.55,cadence,true),(1.0,None));
    assert_eq!(visible_motion_sample(60.0,0.55,cadence,true),(1.0,None));
}

/// A configuration budget, never a measurement of native/game/generated FPS.
/// Prefer a sane measured panel rate to a requested rate; neither is a frame counter.
pub(super) fn projected_output_excess(
    cap: Option<u32>,
    multiplier: Option<u8>,
    measured_mhz: Option<u32>,
    target_hz: Option<u32>,
) -> Option<(u32, u8, u32)> {
    let cap = cap.filter(|v| *v > 0)?;
    let m = multiplier.filter(|m| (2..=4).contains(m))?;
    let hz = measured_mhz
        .filter(|v| (1_000..=1_000_000).contains(v))
        .map(|v| (v + 500) / 1_000)
        .or_else(|| target_hz.filter(|v| (1..=1_000).contains(v)))?;
    (cap.saturating_mul(u32::from(m)) > hz).then_some((cap, m, hz))
}

/// Default minimum coalesce window for background telemetry/network wakeups
/// when the UI is otherwise idle (caps background redraws at <= 4 Hz).
#[cfg(test)]
pub const DEFAULT_TELEMETRY_COALESCE_MS: u64 = 250;
/// Maximum sleep interval when waiting for the top-bar clock minute rollover.
pub const MAX_CLOCK_BOUNDARY_MS: u64 = 60_000;
/// Default fallback delay when a toast is visible without an explicit expiry.
#[cfg(test)]
pub const DEFAULT_TOAST_REPAINT_MS: u64 = 1_000;

/// Reason a Big Picture frame may need a subsequent repaint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RepaintReason {
    UserInput,
    ActiveAnimation,
    #[cfg(test)]
    ScrollMomentum,
    #[cfg(test)]
    LiveDownloadOrVideo,
    ClockMinuteBoundary,
    #[cfg(test)]
    TelemetryTick,
    #[cfg(test)]
    ToastVisible,
}

impl RepaintReason {
    const fn bit(self) -> u8 {
        match self {
            Self::UserInput => 1 << 0,
            Self::ActiveAnimation => 1 << 1,
            #[cfg(test)]
            Self::ScrollMomentum => 1 << 2,
            #[cfg(test)]
            Self::LiveDownloadOrVideo => 1 << 3,
            Self::ClockMinuteBoundary => 1 << 4,
            #[cfg(test)]
            Self::TelemetryTick => 1 << 5,
            #[cfg(test)]
            Self::ToastVisible => 1 << 6,
        }
    }
}

/// Zero-allocation bitset of `RepaintReason` flags for a single frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RepaintReasons(u8);

impl RepaintReasons {
    #[cfg(not(test))]
    const IMMEDIATE_MASK: u8 =
        RepaintReason::UserInput.bit() | RepaintReason::ActiveAnimation.bit();

    #[cfg(test)]
    const IMMEDIATE_MASK: u8 = RepaintReason::UserInput.bit()
        | RepaintReason::ActiveAnimation.bit()
        | RepaintReason::ScrollMomentum.bit()
        | RepaintReason::LiveDownloadOrVideo.bit();

    pub const fn empty() -> Self {
        Self(0)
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

// Ceil the fractional 60 Hz period by less than one nanosecond so an
// explicit maximum never requests earlier than its minimum interval.
const CAP_60FPS_INTERVAL: Duration = Duration::from_nanos(16_666_667);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameCapBudget {
    started: Instant,
    interval: Duration,
}
impl FrameCapBudget {
    fn remaining_at(self, now: Instant) -> Option<Duration> {
        // On a clock rollback use at most one full interval, never an
        // obsolete future deadline. The budget belongs to this frame only.
        let elapsed = now.saturating_duration_since(self.started);
        self.interval.checked_sub(elapsed).filter(|d| !d.is_zero())
    }
}

type RootScrollOwner = (u64, egui::ViewportId, u64);

// Separate from the per-pass TLS budget: the backdrop-only producer has
// neither a second animation sample nor a second frame interval when egui
// discards a sizing pass and paints the same native ROOT frame again.
#[derive(Clone, Copy)]
struct RootBackdropAnchor {
    owner: RootScrollOwner,
    started: Instant,
}

fn root_backdrop_anchor_key() -> egui::Id {
    egui::Id::unique("w53-root-backdrop-first-paint-budget")
}

fn remember_root_backdrop_start(ctx: &egui::Context, owner: RootScrollOwner, started: Instant) {
    let key = root_backdrop_anchor_key();
    // Context/frame/viewport identity has already been read outside the
    // data lock. Never access the Context from inside this callback.
    ctx.data_mut(|data| {
        let anchor = data.get_temp_mut_or_insert_with(key, || RootBackdropAnchor { owner, started });
        // A backwards clock between sizing and retained paints can put the
        // stored start in the future even though the ROOT owner is unchanged.
        // Use the new epoch once; subsequent passes keep that shared start.
        if anchor.owner != owner || started < anchor.started {
            *anchor = RootBackdropAnchor { owner, started };
        }
    });
}

std::thread_local! {
    static FRAME_CAP_WAIT: std::cell::Cell<Option<FrameCapBudget>> = const { std::cell::Cell::new(None) };
    static ROOT_SCROLL_OWNER: std::cell::Cell<Option<RootScrollOwner>> = const { std::cell::Cell::new(None) };
}

/// Restores any enclosing frame-cap budget on drop (including early returns).
pub(crate) struct FrameCapGuard(Option<FrameCapBudget>, Option<RootScrollOwner>);

impl Drop for FrameCapGuard {
    fn drop(&mut self) {
        FRAME_CAP_WAIT.set(self.0);
        ROOT_SCROLL_OWNER.set(self.1);
    }
}

/// Full interval for the optional 60 fps cap (Settings > Accessibility).
/// The previous-frame elapsed argument is retained for the existing caller
/// during migration, but it is not the time spent drawing this new frame.
pub(crate) fn cap_fps_wait(cap_fps: bool, _previous_elapsed: Option<Duration>) -> Option<Duration> {
    cap_fps.then_some(CAP_60FPS_INTERVAL)
}

/// Scope a non-blocking minimum-frame-interval budget for `RepaintPlan::apply`.
/// Only paces `ImmediateNextFrame`; never shortens `AfterDurationMs` or wakes
/// an idle `WaitForEvent` frame.
pub(crate) fn enter_frame_cap_wait(ctx: &egui::Context, wait: Option<Duration>) -> FrameCapGuard {
    enter_frame_cap_wait_at(Some(ctx), wait, Instant::now())
}

pub(super) fn enter_frame_cap_wait_at(
    ctx: Option<&egui::Context>, wait: Option<Duration>, started: Instant,
) -> FrameCapGuard {
    let owner = ctx.filter(|ctx| ctx.viewport_id() == egui::ViewportId::ROOT).map(root_scroll_owner);
    if let (Some(ctx), Some(owner)) = (ctx, owner) {
        // Record entry even on a discarded sizing pass, but publish no
        // repaint here. A later uncapped pass still gets no local delay.
        remember_root_backdrop_start(ctx, owner, started);
    }
    FrameCapGuard(
        FRAME_CAP_WAIT.replace(wait.filter(|d| !d.is_zero())
            .map(|interval| FrameCapBudget { started, interval })),
        ROOT_SCROLL_OWNER.replace(owner),
    )
}

// ROOT viewport IDs and frame counters are only unique inside their egui
// context. Keep an anonymous context-local token instead of retaining a
// Context handle in every Focus (some controls themselves live in UI memory).
pub(super) fn input_context_id(ctx: &egui::Context) -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = egui::Id::unique("w41-focus-context-owner");
    ctx.data_mut(|d| *d.get_temp_mut_or_insert_with(id, || NEXT.fetch_add(1, Ordering::Relaxed)))
}

fn root_scroll_owner(ctx: &egui::Context) -> RootScrollOwner {
    (input_context_id(ctx), ctx.viewport_id(), ctx.cumulative_frame_nr())
}

pub(super) fn owns_root_scroll(ctx: &egui::Context) -> bool {
    ROOT_SCROLL_OWNER.get().is_some_and(|owner| owner == root_scroll_owner(ctx))
}

fn root_backdrop_remaining_at(ctx: &egui::Context, now: Instant) -> Option<Duration> {
    let budget = FRAME_CAP_WAIT.get()?;
    if ctx.viewport_id() != egui::ViewportId::ROOT { return None; }
    let owner = root_scroll_owner(ctx);
    if ROOT_SCROLL_OWNER.get() != Some(owner) { return None; }
    let key = root_backdrop_anchor_key();
    let anchor = ctx.data(|data| data.get_temp::<RootBackdropAnchor>(key))?;
    if anchor.owner != owner { return None; }
    // Only the start is shared; the active pass's cap policy and fixed
    // interval remain authoritative. No previous-frame or child deadline.
    FrameCapBudget { started: anchor.started, interval: budget.interval }.remaining_at(now)
}

/// Schedule a continuation for the already admitted ROOT scroller. Only
/// the matching app frame can pace this viewport; independent layers use
/// their existing path. A positive one-shot at the next slot avoids egui's
/// two-repaint fallback, including after the terminal snap was painted late.
pub(super) fn request_root_scroll_repaint_at(ctx: &egui::Context, now: Instant) {
    let delay = FRAME_CAP_WAIT.get()
        // The caller has already matched the active ROOT scroll owner.
        .and_then(|cap| cap.remaining_at(now))
        .unwrap_or(Duration::from_nanos(1));
    ctx.request_repaint_after(delay);
}

impl RepaintPlan {
    fn effective_delay(self, cap_wait: Option<Duration>) -> Option<Duration> {
        match self {
            Self::ImmediateNextFrame => Some(cap_wait.filter(|d| !d.is_zero()).unwrap_or(Duration::ZERO)),
            Self::AfterDurationMs(ms) => Some(Duration::from_millis(ms.max(1))),
            Self::WaitForEvent => None,
        }
    }

    /// Apply this repaint plan to an `egui::Context`.
    pub fn apply(self, ctx: &egui::Context) {
        self.apply_root_backdrop_at(ctx, Instant::now(), false);
    }

    pub(super) fn apply_root_backdrop_at(self, ctx: &egui::Context, now: Instant, backdrop_only: bool) {
        // Rendering time counts towards the current frame's cap. After a
        // late finish yield to the compositor callback immediately; never
        // append a full wait or wake a parked root to maintain a phase.
        let remaining = if self == Self::ImmediateNextFrame {
            if backdrop_only {
                root_backdrop_remaining_at(ctx, now)
            } else {
                // Foreground and raw-input owners keep the original per-pass
                // budget; they never borrow the backdrop-only anchor.
                FRAME_CAP_WAIT.get().and_then(|budget| budget.remaining_at(now))
            }
        } else { None };
        match self.effective_delay(remaining) {
            // A background-only continuation has one more sample to paint, not two.
            // A positive due-now delay avoids egui's automatic extra zero-delay pass.
            Some(d) if d.is_zero() && backdrop_only => ctx.request_repaint_after(Duration::from_nanos(1)),
            Some(d) if d.is_zero() => ctx.request_repaint(),
            Some(d) => ctx.request_repaint_after(d),
            None => {}
        }
    }

    #[cfg(test)]
    pub const fn is_immediate(self) -> bool {
        matches!(self, Self::ImmediateNextFrame)
    }

    #[cfg(test)]
    pub const fn is_wait_for_event(self) -> bool {
        matches!(self, Self::WaitForEvent)
    }
}

/// Only a full Big Picture page calls this pacer. A private menu entirely
/// owns its egui context; remember a full page draw only while odin::logic
/// is ticking that drawer, never during a launcher frame.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
std::thread_local! {
    static DRAWER_PAGE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn with_drawer_pass(f: impl FnOnce()) {
    struct Restore(Option<bool>);
    impl Drop for Restore {
        fn drop(&mut self) { DRAWER_PAGE.set(self.0); }
    }
    let _restore = Restore(DRAWER_PAGE.replace(Some(false)));
    f();
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn drew_drawer_page() -> bool {
    DRAWER_PAGE.get() == Some(true)
}

/// Use the same real viewport visibility proof for parking and un-parking.
/// Window focus and egui raw focus can arrive in different event passes.
/// An explicit occlusion always wins over the stale focus observations.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn root_focus_visible(raw_focused:bool,viewport_focused:Option<bool>,occluded:Option<bool>)->bool{
    // The window focus sample may lead the queued raw focus event in either
    // direction. Only fall back to raw focus when no window sample exists.
    occluded != Some(true) && viewport_focused.unwrap_or(raw_focused)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn root_obscured(raw_focused:bool,viewport_focused:Option<bool>,
    occluded:Option<bool>,focus_game:bool)->bool{
    occluded==Some(true) || (focus_game && !root_focus_visible(raw_focused,viewport_focused,occluded))
}

/// A parked root's return is one immediate request, not an animation or a
/// periodic deadline. A game-end keeps its existing unconditional one-shot
/// return even if Wayland has not reported the new focus yet. Merely opening
/// an independent game overlay still does not manufacture root visibility.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn root_return_requires_repaint(was_quiet:bool,quiet:bool,game_running:bool,
    raw_focused:bool,viewport_focused:Option<bool>,occluded:Option<bool>)->bool{
    was_quiet && !quiet && (!game_running || root_focus_visible(raw_focused,viewport_focused,occluded))
}

/// A parked ROOT return belongs to one launcher instance. Opening an independent
/// drawer can unmute client callbacks before Wayland makes ROOT visible; that
/// must not consume the one pending visible frame.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
pub(crate) struct RootReturnWake {
    pending: bool,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl RootReturnWake {
    pub(crate) fn publish(&mut self, ctx: &egui::Context, quiet: bool, game_running: bool) {
        let is_root = ctx.viewport_id() == egui::ViewportId::ROOT;
        let restore = ctx.input(|i| self.observe(
            is_root, quiet, game_running, i.raw.focused, i.viewport().focused, i.viewport().occluded,
        ));
        if restore {
            // This is a one-shot logic-to-UI wake, not an animation. A
            // zero-delay request would arm egui's additional empty pass.
            ctx.request_repaint_after_for(Duration::from_nanos(1), egui::ViewportId::ROOT);
        }
    }

    pub(crate) fn observe(
        &mut self, is_root: bool, quiet: bool, game_running: bool,
        raw_focused: bool, viewport_focused: Option<bool>, occluded: Option<bool>,
    ) -> bool {
        if !is_root {
            return false;
        }
        if quiet {
            self.pending = true;
            return false;
        }
        if root_return_requires_repaint(self.pending, quiet, game_running, raw_focused, viewport_focused, occluded) {
            self.pending = false;
            return true;
        }
        false
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn background_root_plan(drm: bool, game: bool, obscured: bool, overlay: bool) -> Option<RepaintPlan> {
    (drm && game && obscured && !overlay).then_some(RepaintPlan::WaitForEvent)
}

/// Stateful frame pacer and idle repaint coalescer.
#[derive(Clone, Debug)]
pub struct FramePacerState {
    #[cfg(test)]
    telemetry_coalesce_ms: u64,
    #[cfg(test)]
    last_telemetry_paint_ms: Option<u64>,
    #[cfg(test)]
    pending_telemetry: bool,
    active_reasons: RepaintReasons,
    clock_boundary_ms: Option<u64>,
    #[cfg(test)]
    toast_remaining_ms: Option<u64>,
}

impl Default for FramePacerState {
    fn default() -> Self {
        Self::new()
    }
}

impl FramePacerState {
    /// Construct a new pacer with default idle coalescing parameters.
    pub const fn new() -> Self {
        Self {
            #[cfg(test)]
            telemetry_coalesce_ms: DEFAULT_TELEMETRY_COALESCE_MS,
            #[cfg(test)]
            last_telemetry_paint_ms: None,
            #[cfg(test)]
            pending_telemetry: false,
            active_reasons: RepaintReasons::empty(),
            clock_boundary_ms: None,
            #[cfg(test)]
            toast_remaining_ms: None,
        }
    }

    /// Builder helper to override the idle telemetry coalesce window (in ms).
    #[cfg(test)]
    pub const fn with_telemetry_coalesce_ms(mut self, coalesce_ms: u64) -> Self {
        self.telemetry_coalesce_ms = if coalesce_ms == 0 { 1 } else { coalesce_ms };
        self
    }

    /// Returns `true` when no immediate (interaction/animation/scroll/video)
    /// repaint reason is active for the current frame.
    #[cfg(test)]
    pub const fn is_idle(&self) -> bool {
        !self.active_reasons.has_immediate()
    }

    /// Returns `true` when a background telemetry tick is coalesced and awaiting
    /// the next coalesce window edge.
    #[cfg(test)]
    pub const fn has_pending_telemetry(&self) -> bool {
        self.pending_telemetry
    }

    /// Clear any deferred telemetry wakeup (e.g. when entering deep idle or suspend).
    #[cfg(test)]
    pub fn clear_pending_telemetry(&mut self) {
        self.pending_telemetry = false;
    }

    /// Reset per-frame repaint reasons at the start of a new frame.
    pub fn begin_frame(&mut self) {
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        if DRAWER_PAGE.get().is_some() {
            DRAWER_PAGE.set(Some(true));
        }
        self.active_reasons.clear();
        self.clock_boundary_ms = None;
        #[cfg(test)]
        {
            self.toast_remaining_ms = None;
        }
    }

    /// Record a repaint reason observed during the current frame.
    pub fn mark_reason(&mut self, reason: RepaintReason) {
        self.active_reasons.insert(reason);
    }

    /// Merge a visible ROOT backdrop into this frame; preserve any foreground
    /// input/animation owner's ordinary immediate callback semantics.
    pub(super) fn mark_root_backdrop_animation(&mut self) -> bool {
        let sole_immediate_reason = !self.active_reasons.has_immediate();
        self.mark_reason(RepaintReason::ActiveAnimation);
        sole_immediate_reason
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
    #[cfg(test)]
    pub fn set_toast_remaining_ms(&mut self, remaining_ms: u64) {
        self.active_reasons.insert(RepaintReason::ToastVisible);
        let clamped = remaining_ms.max(1);
        self.toast_remaining_ms = Some(min_opt(self.toast_remaining_ms, clamped));
    }

    /// Coalesce a background telemetry or network wakeup arriving outside an
    /// active animation frame.
    #[cfg(test)]
    pub fn request_telemetry_wakeup(&mut self, now_ms: u64) -> RepaintPlan {
        match self.last_telemetry_paint_ms {
            None => {
                self.last_telemetry_paint_ms = Some(now_ms);
                self.pending_telemetry = false;
                RepaintPlan::ImmediateNextFrame
            }
            Some(last) if now_ms < last => {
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
    pub fn plan_repaint(&mut self, now_ms: u64) -> RepaintPlan {
        let _ = now_ms;
        if self.active_reasons.has_immediate() {
            #[cfg(test)]
            if self.pending_telemetry || self.active_reasons.contains(RepaintReason::TelemetryTick) {
                self.last_telemetry_paint_ms = Some(now_ms);
                self.pending_telemetry = false;
            }
            return RepaintPlan::ImmediateNextFrame;
        }

        let mut min_delay_ms: Option<u64> = None;

        #[cfg(test)]
        if self.active_reasons.contains(RepaintReason::TelemetryTick) || self.pending_telemetry {
            match self.last_telemetry_paint_ms {
                None => {
                    self.last_telemetry_paint_ms = Some(now_ms);
                    self.pending_telemetry = false;
                }
                Some(last) if now_ms < last => {
                    self.last_telemetry_paint_ms = Some(now_ms);
                    self.pending_telemetry = true;
                    min_delay_ms = Some(min_opt(min_delay_ms, self.telemetry_coalesce_ms.max(1)));
                }
                Some(last) => {
                    let elapsed = now_ms.saturating_sub(last);
                    if elapsed >= self.telemetry_coalesce_ms {
                        self.last_telemetry_paint_ms = Some(now_ms);
                        self.pending_telemetry = false;
                    } else {
                        self.pending_telemetry = true;
                        let wait = self.telemetry_coalesce_ms.saturating_sub(elapsed).max(1);
                        min_delay_ms = Some(min_opt(min_delay_ms, wait));
                    }
                }
            }
        }

        #[cfg(test)]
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
    #[cfg(test)]
    pub fn plan_repaint_for(&mut self, reasons: &[RepaintReason], now_ms: u64) -> RepaintPlan {
        self.begin_frame();
        for &reason in reasons {
            self.mark_reason(reason);
        }
        self.plan_repaint(now_ms)
    }
}

#[inline]
fn min_opt(current: Option<u64>, candidate: u64) -> u64 {
    match current {
        Some(existing) => existing.min(candidate),
        None => candidate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w53_m43v_private_surfaces_then_root_restore_repaint_only_once() {
        use std::sync::{Arc, Mutex};

        let surfaces = std::array::from_fn::<_, 4, _>(|_| egui::Context::default());
        let root = egui::ViewportId::ROOT;
        let callbacks = Arc::new(Mutex::new(Vec::new()));
        let mut textures = std::array::from_fn::<_, 4, _>(|_| crate::test_textures::FrameTextures::default());
        for (surface, ctx) in surfaces.iter().enumerate() {
            let callbacks = callbacks.clone();
            ctx.set_request_repaint_callback(move |info| {
                callbacks.lock().unwrap().push((surface, info.delay))
            });
        }
        let mut wake = RootReturnWake::default();
        let mut pacer = FramePacerState::new();
        let dt = NATIVE_120HZ_INTERVAL.as_secs_f64();
        let anchor = Instant::now();
        let mut pass = |tick: u64, surface: usize, covered, focused, overlay, slow, motion| {
            let ctx = &surfaces[surface];
            callbacks.lock().unwrap().clear();
            let now = tick as f64 * dt;
            let start = anchor + NATIVE_120HZ_INTERVAL * tick as u32;
            let mut raw = egui::RawInput {
                time: Some(now),
                predicted_dt: dt as f32,
                focused: false, // viewport focus can lead raw focus on return
                ..Default::default()
            };
            let info = raw.viewports.entry(root).or_default();
            info.occluded = Some(covered);
            info.focused = Some(focused);
            let mut out = ctx.run_ui(raw, |ui| {
                let current = ui.ctx();
                let mut draw = || {
                    let obscured = current.input(|i| {
                        root_obscured(i.raw.focused, i.viewport().focused, i.viewport().occluded, true)
                    });
                    let quiet = background_root_plan(true, true, obscured, overlay).is_some();
                    pacer.begin_frame();
                    if slow {
                        pacer.set_clock_boundary_ms(45_000);
                    }
                    let _cap = enter_frame_cap_wait_at(Some(current), None, start);
                    pacer.plan_repaint((now * 1000.0) as u64).apply_root_backdrop_at(current, start, false);
                    // Only SteamApp ROOT invokes the ROOT wake publisher;
                    // each native private surface has its own egui context.
                    if surface == 0 {
                        wake.publish(current, quiet, true);
                    }
                    if motion {
                        let (_, next) = visible_motion_sample(0.01, 0.1, NATIVE_120HZ_INTERVAL, true);
                        if let Some(next) = next {
                            current.request_repaint_after(next);
                        }
                    }
                };
                if surface == 0 {
                    draw();
                } else {
                    with_drawer_pass(draw);
                }
            });
            textures[surface].finish(&mut out);
            let delay = out.viewport_output.get(&root).unwrap().repaint_delay;
            (delay, std::mem::take(&mut *callbacks.lock().unwrap()))
        };

        // Let genuine egui initialization settle separately on all surfaces.
        for surface in 0..surfaces.len() {
            let i = surface as u64 * 3;
            for tick in i..i + 3 {
                let _ = pass(tick, surface, false, true, false, false, false);
            }
        }
        // Existing visible ROOT minute wake, then long foreground game idle.
        assert_eq!(pass(20, 0, false, true, false, true, false).0, Duration::from_secs(45));
        assert_eq!(pass(21, 0, true, false, false, false, false).0, Duration::MAX);

        // Independent left drawer, OSK, then right drawer.
        for surface in 1..surfaces.len() {
            let tick = 7200 + (surface as u64 - 1) * 4;
            let (delay, sent) = pass(tick, surface, false, true, true, false, true);
            assert_eq!(delay, NATIVE_120HZ_INTERVAL);
            assert_eq!(sent, [(surface, NATIVE_120HZ_INTERVAL)]);
            assert!(pass(tick + 1, 0, true, true, true, false, false).1.is_empty());
            let (delay, sent) = pass(tick + 2, surface, false, true, true, false, false);
            assert_eq!(delay, Duration::MAX);
            assert!(sent.is_empty(), "finished overlay cannot lend a root wake");
        }

        // A fresh visible ROOT return beats the older minute clock without
        // leaving egui's zero-delay fallback armed for another empty frame.
        let (first, sent) = pass(7212, 0, false, true, false, true, false);
        assert!(first < NATIVE_120HZ_INTERVAL);
        assert!(sent.iter().any(|&(surface, delay)| surface == 0 && delay == first));
        let (settled, sent) = pass(7213, 0, false, true, false, false, false);
        assert_eq!(settled, Duration::MAX, "idle frame after root restore must not schedule another");
        assert!(sent.is_empty(), "the restore must not arm a second empty repaint");
    }


    #[test]
    fn m46j_pacing_reopens_drawer_without_inheriting_the_parked_root_deadline() {
        let root = egui::Context::default();
        let drawer = egui::Context::default();
        let mut wake = RootReturnWake::default();
        let mut pacer = FramePacerState::new();
        let origin = Instant::now();
        let viewport = egui::ViewportId::ROOT;
        // Separate native contexts, fixed timestamps and a deterministic paint cost.
        // Model the ROOT visibility gate separately from the drawer's own timer.
        let mut frame = |ms: u64, is_root: bool, open: bool, covered: bool,
                         raw_focus: bool, cap_60: bool, motion: bool, clock: bool| {
            let ctx = if is_root { &root } else { &drawer };
            let start = origin + Duration::from_millis(ms);
            let mut input = egui::RawInput {
                time: Some(ms as f64 / 1_000.0),
                predicted_dt: NATIVE_120HZ_INTERVAL.as_secs_f32(),
                focused: raw_focus,
                ..Default::default()
            };
            let info = input.viewports.entry(viewport).or_default();
            info.focused = Some(!covered);
            info.occluded = Some(covered);
            let mut out = ctx.run_ui(input, |ui| {
                let ctx = ui.ctx();
                if is_root {
                    let obscured = ctx.input(|i| root_obscured(
                        i.raw.focused, i.viewport().focused, i.viewport().occluded, true,
                    ));
                    let quiet = background_root_plan(true, true, obscured, open).is_some();
                    wake.publish(ctx, quiet, true);
                    if quiet { return; }
                    pacer.begin_frame();
                    if clock { pacer.set_clock_boundary_ms(45_000); }
                    if motion && !obscured {
                        pacer.mark_reason(RepaintReason::ActiveAnimation);
                    }
                    let _cap = enter_frame_cap_wait_at(
                        Some(ctx), cap_fps_wait(cap_60, Some(Duration::from_millis(80))), start,
                    );
                    pacer.plan_repaint(ms).apply_root_backdrop_at(
                        ctx, start + Duration::from_millis(2), false,
                    );
                } else if open {
                    with_drawer_pass(|| {
                        let (_, delay) = visible_motion_sample(0.01, 0.1, NATIVE_120HZ_INTERVAL, true);
                        ctx.request_repaint_after(delay.unwrap());
                    });
                }
            });
            crate::test_textures::finish_frame(ctx, &mut out);
            out.viewport_output[&viewport].repaint_delay
        };

        for tick in 0..3 {
            frame(tick * 9, true, false, false, true, false, false, false);
            frame(tick * 9, false, false, false, true, false, false, false);
        }
        assert_eq!(frame(30, true, false, false, true, true, true, false),
            Duration::from_nanos(14_666_667), "new cap budgets only the active frame");
        assert_eq!(frame(47, true, false, false, true, true, false, true),
            Duration::from_secs(45), "idle minute clock is not accelerated by the cap");

        // Raw focus can be stale while ROOT is covered, including across
        // two rapid openings and closes of the independently paced drawer.
        for ms in [64, 90] {
            assert_eq!(frame(ms, true, false, true, true, false, false, true), Duration::MAX);
            assert_eq!(frame(ms, false, true, false, true, false, false, false),
                NATIVE_120HZ_INTERVAL);
            assert_eq!(frame(ms + 9, true, true, true, true, false, false, false), Duration::MAX);
            assert_eq!(frame(ms + 9, false, false, false, true, false, false, false), Duration::MAX);
        }
        assert_eq!(frame(60_064, true, false, true, false, false, false, true), Duration::MAX);
        // Viewport focus leads raw focus; restored ROOT overrides the slow
        // clock once, with no extra empty zero-delay egui pass.
        assert_eq!(frame(60_073, true, false, false, false, false, false, true),
            Duration::from_nanos(1));
        assert_eq!(frame(60_082, true, false, false, false, false, false, false), Duration::MAX);
        assert_eq!(frame(60_091, true, false, false, true, true, true, false),
            Duration::from_nanos(14_666_667));
        assert_eq!(frame(60_108, true, false, false, true, false, false, false), Duration::MAX);
    }

    #[test]
    fn w53_pacer_root_scroll_rejects_other_context_viewport_and_frame() {
        use crate::test_textures::FrameTextures;

        let ctx = egui::Context::default();
        let clone = ctx.clone();
        let independent = egui::Context::default();
        let mut textures = FrameTextures::default();
        let start = Instant::now();
        let root = egui::ViewportId::ROOT;
        let child = egui::ViewportId::from_hash_of("pacer-context-auxiliary");
        let initial = root_scroll_owner(&ctx);
        let mut owner_guard = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let current = ui.ctx();
            assert_eq!(root_scroll_owner(current), initial);
            owner_guard.get_or_insert_with(|| {
                enter_frame_cap_wait_at(Some(current), Some(CAP_60FPS_INTERVAL), start)
            });
            assert!(owns_root_scroll(current));
            assert!(owns_root_scroll(&clone));
            let independent_owner = root_scroll_owner(&independent);
            assert_eq!((independent_owner.1, independent_owner.2), (initial.1, initial.2));
            assert_ne!(independent_owner.0, initial.0);
            assert!(!owns_root_scroll(&independent));
        });
        textures.finish(&mut out);

        let mut raw = egui::RawInput { viewport_id: child, ..Default::default() };
        raw.viewports.entry(child).or_default().parent = Some(root);
        let mut out = ctx.run_ui(raw, |ui| {
            let auxiliary = root_scroll_owner(ui.ctx());
            assert_eq!((auxiliary.0, auxiliary.1, auxiliary.2), (initial.0, child, initial.2));
            assert!(!owns_root_scroll(ui.ctx()));
            let _auxiliary_guard = enter_frame_cap_wait_at(Some(ui.ctx()), None, start);
            assert!(!owns_root_scroll(ui.ctx()));
        });
        textures.finish(&mut out);

        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let next = root_scroll_owner(ui.ctx());
            assert_eq!((next.0, next.1), (initial.0, root));
            assert!(next.2 > initial.2);
            assert!(!owns_root_scroll(ui.ctx()));
            let _new_guard = enter_frame_cap_wait_at(Some(ui.ctx()), None, start);
            assert!(owns_root_scroll(ui.ctx()));
            assert!(owns_root_scroll(&clone));
        });
        textures.finish(&mut out);
        assert!(owner_guard.is_some());
        drop(owner_guard);
        assert!(!owns_root_scroll(&ctx));
    }

    #[test]
    fn w53_m36m_root_backdrop_anchor_is_context_frame_only() {
        let ctx = egui::Context::default();
        let independent = egui::Context::default();
        let clone = ctx.clone();
        let mut frames = crate::test_textures::FrameTextures::default();
        let start = Instant::now();
        let late = start + Duration::from_millis(8);
        let finish = start + Duration::from_millis(10);
        let cap = Some(CAP_60FPS_INTERVAL);
        let mut old_owner = None;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let current = ui.ctx();
            old_owner = Some(root_scroll_owner(current));
            {
                let _first = enter_frame_cap_wait_at(Some(current), cap, start);
                assert_eq!(root_backdrop_remaining_at(current, finish), Some(Duration::from_nanos(6_666_667)));
            }
            {
                let _retained = enter_frame_cap_wait_at(Some(current), cap, late);
                assert_eq!(root_backdrop_remaining_at(&clone, finish), Some(Duration::from_nanos(6_666_667)));
                assert_eq!(FRAME_CAP_WAIT.get().unwrap().remaining_at(finish), Some(Duration::from_nanos(14_666_667)));
                assert!(root_backdrop_remaining_at(&independent, finish).is_none());
                {
                    let _other = enter_frame_cap_wait_at(Some(&independent), cap, late);
                    assert_eq!(root_backdrop_remaining_at(&independent, finish), Some(Duration::from_nanos(14_666_667)));
                    assert!(root_backdrop_remaining_at(current, finish).is_none());
                }
                assert_eq!(root_backdrop_remaining_at(current, finish), Some(Duration::from_nanos(6_666_667)));
                assert!(root_backdrop_remaining_at(current, start + Duration::from_millis(18)).is_none());
            }
            let _off = enter_frame_cap_wait_at(Some(current), None, late);
            assert!(root_backdrop_remaining_at(current, finish).is_none());
        });
        frames.finish(&mut out);
        let child = egui::ViewportId::from_hash_of("m36m-independent-child");
        let mut raw = egui::RawInput { viewport_id: child, ..Default::default() };
        raw.viewports.entry(child).or_default().parent = Some(egui::ViewportId::ROOT);
        let mut out = ctx.run_ui(raw, |ui| {
            let _child = enter_frame_cap_wait_at(Some(ui.ctx()), cap, late);
            assert!(root_backdrop_remaining_at(ui.ctx(), finish).is_none());
            assert_eq!(FRAME_CAP_WAIT.get().unwrap().remaining_at(finish), Some(Duration::from_nanos(14_666_667)));
        });
        frames.finish(&mut out);
        let next = start + Duration::from_secs(1);
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let _next = enter_frame_cap_wait_at(Some(ui.ctx()), cap, next);
            assert_ne!(Some(root_scroll_owner(ui.ctx())), old_owner);
            assert_eq!(root_backdrop_remaining_at(ui.ctx(), next + Duration::from_millis(2)),
                Some(Duration::from_nanos(14_666_667)));
        });
        frames.finish(&mut out);
        assert!(root_backdrop_remaining_at(&ctx, next).is_none());
        assert_eq!(FRAME_CAP_WAIT.get(), None);
    }

    #[test]
    fn w53_m43d_root_backdrop_clock_rollback_reanchors_without_rearming_parked_root() {
        let ctx = egui::Context::default();
        let mut frames = crate::test_textures::FrameTextures::default();
        let new_epoch = Instant::now() + Duration::from_secs(1);
        let stale_start = new_epoch + Duration::from_secs(90);
        let paint = Duration::from_millis(5);
        let cap = Some(CAP_60FPS_INTERVAL);
        let mut wake = RootReturnWake::default();
        let mut pacer = FramePacerState::new();

        // An independent drawer may unpark callbacks while ROOT is covered.
        assert!(!wake.observe(true, true, true, false, None, Some(true)));
        assert!(!wake.observe(true, false, true, false, None, Some(true)));
        assert!(wake.observe(true, false, true, false, Some(true), Some(false)));
        assert!(!wake.observe(true, false, true, true, Some(true), Some(false)));

        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            {
                let _sizing = enter_frame_cap_wait_at(Some(ctx), cap, stale_start);
                // Entering a discarded sizing pass does not publish a wake.
                assert_eq!(pacer.plan_repaint_for(&[], 0), RepaintPlan::WaitForEvent);
            }
            {
                let _first = enter_frame_cap_wait_at(Some(ctx), cap, new_epoch);
                let due = root_backdrop_remaining_at(ctx, new_epoch + paint);
                assert_eq!(due, Some(CAP_60FPS_INTERVAL - paint));

                // Same-frame real input still uses its own current pass budget.
                assert_eq!(
                    pacer.plan_repaint_for(&[RepaintReason::UserInput], 1)
                        .effective_delay(FRAME_CAP_WAIT.get().unwrap().remaining_at(new_epoch + paint)),
                    due,
                );
            }
            {
                let _retained = enter_frame_cap_wait_at(Some(ctx), cap, new_epoch + paint);
                assert_eq!(
                    root_backdrop_remaining_at(ctx, new_epoch + paint * 2),
                    Some(CAP_60FPS_INTERVAL - paint * 2),
                );
                // A forward jump misses the old slot; it never appends a
                // new full interval or turns an idle frame into a request.
                let due = root_backdrop_remaining_at(ctx, stale_start);
                assert_eq!(due, None);
                assert_eq!(pacer.plan_repaint_for(&[], 2).effective_delay(due), None);
            }
        });
        frames.finish(&mut out);
    }

    #[test]
    fn drawer_page_marker_is_scoped_and_restores_nested_passes() {
        let mut pacer = FramePacerState::new();
        pacer.begin_frame();
        assert!(!drew_drawer_page());
        with_drawer_pass(|| {
            assert!(!drew_drawer_page());
            pacer.begin_frame();
            with_drawer_pass(|| assert!(!drew_drawer_page()));
            assert!(drew_drawer_page());
        });
        assert!(!drew_drawer_page());
    }

    #[test]
    fn w15_idle_drm_root_requires_game_and_absent_drawer() {
        assert_eq!(background_root_plan(true,true,true,false), Some(RepaintPlan::WaitForEvent));
        for state in [(false,true,true,false), (true,false,true,false),
                      (true,true,false,false), (true,true,true,true)] {
            assert_eq!(background_root_plan(state.0,state.1,state.2,state.3), None);
        }
    }

    #[test]
    fn m42n_notice_to_drawer_then_visible_root_latches_first_return() {
        for period in [NATIVE_120HZ_INTERVAL, CAP_60FPS_INTERVAL] {
            let parked_at = Instant::now();
            let resume = parked_at + Duration::from_secs(90);
            let mut wake = RootReturnWake::default();
            let mut pacer = FramePacerState::new();
            let mut requests = Vec::new();
            assert!(!wake.observe(true, true, true, false, None, Some(true)));
            let notice_start = resume - Duration::from_secs(5);

            // Notice ends as the independent drawer opens. ROOT is still
            // covered on that pass and receives positive focus one tick later.
            for (frame, when, overlay, focused, covered) in [
                (0, resume - Duration::from_millis(1), false, false, true),
                (1, resume, true, false, true),
                (2, resume + period, true, true, false),
                (3, resume + period * 2, true, true, false),
                (4, resume + period * 500, true, true, false),
            ] {
                let obscured = root_obscured(false, Some(focused), Some(covered), true);
                let quiet = background_root_plan(true, true, obscured, overlay).is_some();
                if wake.observe(true, quiet, true, false, Some(focused), Some(covered)) {
                    requests.push((frame, when.duration_since(resume)));
                }
                let age = when.duration_since(notice_start).as_millis() as u32;
                assert_eq!(native_notice_slot_wait(age, 5_000, true, false, true),
                    (frame == 0).then_some(Duration::from_millis(1)));
                assert_eq!(pacer.plan_repaint_for(&[], frame), RepaintPlan::WaitForEvent);
            }
            assert_eq!(requests, [(2, period)], "only the first visible ROOT frame, at {period:?}");
            let budget = FrameCapBudget { started: resume + period, interval: period };
            assert_eq!(budget.remaining_at(resume + period + Duration::from_millis(2)),
                Some(period - Duration::from_millis(2)));
            assert_eq!(budget.remaining_at(resume + period * 500), None);
        }
    }

    #[test]
    fn m42n_root_return_is_instance_local_and_rearms_only_on_root_park() {
        let mut first = RootReturnWake::default();
        let mut other = RootReturnWake::default();
        let parked = |w: &mut RootReturnWake| w.observe(true, true, true, false, None, Some(true));
        let visible = |w: &mut RootReturnWake| w.observe(true, false, true, false, Some(true), Some(false));
        let ended = |w: &mut RootReturnWake| w.observe(true, false, false, false, None, Some(true));
        assert!(!visible(&mut first));
        assert!(!parked(&mut first));
        assert!(!first.observe(false, false, true, true, Some(true), Some(false)));
        assert!(!first.observe(false, false, false, false, None, None));
        assert!(!first.observe(true, false, true, true, Some(true), Some(true)));
        assert!(!visible(&mut other));
        assert!(visible(&mut first));
        assert!(!visible(&mut first));
        assert!(!ended(&mut first));
        assert!(!parked(&mut first));
        // Covered drawer closes/reopens before game end. Neither consumes the
        // token or causes a periodic wake; game end keeps its unconditional one-shot.
        assert!(!first.observe(true, false, true, false, None, None));
        assert!(!parked(&mut first));
        assert!(ended(&mut first));
        assert!(!ended(&mut first));
        assert!(!visible(&mut first));
    }

    #[test]
    fn w52_native_root_return_uses_viewport_focus_once_after_long_idle(){
        let mut pacer=FramePacerState::new();
        let mut wake=RootReturnWake::default();
        let mut returns=0;
        // Real viewport focus can precede raw focus on the return event.
        // Game overlay and close do not grant root focus by themselves.
        let timeline=[
            (0,true,false,Some(false),Some(true),false,false),
            (8_333,true,false,Some(false),Some(true),false,false),
            (60_000,true,false,Some(false),Some(true),true,false),
            (60_008,true,false,Some(false),Some(true),false,false),
            (120_000,true,false,Some(true),Some(false),false,true),
            (120_008,true,true,Some(true),Some(false),false,false),
            (120_016,true,true,Some(true),Some(false),false,false),
            (120_024,true,true,Some(true),Some(true),false,false),
            (180_000,false,false,Some(false),Some(true),false,true),
            (180_008,false,true,Some(true),Some(false),false,false),
        ];
        for (ms,game,raw,focus,occluded,overlay,expected) in timeline {
            let obscured=root_obscured(raw,focus,occluded,game);
            let quiet=background_root_plan(true,game,obscured,overlay).is_some();
            let request=wake.observe(true,quiet,game,raw,focus,occluded);
            assert_eq!(request,expected,"timeline {ms}ms");
            returns+=usize::from(request);
            assert_eq!(pacer.plan_repaint_for(&[],ms),RepaintPlan::WaitForEvent);
        }
        assert_eq!(returns,2); // one real focus return and one game-end
        assert!(root_return_requires_repaint(true,false,true,true,None,None));
        assert!(!root_return_requires_repaint(true,false,true,true,Some(true),Some(true)));
        assert!(!root_return_requires_repaint(true,false,true,false,None,None));
        // Long idle then one actual controller event still requests next
        // frame immediately; no old timer needs to elapse, no idle spin.
        assert_eq!(pacer.plan_repaint_for(&[RepaintReason::UserInput],240_000),RepaintPlan::ImmediateNextFrame);
        assert_eq!(pacer.plan_repaint_for(&[],240_009),RepaintPlan::WaitForEvent);
    }

    #[test]
    fn m57e_terminal_drawer_frame_parks_on_viewport_focus_loss_before_raw_catches_up() {
        // egui-winit samples viewport focus from the window; RawInput focus
        // is updated by the separate focus event. Occlusion can be unknown.
        let ctx = egui::Context::default();
        let root = egui::ViewportId::ROOT;
        let mut wake = RootReturnWake::default();
        let mut pacer = FramePacerState::new();
        let origin = Instant::now();
        let mut frame = |ms: u64, hz: u32, capped: bool, drawer: bool, raw: bool,
                         focus: Option<bool>, covered: Option<bool>, input: bool| {
            let mut sample = egui::RawInput {
                time: Some(ms as f64 / 1000.0), predicted_dt: 1.0 / hz as f32,
                focused: raw, ..Default::default()
            };
            let viewport = sample.viewports.entry(root).or_default();
            viewport.focused = focus;
            viewport.occluded = covered;
            let mut quiet = false;
            let mut out = ctx.run_ui(sample, |ui| {
                let ctx = ui.ctx();
                let obscured = ctx.input(|i| root_obscured(
                    i.raw.focused, i.viewport().focused, i.viewport().occluded, true));
                quiet = background_root_plan(true, true, obscured, drawer).is_some();
                wake.publish(ctx, quiet, true);
                if quiet { return; }
                pacer.begin_frame();
                if input { pacer.mark_reason(RepaintReason::UserInput); }
                let at = origin + Duration::from_millis(ms);
                let _cap = enter_frame_cap_wait_at(Some(ctx), cap_fps_wait(capped, None), at);
                pacer.plan_repaint(ms).apply_root_backdrop_at(ctx, at, false);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            (quiet, out.viewport_output[&root].repaint_delay)
        };
        for ms in [0, 9, 18] {
            frame(ms, 120, false, false, true, Some(true), Some(false), false);
        }
        // Last private menu closed; stale raw focus cannot keep ROOT ticking.
        // The next reopen briefly unmutes ROOT callbacks but is not a return.
        for covered in [None, Some(false)] {
            assert_eq!(frame(27, 120, false, false, true, Some(false), covered, true),
                (true, Duration::MAX));
            assert_eq!(frame(27, 60, true, true, true, Some(false), covered, false),
                (false, Duration::MAX), "private drawer must not spend ROOT's wake");
        }
        // An externally delivered focus/input after a long pause beats the
        // new frame cap once, without waiting for the stale event-side focus.
        assert_eq!(frame(91_000, 60, true, false, false, Some(true), None, true),
            (false, Duration::from_nanos(1)));
        assert_eq!(frame(91_000, 120, false, false, true, Some(true), None, false),
            (false, Duration::MAX));
    }

    #[test]
    fn w45_last_drawer_close_parks_only_the_covered_game_root() {
        // Exact predicates used by SteamApp::quiet_game_root after odin::logic.
        // An independently displayed HUD is not a reason to spin the launcher.
        let mut pacer = FramePacerState::new();
        use crate::bigpicture::perf_hud_layout::PerfOverlayLevel;
        for (index, level) in PerfOverlayLevel::ALL.into_iter().enumerate() {
            // All four HUD layouts and Off keep the same underlying
            // focus/ROOT predicate (not a render proof).
            assert_eq!(level as usize, index);
            assert_eq!(level.is_visible(), index != 0);
            assert_eq!(background_root_plan(true, true, true, true), None);
            assert_eq!(background_root_plan(true, true, true, false),
                Some(RepaintPlan::WaitForEvent));
            assert_eq!(background_root_plan(true, false, true, false), None);
            assert_eq!(background_root_plan(true, true, false, false), None);
        }
        assert_eq!(pacer.plan_repaint_for(&[RepaintReason::ActiveAnimation], 0),
            RepaintPlan::ImmediateNextFrame);
        // When this really is the visible launcher again, plans are fresh,
        // not a stale quiet-game plan surviving a return/focus event.
        assert_eq!(pacer.plan_repaint_for(&[RepaintReason::UserInput], 9),
            RepaintPlan::ImmediateNextFrame);
        assert_eq!(pacer.plan_repaint_for(&[], 18), RepaintPlan::WaitForEvent);
    }

    #[test]
    fn active_animation_and_interaction_pace_immediately() {
        let mut pacer = FramePacerState::new();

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
        let mut pacer = FramePacerState::new();

        // Frame 1: active scroll momentum -> immediate cadence.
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
        let mut pacer = FramePacerState::new();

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
        let mut pacer = FramePacerState::new().with_telemetry_coalesce_ms(250);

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
        let mut pacer = FramePacerState::new().with_telemetry_coalesce_ms(250);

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
    fn idle_wakeup_suppression_handles_multiple_deadlines_and_clock_rollback() {
        let mut pacer = FramePacerState::new().with_telemetry_coalesce_ms(250);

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

    #[test]
    fn cap_fps_paces_active_frames_without_waking_idle_or_shortening_timers() {
        assert_eq!(cap_fps_wait(false, Some(Duration::from_millis(4))), None);
        // The old assertions for none/17ms/6.667ms now describe elapsed
        // rendering from THIS frame's guard, not the previous frame's
        // interval. Every enabled frame starts with its full exact budget.
        for previous in [None,Some(Duration::from_millis(17)),Some(Duration::from_micros(6_667))] {
            assert_eq!(cap_fps_wait(true,previous),Some(CAP_60FPS_INTERVAL));
        }
        let start=Instant::now();
        let budget=FrameCapBudget {started:start,interval:CAP_60FPS_INTERVAL};
        assert_eq!(budget.remaining_at(start),Some(CAP_60FPS_INTERVAL));
        assert_eq!(budget.remaining_at(start+Duration::from_millis(17)),None);
        assert_eq!(budget.remaining_at(start+Duration::from_micros(6_667)),
            Some(Duration::from_nanos(9_999_667)));

        let cap = Some(Duration::from_millis(10));
        assert_eq!(RepaintPlan::ImmediateNextFrame.effective_delay(None), Some(Duration::ZERO));
        assert_eq!(RepaintPlan::ImmediateNextFrame.effective_delay(cap), cap);
        assert_eq!(
            RepaintPlan::AfterDurationMs(45_000).effective_delay(cap),
            Some(Duration::from_millis(45_000)),
            "60 fps cap must never shorten slower idle timers"
        );
        assert_eq!(
            RepaintPlan::WaitForEvent.effective_delay(cap),
            None,
            "60 fps cap must never wake an idle WaitForEvent frame"
        );

        // Guard restores previous thread-local budget on nested scopes and drop.
        assert_eq!(FRAME_CAP_WAIT.get(), None);
        {
            let _outer = enter_frame_cap_wait_at(None,cap,start);
            let original=Some(FrameCapBudget {started:start,interval:cap.unwrap()});
            assert_eq!(FRAME_CAP_WAIT.get(), original);
            {
                let _inner = enter_frame_cap_wait_at(None,Some(Duration::ZERO),start+Duration::from_millis(1));
                assert_eq!(FRAME_CAP_WAIT.get(), None);
            }
            assert_eq!(FRAME_CAP_WAIT.get(), original);
            {
                let later=start+Duration::from_millis(5);
                let _inner=enter_frame_cap_wait_at(None,Some(CAP_60FPS_INTERVAL),later);
                assert_eq!(FRAME_CAP_WAIT.get(),Some(FrameCapBudget {started:later,interval:CAP_60FPS_INTERVAL}));
            }
            assert_eq!(FRAME_CAP_WAIT.get(), original);
        }
        assert_eq!(FRAME_CAP_WAIT.get(), None);
        // The unchanged production entry really samples a current start,
        // not an old frame timestamp or just a duration stored in TLS.
        {
            let before=Instant::now();
            let _live=enter_frame_cap_wait(&egui::Context::default(),Some(CAP_60FPS_INTERVAL));
            let after=Instant::now();
            let observed=FRAME_CAP_WAIT.get().unwrap();
            assert!(before<=observed.started && observed.started<=after);
            assert_eq!(observed.interval,CAP_60FPS_INTERVAL);
        }
        assert_eq!(FRAME_CAP_WAIT.get(), None);
    }


    #[test]
    fn m48v_input_burst_60_120_switches_exact_budget_without_stale_idle_wake() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let mut pacer=FramePacerState::new();
        let mut wake=RootReturnWake::default();
        let start=Instant::now();
        let root=egui::ViewportId::ROOT;
        let callbacks=std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink=callbacks.clone();
        ctx.set_request_repaint_callback(move |info| {
            sink.lock().unwrap().push((info.viewport_id,info.delay));
        });
        let mut elapsed=Duration::ZERO;
        let mut previous=None;
        let mut frame=|period:Duration, gap:Duration, quiet:bool, focus:bool,
                       capped:bool, inputs:u8, cost:Duration, clock:bool| {
            elapsed+=gap;
            let at=start+elapsed;
            let prior=previous.map(|last:Instant|at.duration_since(last));
            previous=Some(at);
            callbacks.lock().unwrap().clear();
            let mut raw=egui::RawInput{time:Some(elapsed.as_secs_f64()),
                predicted_dt:period.as_secs_f32(),focused:false,..Default::default()};
            let viewport=raw.viewports.entry(root).or_default();
            viewport.focused=Some(focus);
            viewport.occluded=Some(quiet);
            let mut out=ctx.run_ui(raw,|ui| {
                let current=ui.ctx();
                let covered=current.input(|i|root_obscured(i.raw.focused,
                    i.viewport().focused,i.viewport().occluded,true));
                let parked=background_root_plan(true,true,covered,false).is_some();
                assert_eq!(parked,quiet);
                wake.publish(current,parked,true);
                if parked{return;}
                pacer.begin_frame();
                for _ in 0..inputs {pacer.mark_reason(RepaintReason::UserInput);}
                if clock {pacer.set_clock_boundary_ms(45_000);}
                let _guard=enter_frame_cap_wait_at(Some(current),cap_fps_wait(capped,prior),at);
                let plan=pacer.plan_repaint(elapsed.as_millis() as u64);
                let expected=if inputs>0 {RepaintPlan::ImmediateNextFrame}
                    else if clock {RepaintPlan::AfterDurationMs(45_000)}
                    else {RepaintPlan::WaitForEvent};
                assert_eq!(plan,expected);
                plan.apply_root_backdrop_at(current,at+cost,false);
            });
            textures.finish(&mut out);
            (out.viewport_output[&root].repaint_delay,
             std::mem::take(&mut *callbacks.lock().unwrap()))
        };
        let p120=NATIVE_120HZ_INTERVAL;
        let p60=CAP_60FPS_INTERVAL;
        // Initial egui layout consumption must not be mistaken for a timer.
        for _ in 0..3 {frame(p120,p120,false,true,false,0,Duration::ZERO,false);}
        assert_eq!(frame(p60,p60,false,true,true,0,Duration::ZERO,true).0,
            Duration::from_secs(45));
        let (parked,sent)=frame(p60,p60,true,false,false,0,Duration::ZERO,false);
        assert_eq!(parked,Duration::MAX);
        assert!(sent.is_empty());
        let (parked,sent)=frame(p60,Duration::from_secs(91),true,false,true,0,Duration::ZERO,false);
        assert_eq!(parked,Duration::MAX);
        assert!(sent.is_empty());
        // Viewport focus leads raw focus after low-power pause. The wake is one
        // honest visible return, not a recurring timer; rapid gamepad events
        // share that frame rather than copying the previous long interval.
        let (resumed,sent)=frame(p120,p120,false,true,true,16,Duration::from_millis(2),false);
        assert_eq!(resumed,Duration::from_nanos(1));
        assert_eq!(sent,[(root,Duration::from_nanos(1))]);
        // Many events in each actual frame coalesce into a single scheduled
        // callback. Cap tracks THIS frame at 60 Hz even with a 120 Hz source;
        // no old 91-second idle interval or prior display-rate estimate.
        for tick in 0..48 {
            let period=if tick%2==0 {p120} else {p60};
            let cost=match tick%4 {
                0=>Duration::from_nanos(1),
                1=>p120,
                2=>p60-Duration::from_nanos(1),
                _=>Duration::from_millis(3),
            };
            let (delay,sent)=frame(period,period,false,true,true,64,cost,tick%3==0);
            let expected=p60-cost;
            assert_eq!(delay,expected,"tick={tick}");
            assert_eq!(sent,[(root,expected)],"tick={tick}");
        }
        let (settled,sent)=frame(p60,p60,false,true,true,0,Duration::ZERO,false);
        assert_eq!(settled,Duration::MAX);
        assert!(sent.is_empty());
        // Uncapped immediate follows the actual callback, never a stale cap.
        // egui intentionally arms its existing extra zero-delay settle pass;
        // the pacer does not add a timer or a third frame.
        for period in [p120,p60,p120] {
            let (active,_)=frame(period,period,false,true,false,8,Duration::from_millis(2),false);
            assert_eq!(active,Duration::ZERO);
        }
        let (one_settle,_)=frame(p120,p120,false,true,false,0,Duration::ZERO,false);
        assert_eq!(one_settle,Duration::ZERO);
        let (idle,sent)=frame(p120,p120,false,true,false,0,Duration::ZERO,false);
        assert_eq!(idle,Duration::MAX);
        assert!(sent.is_empty());
        // Exactly at, and just beyond, the 60 Hz budget edge: a late
        // foreground frame never sleeps a full extra interval and never arms
        // a second pacing timer. The same egui settle behavior is retained.
        for (period,cost) in [(p120,p60),(p60,p60+Duration::from_nanos(1))] {
            let (late,_)=frame(period,period,false,true,true,32,cost,false);
            assert_eq!(late,Duration::ZERO);
            let (one_settle,_)=frame(period,period,false,true,true,0,Duration::ZERO,false);
            assert_eq!(one_settle,Duration::ZERO);
            let (idle,sent)=frame(period,period,false,true,true,0,Duration::ZERO,false);
            assert_eq!(idle,Duration::MAX);
            assert!(sent.is_empty());
        }
        // Return from an uncapped idle directly to a capped controller frame.
        let (capped,sent)=frame(p60,p60,false,true,true,12,p120,false);
        assert_eq!(capped,p60-p120);
        assert_eq!(sent,[(root,p60-p120)]);
        let (idle,sent)=frame(p60,p60,false,true,true,0,Duration::ZERO,true);
        assert_eq!(idle,Duration::from_secs(45));
        assert_eq!(sent,[(root,Duration::from_secs(45))]);
    }

    #[test]
    fn m48v_budget_boundary_and_rate_switch_do_not_append_a_second_interval() {
        let start=Instant::now();
        let mut pacer=FramePacerState::new();
        for previous in [None,Some(NATIVE_120HZ_INTERVAL),Some(CAP_60FPS_INTERVAL),
                         Some(Duration::from_secs(91))] {
            for cost in [Duration::ZERO,NATIVE_120HZ_INTERVAL,
                CAP_60FPS_INTERVAL-Duration::from_nanos(1),CAP_60FPS_INTERVAL,
                CAP_60FPS_INTERVAL+Duration::from_nanos(1),Duration::from_secs(1)] {
                let due=CAP_60FPS_INTERVAL.checked_sub(cost).filter(|d|!d.is_zero());
                let cap=cap_fps_wait(true,previous);
                let _guard=enter_frame_cap_wait_at(None,cap,start);
                let remaining=FRAME_CAP_WAIT.get().unwrap().remaining_at(start+cost);
                assert_eq!(remaining,due);
                pacer.begin_frame();
                for _ in 0..100 {pacer.mark_reason(RepaintReason::UserInput);}
                let plan=pacer.plan_repaint(0);
                assert_eq!(plan.effective_delay(remaining),Some(due.unwrap_or(Duration::ZERO)));
                pacer.begin_frame();
                assert_eq!(pacer.plan_repaint(1).effective_delay(remaining),None);
                let _unlimited=enter_frame_cap_wait_at(None,cap_fps_wait(false,previous),start);
                assert!(FRAME_CAP_WAIT.get().is_none());
                assert_eq!(plan.effective_delay(None),Some(Duration::ZERO));
            }
        }
    }

    #[test]
    fn w52_cap_deadline_uses_current_frame_not_prior_output_interval_or_paint_cost() {
        let anchor=Instant::now()+Duration::from_secs(1);
        let mut previous=None;
        let mut count=0_u64;
        let mut segment_start=anchor;
        let mut pacer=FramePacerState::new();
        for mhz in [59_940_u64,89_910,120_000,60_000,90_000,119_880] {
            let mut tick=0_u64;
            while tick<140 {
                tick+=if tick%17==9 {7}else{1};
                let start=segment_start+Duration::from_nanos(tick*1_000_000_000_000/mhz);
                let preceding=previous.map(|at|start.saturating_duration_since(at));
                previous=Some(start);
                let paint=match count%4 {0=>Duration::from_millis(2),1=>Duration::from_millis(7),
                    2=>Duration::from_millis(16),_=>Duration::from_millis(35)};
                count+=1;
                let now=start+paint;
                let capped=cap_fps_wait(true,preceding);
                let _scope=enter_frame_cap_wait_at(None,capped,start);
                let remaining=FRAME_CAP_WAIT.get().unwrap().remaining_at(now);
                let desired=CAP_60FPS_INTERVAL.checked_sub(paint).filter(|d|!d.is_zero());
                assert_eq!(remaining,desired);
                let plan=pacer.plan_repaint_for(&[RepaintReason::UserInput,RepaintReason::ActiveAnimation],count);
                assert_eq!(plan.effective_delay(remaining),Some(desired.unwrap_or(Duration::ZERO)));
                // Paint + sleep reaches the current frame's deadline, or
                // yields immediately at an already late finish.
                assert_eq!(paint+desired.unwrap_or(Duration::ZERO),paint.max(CAP_60FPS_INTERVAL));
                assert_eq!(pacer.plan_repaint_for(&[],count).effective_delay(remaining),None);
                pacer.begin_frame();
                pacer.set_clock_boundary_ms(45_000);
                assert_eq!(pacer.plan_repaint(count).effective_delay(remaining),Some(Duration::from_millis(45_000)));
                // Uncapped actual output callbacks, including 90Hz external,
                // are never replaced by a local nominal 120/60Hz sleep.
                let _uncapped=enter_frame_cap_wait_at(None,cap_fps_wait(false,preceding),start);
                assert_eq!(FRAME_CAP_WAIT.get(),None);
                assert_eq!(RepaintPlan::ImmediateNextFrame.effective_delay(None),Some(Duration::ZERO));
            }
            segment_start=previous.unwrap()+Duration::from_secs(1);
        }
        assert_eq!(FRAME_CAP_WAIT.get(),None);
        let clock=FrameCapBudget{started:anchor,interval:CAP_60FPS_INTERVAL};
        assert_eq!(clock.remaining_at(anchor-Duration::from_secs(1)),Some(CAP_60FPS_INTERVAL));
        assert_eq!(clock.remaining_at(anchor+Duration::from_secs(3600)),None);
    }
}

#[cfg(test)]
mod w21_output_budget_tests {
    use super::projected_output_excess as budget;
    #[test]
    fn refresh_is_a_budget_not_an_output_counter() {
        assert_eq!(budget(Some(60), Some(2), Some(119_880), Some(60)), None);
        assert_eq!(budget(Some(60), Some(2), Some(59_940), Some(120)), Some((60, 2, 60)));
        assert_eq!(budget(Some(60), Some(2), Some(u32::MAX), Some(60)), Some((60, 2, 60)));
        assert_eq!(budget(Some(60), Some(1), Some(60_000), None), None);
        assert_eq!(budget(None, Some(2), Some(60_000), None), None);
        assert_eq!(budget(Some(60), Some(2), None, None), None);
    }
}

#[cfg(test)]
#[test]
fn m54o_stacked_notice_boundaries_keep_root_return_independent() {
    use std::sync::{Arc, Mutex};

    let life = 5_000_u32;
    for (steam, enter, exit) in [(true, 300_u32, 4_700_u32), (false, 250, 4_600)] {
        // Three distinct original notice starts, not a phase clock reset on
        // a change of refresh, visibility, or slot ownership.
        let starts = [0, exit - 200, exit - 1];
        let wait = |now: u32, reduced, drawable| {
            starts.iter().filter_map(|&start| now.checked_sub(start))
                // Same per-notice calculation and min reduction as the
                // native_notice_wait caller. No Wayland slot is acquired.
                .filter_map(|age| native_notice_slot_wait(age, life, steam, reduced, drawable))
                .min()
        };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = egui::ViewportId::ROOT;
        let callbacks = Arc::new(Mutex::new(Vec::new()));
        let sink = callbacks.clone();
        ctx.set_request_repaint_callback(move |info| {
            sink.lock().unwrap().push((info.viewport_id, info.delay));
        });
        let mut root_wake = RootReturnWake::default();
        let mut pacer = FramePacerState::new();
        let epoch = Instant::now();
        let mut last = None;
        let mut root_frame = |ms:u32, hz:u32, covered:bool, focused:bool,
                              overlay:bool, cap:bool, input:bool, clock:bool| {
            let start = epoch + Duration::from_millis(u64::from(ms));
            let previous = last.map(|at| start.duration_since(at));
            last = Some(start);
            callbacks.lock().unwrap().clear();
            let mut raw = egui::RawInput {
                time: Some(f64::from(ms) / 1000.0),
                predicted_dt: 1.0 / hz as f32,
                // A stale raw-focus signal cannot beat explicit occlusion.
                focused: covered,
                ..Default::default()
            };
            let info = raw.viewports.entry(viewport).or_default();
            info.focused = Some(focused);
            info.occluded = Some(covered);
            let mut output = ctx.run_ui(raw, |ui| {
                let ctx = ui.ctx();
                let obscured = ctx.input(|i| root_obscured(
                    i.raw.focused, i.viewport().focused, i.viewport().occluded, true));
                let quiet = background_root_plan(true, true, obscured, overlay).is_some();
                root_wake.publish(ctx, quiet, true);
                if quiet { return; }
                pacer.begin_frame();
                if clock { pacer.set_clock_boundary_ms(45_000); }
                if input { pacer.mark_reason(RepaintReason::UserInput); }
                let _guard = enter_frame_cap_wait_at(Some(ctx), cap_fps_wait(cap, previous), start);
                pacer.plan_repaint(u64::from(ms))
                    .apply_root_backdrop_at(ctx, start + Duration::from_millis(2), false);
            });
            textures.finish(&mut output);
            (output.viewport_output[&viewport].repaint_delay,
             std::mem::take(&mut *callbacks.lock().unwrap()))
        };

        for ms in [0, 10, 20] {
            let _ = root_frame(ms, 120, false, true, false, false, false, false);
        }
        assert_eq!(root_frame(1000, 60, true, false, false, true, false, true),
            (Duration::MAX, vec![]));

        // The oldest notice is one millisecond before fade-out; a newer
        // notice is entering, the newest starts now. Their earliest wake
        // does not wake the parked ROOT or borrow its stale minute clock.
        assert_eq!(wait(exit - 1, false, true), Some(Duration::from_millis(1)));
        assert_eq!(root_frame(exit - 1, 90, true, false, false, true, false, true),
            (Duration::MAX, vec![]));
        let mixed = wait(exit, false, true).unwrap();
        assert!(mixed > Duration::ZERO && mixed < NATIVE_120HZ_INTERVAL * 2);

        // An independent foreground drawer opens without proving ROOT
        // visible. Its active notices cannot spend the pending ROOT return.
        assert_eq!(root_frame(exit, 120, true, true, true, false, false, false),
            (Duration::MAX, vec![]));

        // No drawable slot: earliest original expiry only; even a rate
        // change must not poll for animation frames or extend the notice.
        let expiry_only = Duration::from_millis(u64::from(life - exit - 1));
        assert_eq!(wait(exit + 1, false, false), Some(expiry_only));
        assert_eq!(wait(exit + 1, true, true), Some(expiry_only));
        assert_eq!(root_frame(exit + 1, 60, true, false, false, false, false, false),
            (Duration::MAX, vec![]));

        // Ready + viewport focus precedes raw focus. Notices immediately
        // sample their CURRENT ages (no catch-up), while ROOT returns once.
        let active = wait(exit + 2, false, true).unwrap();
        assert!(active > Duration::ZERO && active < NATIVE_120HZ_INTERVAL * 2);
        let restored = root_frame(exit + 2, 90, false, true, false, true, false, true);
        assert_eq!(restored.0, Duration::from_nanos(1));
        assert!(restored.1.contains(&(viewport, Duration::from_nanos(1))));
        assert_eq!(root_frame(exit + 3, 120, false, true, false, true, false, false),
            (Duration::MAX, vec![]), "stacked native notices cannot rearm the ROOT return");

        // Oldest terminal clear wins over other resident cards; ROOT's
        // current cap remains its own deadline even on a new input frame.
        assert_eq!(wait(life - 1, false, true), Some(Duration::from_millis(1)));
        let remaining = CAP_60FPS_INTERVAL - Duration::from_millis(2);
        assert_eq!(root_frame(life - 1, 60, false, true, false, true, true, false),
            (remaining, vec![(viewport, remaining)]));
        let next_fade = starts[1] + exit;
        assert_eq!(wait(life, false, true), Some(Duration::from_millis(u64::from(next_fade - life))));
        assert_eq!(root_frame(life, 90, false, true, false, false, false, false),
            (Duration::MAX, vec![]));

        assert_eq!(wait(next_fade - 1, false, true), Some(Duration::from_millis(1)));
        assert_eq!(wait(next_fade, false, true), Some(NATIVE_120HZ_INTERVAL));
        assert_eq!(wait(starts[1] + life - 1, false, true), Some(Duration::from_millis(1)));
        assert_eq!(wait(starts[2] + life - 1, false, true), Some(Duration::from_millis(1)));
        assert_eq!(wait(starts[2] + life, false, true), None);
        assert_eq!(wait(starts[2] + life + 120_000, false, false), None);
        assert_eq!(root_frame(starts[2] + life + 120_000, 120, false, true, false, true, false, false),
            (Duration::MAX, vec![]));
        // Independently pin each entry boundary before the next phase.
        assert_eq!(native_notice_slot_wait(enter - 1, life, steam, false, true),
            Some(Duration::from_millis(1)));
    }
}

#[cfg(test)]
#[test]
fn m54o_virtual_clock_walks_all_stacked_notice_edges_then_stops() {
    let life = 5_000_u32;
    for (steam, enter, exit) in [(true, 300_u32, 4_700_u32), (false, 250, 4_600)] {
        let starts = [0, exit - 200, exit - 1];
        let edges: Vec<u32> = starts.iter().flat_map(|&s| [s + enter, s + exit, s + life]).collect();
        // External display refresh observations cross resident and active
        // phases. They are samples of the original age, not new life clocks.
        let external = [starts[1], starts[2], exit + 87, life + 15, starts[1] + exit + 31];
        let mut now = 0_u32;
        let mut seen = Vec::new();
        let mut wakeups = 0;
        loop {
            seen.push(now);
            let mut live_ages = starts.iter().filter_map(|&s| now.checked_sub(s))
                .filter(|&age| age < life).peekable();
            let live = live_ages.peek().is_some();
            let resident = live && live_ages.clone().all(|age| (enter..exit).contains(&age));
            let wait = live_ages.filter_map(|age| native_notice_slot_wait(age, life, steam, false, true)).min();
            if !live { assert_eq!(wait, None); }
            if resident {
                let first_fade = starts.iter().filter_map(|&s| now.checked_sub(s)
                    .filter(|&age| (enter..exit).contains(&age)).map(|_| s + exit))
                    .min().unwrap();
                assert_eq!(wait, Some(Duration::from_millis(u64::from(first_fade - now))));
            }
            let timer = wait.map(|delay| {
                assert!(delay > Duration::ZERO);
                // Millisecond notice age is the production input. Observe
                // the first integer age no earlier than the scheduled time.
                let delta = u32::try_from(delay.as_nanos().div_ceil(1_000_000)).unwrap();
                let at = now + delta;
                let next_existing_edge = starts.iter().filter(|&&s| s <= now)
                    .flat_map(|&s| [s + enter, s + exit, s + life]).filter(|&e| e > now).min().unwrap();
                assert!(at <= next_existing_edge, "wake skipped phase boundary {next_existing_edge} at {now}");
                at
            });
            let event = external.into_iter().filter(|&at| at > now).min();
            let Some(next) = timer.into_iter().chain(event).min() else { break };
            assert!(next > now);
            now = next;
            wakeups += 1;
            assert!(wakeups < 500, "phase schedule must not spin on stacked cards");
        }
        assert_eq!(now, starts[2] + life, "no extra native deadline after the last clear");
        for edge in edges {
            assert!(seen.contains(&edge), "missed exact keyframe at {edge}");
        }
    }
}
