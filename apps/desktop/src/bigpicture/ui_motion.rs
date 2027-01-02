//! SteamOS-grade smooth handheld animation, easing, and reduced-motion engine.
//!
//! Provides deterministic, frame-pacer-friendly primitives for Big Picture:
//! - Smooth `egui::Rect` focus glide (`FocusRectSpring`) with strict `dt` clamping
//!   (`0.0..=0.05` s) so waking from sleep or a frame stall never overshoots or produces `NaN`.
//! - Strict `reduced_motion` support that snaps immediately in 0 ms with
//!   `is_animating() == false` (zero wasted frames).
//! - Steam-style four-stage `.FocusRing` animation (`SteamFocusRingAnim`).

use egui::{Rect, pos2};

/// Returns `true` when reduced-motion / instant-menus mode is active in `ctx` temp storage.
#[inline]
pub(crate) fn is_reduced_motion_ctx(ctx: &egui::Context) -> bool {
    ctx.data(|d| {
        d.get_temp::<bool>(egui::Id::unique("aurora_reduced_motion"))
            .unwrap_or(false)
    })
}

/// Publishes the current `bigpicture_instant_menus` / reduced-motion preference to `ctx`.
#[inline]
pub(crate) fn set_reduced_motion_ctx(ctx: &egui::Context, enabled: bool) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_reduced_motion"), enabled));
}

/// Maximum per-frame delta time accepted by any motion primitive (50 ms / 20 FPS floor).
///
/// Prevents sleep/wake jumps or GC/OS pauses from causing wild overshoot or `NaN`.
pub const MAX_DT_SECS: f32 = 0.05;

/// Popped scale for a focused game capsule card.
pub const CARD_SCALE_FOCUSED: f32 = 1.04;

const RECT_EPSILON_PX: f32 = 0.25;

/// Clamp a frame delta time strictly into `0.0..=0.05` seconds.
///
/// Non-finite (`NaN`, `±inf`) and negative inputs safely clamp to `0.0`.
#[inline]
pub fn clamp_dt(dt: f32) -> f32 {
    if !dt.is_finite() || dt <= 0.0 {
        0.0
    } else {
        dt.min(MAX_DT_SECS)
    }
}

/// Cubic ease-out curve: `1.0 - (1.0 - t)^3`, strictly bounded to `[0.0, 1.0]`.
#[inline]
pub fn ease_out_cubic(t: f32) -> f32 {
    if !t.is_finite() {
        return if t.is_infinite() && t.is_sign_positive() {
            1.0
        } else {
            0.0
        };
    }
    let clamped = t.clamp(0.0, 1.0);
    let inv = 1.0 - clamped;
    (1.0 - inv * inv * inv).clamp(0.0, 1.0)
}

/// Compare at the pose sampler's f32 precision so a frame at the nominal
/// end of a motion cannot request an extra repaint.
#[inline]
pub(super) fn motion_before_terminal(now: f64, start: f64, duration: f32) -> bool {
    ((now - start) as f32) < duration
}

/// Evaluate a CSS `cubic-bezier(x1, y1, x2, y2)` timing function at normalized
/// time `t` in `[0.0, 1.0]` using safeguarded Newton-Raphson + bisection.
fn eval_cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    eval_cubic_bezier_unclamped(x1, y1, x2, y2, t).clamp(0.0, 1.0)
}

// Keep the CSS time domain bounded but allow an elastic output for position
// animations. Opacity and other bounded consumers retain the wrapper above.
fn eval_cubic_bezier_unclamped(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    if !t.is_finite() {
        return if t.is_infinite() && t.is_sign_positive() {
            1.0
        } else {
            0.0
        };
    }
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }

    let cx = 3.0 * x1;
    let bx = 3.0 * (x2 - x1) - cx;
    let ax = 1.0 - cx - bx;

    let cy = 3.0 * y1;
    let by = 3.0 * (y2 - y1) - cy;
    let ay = 1.0 - cy - by;

    let sample_x = |u: f32| ((ax * u + bx) * u + cx) * u;
    let sample_dx = |u: f32| (3.0 * ax * u + 2.0 * bx) * u + cx;
    let sample_y = |u: f32| ((ay * u + by) * u + cy) * u;

    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    let mut u = t;

    for _ in 0..8 {
        let err = sample_x(u) - t;
        if err.abs() < 1e-6 {
            break;
        }
        if err < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        let dx = sample_dx(u);
        let next = if dx.abs() > 1e-6 {
            u - err / dx
        } else {
            0.5 * (lo + hi)
        };
        u = if next > lo && next < hi {
            next
        } else {
            0.5 * (lo + hi)
        };
    }

    for _ in 0..12 {
        let err = sample_x(u) - t;
        if err.abs() < 1e-6 {
            break;
        }
        if err < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        u = 0.5 * (lo + hi);
    }

    sample_y(u)
}

/// Verbatim SteamOS `sp.css` item-focus timing curve:
/// `cubic-bezier(0.17, 0.45, 0.14, 0.83)`.
#[inline]
pub fn cubic_bezier_steam_focus(t: f32) -> f32 {
    eval_cubic_bezier(0.17, 0.45, 0.14, 0.83, t)
}

/// SteamOS mod 2053 thumb timing: 200 ms, elastic translation (not opacity).
#[inline]
pub(crate) fn cubic_bezier_steam_toggle(t: f32) -> f32 {
    eval_cubic_bezier_unclamped(0.1, 0.12, 0.53, 1.72, t)
}

/// The horizontal content rail uses distinct CSS timing functions for
/// outgoing and incoming ink. Keep one bounded evaluator for both ordinary
/// and redirected segments; changing the segment origin never changes its curve.
#[inline]
pub(super) fn css_tab_transition(t: f32, entering: bool) -> f32 {
    if entering {
        eval_cubic_bezier(0.0, 0.0, 0.1, 1.0, t)
    } else {
        eval_cubic_bezier(0.6, 0.0, 1.0, 1.0, t)
    }
}

/// A previous tab paint may be reused only from the immediately preceding
/// egui paint pass, not merely the preceding logical frame. A discarded
/// layout can otherwise leave a source that was never actually displayed.
pub(super) fn tab_motion_adjacent_pass(old_frame: u64, old_pass: u64, frame: u64, pass: u64) -> bool {
    frame >= old_frame && frame - old_frame <= 1 && old_pass.checked_add(1) == Some(pass)
}

/// A pointer contact beginning on translated ink owns neither the later
/// stationary hit nor a second paint of the same down edge. Carry only the
/// narrow, same-visit contact proof; idle held frames need not block input.
pub(super) fn tab_motion_contact_fence(
    inherited: bool, moving: bool, retired: bool,
    down: bool, pressed: bool, released: bool,
) -> (bool, bool) {
    let block = inherited || (moving && (down || released))
        || (retired && (pressed || released));
    let carry = down && !released && (block || retired);
    (block, carry)
}

#[cfg(test)]
#[test]
fn w52_tab_motion_pass_and_contact_reject_skipped_paint_and_late_release() {
    assert!(tab_motion_adjacent_pass(8, 11, 8, 12));
    assert!(tab_motion_adjacent_pass(8, 11, 9, 12));
    assert!(!tab_motion_adjacent_pass(8, 11, 9, 13)); // skipped final pass
    assert!(!tab_motion_adjacent_pass(8, 11, 10, 12)); // hidden body frame
    assert!(!tab_motion_adjacent_pass(9, 11, 8, 12)); // stale frame
    assert!(!tab_motion_adjacent_pass(8, u64::MAX, 9, 0));
    assert_eq!(tab_motion_contact_fence(false,true,false,true,true,false),(true,true));
    assert_eq!(tab_motion_contact_fence(false,false,true,true,false,false),(false,true));
    assert_eq!(tab_motion_contact_fence(false,false,true,true,true,false),(true,true));
    assert_eq!(tab_motion_contact_fence(false,false,true,false,false,true),(true,false));
    assert_eq!(tab_motion_contact_fence(false,false,false,true,true,false),(false,false));
    assert_eq!(tab_motion_contact_fence(false,false,false,false,false,true),(false,false));
}

/// Standard CSS ease-out for bounded control translation/scale.
#[inline]
pub(super) fn css_ease_out(t: f32) -> f32 {
    eval_cubic_bezier(0.0, 0.0, 0.58, 1.0, t)
}

#[inline]
fn css_ease(t: f32) -> f32 {
    eval_cubic_bezier(0.25, 0.1, 0.25, 1.0, t)
}

#[inline]
fn css_ease_in_out(t: f32) -> f32 {
    eval_cubic_bezier(0.42, 0.0, 0.58, 1.0, t)
}

/// Linear interpolation between `a` and `b` with `t` clamped to `[0.0, 1.0]`.
///
/// Hardened against non-finite inputs (`NaN`, `±inf`) and large-magnitude
/// `b - a` overflow so interpolation never produces `NaN` or `±inf`.
#[inline]
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else if t.is_infinite() && t.is_sign_positive() {
        1.0
    } else {
        0.0
    };
    match (a.is_finite(), b.is_finite()) {
        (false, false) => return 0.0,
        (false, true) => return b,
        (true, false) => return a,
        (true, true) => {}
    }
    if t <= 0.0 {
        return a;
    }
    if t >= 1.0 {
        return b;
    }
    let res = a + (b - a) * t;
    if res.is_finite() {
        res
    } else {
        let alt = a * (1.0 - t) + b * t;
        if alt.is_finite() {
            alt
        } else if t < 0.5 {
            a
        } else {
            b
        }
    }
}

#[inline]
fn rect_is_finite(rect: Rect) -> bool {
    rect.min.x.is_finite()
        && rect.min.y.is_finite()
        && rect.max.x.is_finite()
        && rect.max.y.is_finite()
}

/// A wake belongs to focus motion only if its remaining ink can reach the
/// painter's actual clip. The bounded focus glide interpolates between the
/// current rectangle and the current target without overshoot. Consider the
/// remaining sweep so a glide entering the clip will still paint.
/// The caller supplies the outer stroke/feather extent of its real painter.
pub(super) fn focus_motion_may_reach_clip(
    current: Rect, target: Option<Rect>, clip: Rect, outset: f32,
) -> bool {
    if [clip.min.x, clip.min.y, clip.max.x, clip.max.y].iter().any(|x| x.is_nan()) {
        return true;
    }
    if !clip.is_positive() {
        return false;
    }
    if !rect_is_finite(current)
        || target.is_some_and(|r| !rect_is_finite(r))
        || !outset.is_finite()
        || outset < 0.0
    {
        return true;
    }
    let swept = target.map_or(current, |target| current.union(target)).expand(outset);
    if !rect_is_finite(swept) {
        return true;
    }
    if !swept.intersects(clip) {
        return false;
    }
    let Some(target) = target else {
        return true;
    };
    if current.is_negative() || target.is_negative() || !rect_is_finite(clip) {
        return true;
    }

    // The bounding box can cover a corner that a diagonal glide never visits.
    // Each edge is linear in the same eased progress. Narrow its intersecting
    // progress interval against all four clip edges, including the ink outset.
    // Round outwards to leave room for the f32 pose and painter arithmetic.
    let mut enter = 0.0_f64;
    let mut leave = 1.0_f64;
    for (from, to, edge, side) in [
        (current.min.x, target.min.x, clip.max.x, 1.0),
        (current.max.x, target.max.x, clip.min.x, -1.0),
        (current.min.y, target.min.y, clip.max.y, 1.0),
        (current.max.y, target.max.y, clip.min.y, -1.0),
    ] {
        let span = from.abs().max(to.abs()).max(edge.abs()).max(outset).max(1.0);
        let slack = f64::from(outset) + 8.0 * f64::from(f32::EPSILON) * f64::from(span);
        let gap = |value| side * (f64::from(value) - f64::from(edge)) - slack;
        let (from, to) = (gap(from), gap(to));
        if from > 0.0 {
            if to > 0.0 {
                return false;
            }
            enter = enter.max(from / (from - to));
        } else if to > 0.0 {
            leave = leave.min(from / (from - to));
        }
    }
    enter <= leave
}

#[inline]
fn rect_approx_eq(a: Rect, b: Rect, eps: f32) -> bool {
    (a.min.x - b.min.x).abs() <= eps
        && (a.min.y - b.min.y).abs() <= eps
        && (a.max.x - b.max.x).abs() <= eps
        && (a.max.y - b.max.y).abs() <= eps
}

#[inline]
fn lerp_rect(a: Rect, b: Rect, t: f32) -> Rect {
    Rect::from_min_max(
        pos2(lerp(a.min.x, b.min.x, t), lerp(a.min.y, b.min.y, t)),
        pos2(lerp(a.max.x, b.max.x, t), lerp(a.max.y, b.max.y, t)),
    )
}

/// Exact SteamOS handheld motion preset for focus glide.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MotionPreset {
    /// 140 ms, cubic ease-out — focus ring / selection pill transition.
    FocusGlide,
}

impl MotionPreset {
    /// Preset duration in seconds.
    #[inline]
    pub const fn duration_secs(self) -> f32 {
        match self {
            Self::FocusGlide => 0.14,
        }
    }

    /// Evaluate the preset's easing curve for normalized time `t` in `[0.0, 1.0]`.
    #[inline]
    pub fn ease(self, t: f32) -> f32 {
        match self {
            Self::FocusGlide => ease_out_cubic(t),
        }
    }
}


/// Smooth `egui::Rect` focus ring / selection pill glide interpolator.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FocusRectSpring {
    preset: MotionPreset,
    start: Option<Rect>,
    current: Option<Rect>,
    target: Option<Rect>,
    elapsed: f64,
    segment_start: f64,
    animating: bool,
    entrance_sample: bool,
}

impl Default for FocusRectSpring {
    fn default() -> Self {
        Self::new()
    }
}

impl FocusRectSpring {
    /// Create a new `FocusRectSpring` using `MotionPreset::FocusGlide` (140 ms).
    pub const fn new() -> Self {
        Self {
            preset: MotionPreset::FocusGlide,
            start: None,
            current: None,
            target: None,
            elapsed: 0.0,
            segment_start: 0.0,
            animating: false,
            entrance_sample: false,
        }
    }

    /// Current interpolated focus rectangle, if initialized.
    #[cfg(test)]
    #[inline]
    pub const fn rect(&self) -> Option<Rect> {
        self.current
    }

    /// Target focus rectangle, if initialized.
    #[inline]
    pub const fn target(&self) -> Option<Rect> {
        self.target
    }

    /// Returns `true` while the focus rectangle is gliding toward its target.
    #[inline]
    pub const fn is_animating(&self) -> bool {
        self.animating
    }

    /// Clear focus geometry (e.g. when leaving a screen or drawer).
    pub fn reset(&mut self) {
        self.start = None;
        self.current = None;
        self.target = None;
        self.elapsed = 0.0;
        self.segment_start = 0.0;
        self.animating = false;
        self.entrance_sample = false;
    }

    /// Immediately snap the focus rectangle to `rect` with zero animation frames.
    pub fn snap_to(&mut self, rect: Rect) {
        if !rect_is_finite(rect) {
            return;
        }
        self.start = Some(rect);
        self.current = Some(rect);
        self.target = Some(rect);
        self.elapsed = 0.0;
        self.segment_start = 0.0;
        self.animating = false;
        self.entrance_sample = false;
    }

    /// Set a new target focus rectangle.
    ///
    /// On the very first target (when uninitialized) or when `reduced_motion` is
    /// `true`, snaps immediately to `target` with `is_animating() == false`.
    pub fn set_target(&mut self, target: Rect, reduced_motion: bool) {
        if !rect_is_finite(target) {
            return;
        }
        if reduced_motion {
            self.snap_to(target);
            return;
        }
        let Some(current) = self.current else {
            self.snap_to(target);
            return;
        };
        if !rect_is_finite(current) {
            self.snap_to(target);
            return;
        }
        if self
            .target
            .is_some_and(|prev_target| rect_approx_eq(prev_target, target, RECT_EPSILON_PX))
        {
            // Even a subpixel change may cross a physical-pixel edge
            // on the final paint; keep the exact destination and deadline.
            self.track_current_target(target);
            return;
        }
        if rect_approx_eq(current, target, RECT_EPSILON_PX) {
            self.snap_to(target);
            return;
        }
        self.start = Some(current);
        self.target = Some(target);
        self.elapsed = 0.0;
        self.segment_start = 0.0;
        self.animating = true;
        self.entrance_sample = true;
    }

    /// Update the live geometry of the same focused item without treating
    /// scroll/reflow as a new focus change. A settled item tracks it directly.
    pub(super) fn track_current_target(&mut self, target: Rect) {
        if !rect_is_finite(target) {
            return;
        }
        if !self.animating || self.current == Some(target) {
            self.snap_to(target);
        } else if self.target != Some(target) {
            // Continue from the last painted rect on the unspent part of
            // the glide. Replaying the earlier curve against a changed
            // endpoint can jump through the new rect and then bounce back.
            self.start = self.current;
            self.segment_start = self.elapsed;
            self.target = Some(target);
        }
    }

    /// On a new target use the stable/predicted frame delta: time before the
    /// input or reversal belongs to the previous focus, not this new glide.
    /// Once in flight, use the actual frame delta even after a delayed
    /// repaint (egui can substitute predicted_dt for stable_dt in that pass).
    /// The existing bounded advance still caps a suspend/stall at 50 ms.
    pub(super) fn advance_frame(
        &mut self,
        stable_dt: f32,
        unstable_dt: f32,
        reduced_motion: bool,
    ) -> Option<Rect> {
        let dt = if self.entrance_sample { stable_dt } else { unstable_dt };
        self.advance(dt, reduced_motion)
    }

    /// Advance the focus rectangle glide by `dt` seconds (clamped to `0.0..=0.05` s).
    pub fn advance(&mut self, dt: f32, reduced_motion: bool) -> Option<Rect> {
        if reduced_motion {
            if let Some(target) = self.target {
                if rect_is_finite(target) {
                    self.snap_to(target);
                } else {
                    self.reset();
                }
            } else {
                self.animating = false;
            }
            return self.current;
        }
        if !self.animating {
            return self.current;
        }
        self.entrance_sample = false;
        let (Some(start), Some(target)) = (self.start, self.target) else {
            self.animating = false;
            return self.current;
        };
        if !rect_is_finite(start) || !rect_is_finite(target) {
            if rect_is_finite(target) {
                self.snap_to(target);
            } else {
                self.reset();
            }
            return self.current;
        }
        if !self.elapsed.is_finite() || self.elapsed < 0.0 {
            self.elapsed = 0.0;
            self.segment_start = 0.0;
        }
        let dt = clamp_dt(dt);
        if dt == 0.0 {
            return self.current;
        }
        self.elapsed += f64::from(dt);
        let duration = f64::from(self.preset.duration_secs());
        // Each step originates as f32, so allow only input rounding at the
        // terminal boundary. A nominal 140 ms jittered cadence must not
        // hold the drawer's focus repaint for a whole extra present.
        let input_roundoff = duration * f64::from(f32::EPSILON);
        if duration <= 0.0 || self.elapsed >= duration - input_roundoff {
            self.snap_to(target);
        } else {
            let t = ((self.elapsed - self.segment_start) / (duration - self.segment_start))
                .clamp(0.0, 1.0) as f32;
            let eased = self.preset.ease(t);
            let next = lerp_rect(start, target, eased);
            if !rect_is_finite(next) {
                self.snap_to(target);
            } else {
                self.current = Some(next);
            }
        }
        self.current
    }
}


const FOCUS_RING_COLLAPSE_START_PX: f32 = 12.0;
const FOCUS_RING_COLLAPSE_END_PX: f32 = 2.0;
const FOCUS_RING_COLLAPSE_SECS: f32 = 0.4;
const FOCUS_RING_FADE_IN_SECS: f32 = 0.4;
const FOCUS_RING_BASE_ALPHA: f32 = 0.6;
const FOCUS_RING_FLASH_START_ALPHA: f32 = 0.08;
const FOCUS_RING_FLASH_SECS: f32 = 0.5;
const FOCUS_RING_PULSE_DELAY_SECS: f32 = 0.4;
const FOCUS_RING_PULSE_PERIOD_SECS: f32 = 1.2;
const FOCUS_RING_PULSE_MIN_OPACITY: f32 = 0.4;
const FOCUS_RING_PULSE_CYCLES: u32 = 2;
// The scheduler accumulates hundreds of fractional frame intervals. Keep
// elapsed/terminal calculations in f64; only the visual curve is sampled
// as f32. A sub-microsecond tolerance covers the original f32 time input
// and Duration conversion, rather than scheduling an extra vsync to
// consume a rounding residue at the nominal terminal frame.
const FOCUS_RING_TOTAL_SECS: f64 =
    FOCUS_RING_PULSE_DELAY_SECS as f64
        + FOCUS_RING_PULSE_PERIOD_SECS as f64 * FOCUS_RING_PULSE_CYCLES as f64;
const FOCUS_RING_TERMINAL_EPSILON_SECS: f64 =
    f32::EPSILON as f64 * FOCUS_RING_TOTAL_SECS;

#[inline]
fn focus_ring_finished(elapsed_secs: f64) -> bool {
    elapsed_secs >= FOCUS_RING_TOTAL_SECS - FOCUS_RING_TERMINAL_EPSILON_SECS
}

/// Instantaneous sample of the verbatim `sp.css` 4-stage `.FocusRing` animation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SteamFocusRingSample {
    /// Outline thickness in logical pixels (`12.0 -> 2.0` over `0.4s ease`).
    pub outline_width_px: f32,
    /// Outline white alpha (`0.0 -> 0.6` over `0.4s`, modulated by `1.2s` pulse `0.4..=1.0` × 20).
    pub outline_alpha: f32,
    /// White flash wash alpha (`0.08 -> 0.0` over `0.5s ease`).
    pub flash_alpha: f32,
    /// `true` while any of the 4 stages is still running.
    pub animating: bool,
}

/// Steam four-stage `.FocusRing` state machine (capped at two pulses for idle power):
/// - `collapse`: `12px -> 2px` over `0.4s ease`
/// - `flash`: `0.08 -> 0.0` white background wash over `0.5s ease`
/// - `fadeIn`: `0.0 -> 0.6` outline alpha over `0.4s ease`
/// - `pulse`: `1.2s ease-in-out` starting at `0.4s` for `2` cycles (`1.0 -> 0.4 -> 1.0`),
///   then resting cleanly at `2.0px` @ `0.6` alpha with `is_animating() == false`.
///
/// Under `reduced_motion == true`, snaps immediately to steady `2.0px` @ `0.6` alpha
/// with `flash_alpha == 0.0` and `animating == false` (zero wasted repaints).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SteamFocusRingAnim {
    elapsed_secs: f64,
    animating: bool,
    reduced_motion: bool,
    // The trigger paint receives stable/predicted dt; it must not charge
    // the preceding idle gap to this new focus. Later paints use real
    // elapsed time, including late frames, not a physics integration cap.
    entrance_sample: bool,
}

impl Default for SteamFocusRingAnim {
    fn default() -> Self {
        Self::new()
    }
}

impl SteamFocusRingAnim {
    /// Create a settled `SteamFocusRingAnim` at steady resting state (`is_animating() == false`).
    pub fn new() -> Self {
        Self {
            elapsed_secs: FOCUS_RING_TOTAL_SECS,
            animating: false,
            reduced_motion: false,
            entrance_sample: false,
        }
    }

    /// Trigger the 4-stage `.FocusRing` animation on focus target change.
    ///
    /// When `reduced_motion` is `true`, snaps immediately to steady resting state
    /// (`2.0px`, `0.6` alpha, `0.0` flash, `animating == false`).
    pub fn trigger(&mut self, reduced_motion: bool) {
        self.reduced_motion = reduced_motion;
        self.entrance_sample = !reduced_motion;
        if reduced_motion {
            self.elapsed_secs = FOCUS_RING_TOTAL_SECS;
            self.animating = false;
        } else {
            self.elapsed_secs = 0.0;
            self.animating = true;
        }
    }

    /// First sample bounds the trigger's predicted frame; subsequent samples
    /// consume actual finite nonnegative elapsed time. This CSS timeline is
    /// not a physics spring: lost wall time must not postpone its deadline.
    pub fn advance(&mut self, dt_secs: f32, reduced_motion: bool) -> SteamFocusRingSample {
        if reduced_motion {
            self.reduced_motion = true;
            self.elapsed_secs = FOCUS_RING_TOTAL_SECS;
            self.animating = false;
            self.entrance_sample = false;
            return self.sample();
        }
        self.reduced_motion = false;
        if !self.animating {
            return self.sample();
        }
        if !self.elapsed_secs.is_finite() || self.elapsed_secs < 0.0 {
            self.elapsed_secs = 0.0;
        }
        let entrance = std::mem::take(&mut self.entrance_sample);
        let dt = if entrance {
            f64::from(clamp_dt(dt_secs))
        } else if dt_secs.is_finite() && dt_secs > 0.0 {
            f64::from(dt_secs)
        } else {
            0.0
        };
        if dt > 0.0 {
            self.elapsed_secs = (self.elapsed_secs + dt).min(FOCUS_RING_TOTAL_SECS);
            if focus_ring_finished(self.elapsed_secs) {
                self.elapsed_secs = FOCUS_RING_TOTAL_SECS;
                self.animating = false;
            }
        }
        self.sample()
    }

    /// Sample the same bounded Steam ring for a painter that already owns its focus clock.
    pub(crate) fn at_elapsed(elapsed_secs: f32, reduced_motion: bool) -> SteamFocusRingSample {
        let elapsed_secs = f64::from(elapsed_secs);
        Self {
            elapsed_secs,
            animating: elapsed_secs.is_finite() && !focus_ring_finished(elapsed_secs),
            reduced_motion,
            entrance_sample: false,
        }.sample()
    }

    /// Sample the current `.FocusRing` visual parameters without advancing time.
    pub fn sample(&self) -> SteamFocusRingSample {
        if self.reduced_motion || !self.animating {
            return SteamFocusRingSample {
                outline_width_px: FOCUS_RING_COLLAPSE_END_PX,
                outline_alpha: FOCUS_RING_BASE_ALPHA,
                flash_alpha: 0.0,
                animating: false,
            };
        }

        let t = if self.elapsed_secs.is_finite() && self.elapsed_secs > 0.0 {
            self.elapsed_secs.min(FOCUS_RING_TOTAL_SECS) as f32
        } else {
            0.0
        };

        let collapse_p = css_ease((t / FOCUS_RING_COLLAPSE_SECS).clamp(0.0, 1.0));
        let outline_width_px = lerp(
            FOCUS_RING_COLLAPSE_START_PX,
            FOCUS_RING_COLLAPSE_END_PX,
            collapse_p,
        );

        let flash_p = css_ease((t / FOCUS_RING_FLASH_SECS).clamp(0.0, 1.0));
        let flash_alpha = lerp(FOCUS_RING_FLASH_START_ALPHA, 0.0, flash_p);

        let fade_p = css_ease((t / FOCUS_RING_FADE_IN_SECS).clamp(0.0, 1.0));
        let base_alpha = lerp(0.0, FOCUS_RING_BASE_ALPHA, fade_p);

        let pulse_factor = if t <= FOCUS_RING_PULSE_DELAY_SECS {
            1.0
        } else {
            let pulse_elapsed = t - FOCUS_RING_PULSE_DELAY_SECS;
            let pulse_total = FOCUS_RING_PULSE_PERIOD_SECS * (FOCUS_RING_PULSE_CYCLES as f32);
            if pulse_elapsed >= pulse_total {
                1.0
            } else {
                let phase = (pulse_elapsed % FOCUS_RING_PULSE_PERIOD_SECS)
                    / FOCUS_RING_PULSE_PERIOD_SECS;
                if phase <= 0.5 {
                    let u = (phase * 2.0).clamp(0.0, 1.0);
                    lerp(1.0, FOCUS_RING_PULSE_MIN_OPACITY, css_ease_in_out(u))
                } else {
                    let u = ((phase - 0.5) * 2.0).clamp(0.0, 1.0);
                    lerp(FOCUS_RING_PULSE_MIN_OPACITY, 1.0, css_ease_in_out(u))
                }
            }
        };

        let outline_alpha = (base_alpha * pulse_factor).clamp(0.0, FOCUS_RING_BASE_ALPHA);
        SteamFocusRingSample {
            outline_width_px,
            outline_alpha,
            flash_alpha,
            animating: true,
        }
    }

    /// Only the entrance/flash needs full-rate presentation. During the pulse,
    /// wake at the sample interval or the terminal frame, whichever comes first.
    pub fn next_repaint_delay(&self) -> Option<std::time::Duration> {
        use std::time::Duration;

        if self.reduced_motion || !self.is_animating() {
            None
        } else if self.elapsed_secs < f64::from(FOCUS_RING_FLASH_SECS) {
            Some(Duration::ZERO)
        } else {
            // Other panels can repaint during the pulse. Recomputing the
            // remaining time on any such frame must not move the terminal
            // deadline out by another full 33 ms.
            let remaining = FOCUS_RING_TOTAL_SECS - self.elapsed_secs;
            (remaining > 0.0)
                .then(|| Duration::from_secs_f64(remaining).min(Duration::from_millis(33)))
        }
    }

    /// Returns `true` while the 4-stage animation is active.
    #[inline]
    pub fn is_animating(&self) -> bool {
        self.animating
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::vec2;

    #[test]
    fn m29d_focus_motion_clip_keeps_crossing_and_outside_stroke() {
        let box_at = |x: f32| Rect::from_min_size(pos2(x, 0.0), vec2(12.0, 12.0));
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(50.0, 50.0));
        assert!(!focus_motion_may_reach_clip(box_at(95.0), Some(box_at(125.0)), clip, 8.0));
        assert!(focus_motion_may_reach_clip(box_at(-50.0), Some(box_at(95.0)), clip, 8.0));
        assert!(focus_motion_may_reach_clip(box_at(55.0), None, clip, 8.0));
        assert!(!focus_motion_may_reach_clip(box_at(60.0), None, clip, 8.0));
        assert!(!focus_motion_may_reach_clip(box_at(20.0), None, Rect::NOTHING, 8.0));
        assert!(focus_motion_may_reach_clip(box_at(60.0), None, clip, f32::NAN));
    }

    #[test]
    fn preset_durations_match_steamos_spec() {
        assert!((MotionPreset::FocusGlide.duration_secs() - 0.14).abs() < 1e-6);
        assert_eq!(CARD_SCALE_FOCUSED, 1.04);
    }

    #[test]
    fn content_tab_css_curves_keep_bounds_and_distinct_directional_timing() {
        for entering in [false, true] {
            assert_eq!(css_tab_transition(0.0, entering), 0.0);
            assert_eq!(css_tab_transition(1.0, entering), 1.0);
            assert_eq!(css_tab_transition(f32::NAN, entering), 0.0);
            let mut prev = 0.0;
            for i in 1..=120 {
                let next = css_tab_transition(i as f32 / 120.0, entering);
                assert!(next >= prev && next <= 1.0, "sample {i}: {prev} -> {next}");
                prev = next;
            }
        }
        assert!(css_tab_transition(0.5, true) > 0.5);
        assert!(css_tab_transition(0.5, false) < 0.5);
    }

    #[test]
    fn cubic_ease_out_bounds_and_monotonicity() {
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert_eq!(ease_out_cubic(-10.0), 0.0);
        assert_eq!(ease_out_cubic(10.0), 1.0);
        assert_eq!(ease_out_cubic(f32::NAN), 0.0);
        assert_eq!(ease_out_cubic(f32::NEG_INFINITY), 0.0);
        assert_eq!(ease_out_cubic(f32::INFINITY), 1.0);

        let mut prev = 0.0;
        for step in 0..=100 {
            let t = step as f32 / 100.0;
            let e = ease_out_cubic(t);
            assert!(
                (0.0..=1.0).contains(&e),
                "ease_out_cubic({t}) = {e} out of [0.0, 1.0]"
            );
            assert!(
                e >= prev,
                "ease_out_cubic must be non-decreasing: {e} < {prev} at t={t}"
            );
            prev = e;
        }
        // Cubic ease-out accelerates quickly at the start: 1 - 0.5^3 = 0.875.
        assert!((ease_out_cubic(0.5) - 0.875).abs() < 1e-6);
    }

    #[test]
    fn reduced_motion_snaps_immediately_with_zero_wasted_frames() {
        // FocusRectSpring snaps immediately under reduced_motion.
        let r1 = Rect::from_min_size(pos2(10.0, 20.0), vec2(100.0, 40.0));
        let r2 = Rect::from_min_size(pos2(300.0, 120.0), vec2(180.0, 60.0));
        let mut spring = FocusRectSpring::new();
        spring.set_target(r1, false);
        assert_eq!(spring.rect(), Some(r1));
        assert!(!spring.is_animating());
        spring.set_target(r2, true);
        assert_eq!(spring.rect(), Some(r2));
        assert!(!spring.is_animating());
    }

    #[test]
    fn wake_from_sleep_dt_clamping_and_nan_safety() {
        assert_eq!(clamp_dt(f32::NAN), 0.0);
        assert_eq!(clamp_dt(f32::INFINITY), 0.0);
        assert_eq!(clamp_dt(f32::NEG_INFINITY), 0.0);
        assert_eq!(clamp_dt(-0.5), 0.0);
        assert_eq!(clamp_dt(0.0), 0.0);
        assert_eq!(clamp_dt(0.016), 0.016);
        assert_eq!(clamp_dt(100.0), MAX_DT_SECS);

        // FocusRectSpring: dt = NaN and dt = 100.0 stay finite and bounded within 140 ms.
        let r1 = Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 50.0));
        let r2 = Rect::from_min_size(pos2(200.0, 100.0), vec2(100.0, 50.0));
        let mut spring = FocusRectSpring::new();
        spring.set_target(r1, false);
        spring.set_target(r2, false);
        let after_nan_rect = spring.advance(f32::NAN, false).unwrap();
        assert_eq!(after_nan_rect, r1);
        let after_wake_rect = spring.advance(100.0, false).unwrap();
        assert!(rect_is_finite(after_wake_rect));
        assert!(after_wake_rect.min.x > r1.min.x && after_wake_rect.min.x < r2.min.x);
        assert!(spring.is_animating());
    }

    #[test]
    fn focus_rect_spring_glides_and_settles_cleanly() {
        let a = Rect::from_min_size(pos2(20.0, 40.0), vec2(120.0, 60.0));
        let b = Rect::from_min_size(pos2(260.0, 40.0), vec2(160.0, 80.0));
        let mut spring = FocusRectSpring::new();
        spring.set_target(a, false);
        assert_eq!(spring.rect(), Some(a));
        assert!(!spring.is_animating());

        spring.set_target(b, false);
        assert!(spring.is_animating());

        // 140 ms at 16 ms steps = 9 frames (144 ms).
        let mut prev_x = a.min.x;
        for _ in 0..8 {
            let r = spring.advance(0.016, false).unwrap();
            assert!(r.min.x >= prev_x && r.min.x <= b.min.x);
            prev_x = r.min.x;
        }
        assert!(spring.is_animating());
        let final_rect = spring.advance(0.016, false).unwrap();
        assert_eq!(final_rect, b);
        assert!(!spring.is_animating());
    }

    #[test]
    fn w52_focus_glide_terminal_keeps_latest_subpixel_target_at_both_cadences() {
        // The painter retargets and advances in the same pass, then stops
        // requesting repaints at the terminal sample. The last target moves
        // only 0.02 physical pixels but crosses the rounded 150.5 boundary.
        for hz in [60.0_f32, 120.0] {
            let dt = 1.0 / hz;
            let frames = (MotionPreset::FocusGlide.duration_secs() * hz).ceil() as usize;
            for ppp in [1.0_f32, 1.25, 1.5] {
                let start = Rect::from_min_size(pos2(0.0, 20.0), vec2(40.0, 20.0));
                let previous =
                    Rect::from_min_size(pos2(150.49 / ppp, 20.0), start.size());
                let latest = previous.translate(vec2(0.02 / ppp, 0.0));
                assert!(rect_approx_eq(previous, latest, RECT_EPSILON_PX));
                assert_eq!((previous.min.x * ppp).round(), 150.0);
                assert_eq!((latest.min.x * ppp).round(), 151.0);
                let mut spring = FocusRectSpring::new();
                spring.set_target(start, false);
                spring.set_target(previous, false);
                for _ in 0..frames - 1 {
                    spring.set_target(previous, false);
                    let _ = spring.advance(dt, false);
                    assert!(spring.is_animating());
                }
                spring.set_target(latest, false);
                assert_eq!(spring.target(), Some(latest));
                assert_eq!(spring.advance(dt, false), Some(latest));
                assert!(!spring.is_animating(), "retarget must not restart the clock");
                assert_eq!(spring.advance(dt, false), Some(latest));
            }
        }
    }

    #[test]
    fn m45d_motion_terminal_gate_matches_f32_pose_sampling() {
        for (seconds, duration) in [(0.300_f64, 0.30_f32), (0.240, 0.24)] {
            let start = 128.0;
            let end = start + seconds;
            // Just below the f32 endpoint in absolute time, the f32 pose
            // has already settled. Comparing in f64 would add a wake here.
            let quarter_ulp = f64::from(duration - duration.next_down()) * 0.25;
            let rounded_end = start + f64::from(duration) - quarter_ulp;
            assert!(rounded_end - start < f64::from(duration));
            assert_eq!((rounded_end - start) as f32, duration);

            for hz in [60.0, 120.0] {
                let dt = 1.0 / hz;
                assert!(motion_before_terminal(end - dt * 0.125, start, duration));
                assert!(!motion_before_terminal(rounded_end, start, duration));
                assert!(!motion_before_terminal(end, start, duration));
                assert!(!motion_before_terminal(end + dt, start, duration));
            }
        }
    }

    #[test]
    fn w52_motion_open_focus_reversal_and_jittered_terminal_do_not_add_a_present() {
        // Sixteen alternating near-120 Hz frames plus 8 ms give precisely
        // 140 ms nominal; f32 accumulation ends at 139.999986 ms.
        let cadence = [0.0079_f32, 0.0086].repeat(8);
        for scale in [1.0, 1.25, 1.5] {
            let a = Rect::from_min_size(pos2(20.0, 40.0), vec2(120.0, 60.0));
            let b = Rect::from_min_size(pos2(260.0 * scale, 40.0), a.size());
            let latest = a.translate(vec2(0.02 / scale, 0.0));
            let mut spring = FocusRectSpring::new();
            spring.set_target(a, false);
            spring.set_target(b, false);
            let interrupted = spring.advance(0.034, false).unwrap();
            assert!(interrupted.min.x > a.min.x && interrupted.min.x < b.min.x);

            spring.set_target(a, false);
            assert_eq!(spring.advance(0.0, false), Some(interrupted));
            for &dt in &cadence {
                spring.advance(dt, false);
                assert!(spring.is_animating());
            }
            spring.set_target(latest, false);
            // A real microsecond remaining is not a rounding artifact.
            spring.advance(0.007999, false);
            assert!(spring.is_animating());
            assert_eq!(spring.advance(0.000001, false), Some(latest));
            assert!(!spring.is_animating());
            assert_eq!(spring.advance(0.008, false), Some(latest));
        }
    }

    #[test]
    fn same_focus_scroll_does_not_restart_glide() {
        let first = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(120.0, 64.0));
        let next = first.translate(egui::vec2(160.0, 0.0));
        let mut spring = FocusRectSpring::new();
        spring.set_target(first, false);
        spring.set_target(next, false);
        assert!(spring.is_animating());

        // Each scroll step is bigger than the geometry epsilon. It is still
        // the same logical target and has the original 140 ms deadline.
        for frame in 1..=14 {
            let moving = next.translate(egui::vec2(0.0, frame as f32 * -1.5));
            spring.track_current_target(moving);
            let drawn = spring.advance_frame(0.010, 0.010, false).unwrap();
            assert_eq!(spring.is_animating(), frame != 14, "frame {frame}");
            if frame == 14 {
                assert_eq!(drawn, moving);
            }
        }

        let latest = next.translate(egui::vec2(0.0, -25.0));
        spring.track_current_target(latest);
        assert_eq!(spring.rect(), Some(latest));
        assert!(!spring.is_animating());

        spring.set_target(first, false); // a real reversal creates a new clock
        assert!(spring.is_animating());
        assert_eq!(spring.advance_frame(0.010, 6.0, true), Some(first));
        assert!(!spring.is_animating());
    }

    #[test]
    fn m42m_live_focus_resize_after_dropped_present_never_paints_past_target() {
        for hz in [60.0_f32, 120.0] {
            let dt = 1.0 / hz;
            let a = Rect::from_min_size(pos2(0.0, 20.0), vec2(40.0, 20.0));
            let b = a.translate(vec2(240.0, 0.0));
            let mut glide = FocusRectSpring::new();
            glide.set_target(a, false);
            glide.set_target(b, false);
            glide.advance_frame(dt, dt, false);
            let previous = glide.advance_frame(dt, dt, false).unwrap();

            // Same logical focus, new size and position while a present is missing.
            // The original start is now on the far side of the new live rect.
            let scaled = Rect::from_min_size(pos2(40.0, 24.0), vec2(24.0, 28.0));
            assert!(a.min.x < scaled.min.x && scaled.min.x < previous.min.x);
            glide.track_current_target(scaled);
            assert_eq!(glide.rect(), Some(previous));
            let mut drawn = glide.advance_frame(dt, 2.0 * dt, false).unwrap();
            assert!(
                scaled.min.x < drawn.min.x && drawn.min.x < previous.min.x,
                "{hz} Hz: first return frame went from {previous:?} past {scaled:?} to {drawn:?}"
            );
            assert!(scaled.max.x <= drawn.max.x && drawn.max.x <= previous.max.x);
            assert!(previous.max.y <= drawn.max.y && drawn.max.y <= scaled.max.y);

            let frames = (MotionPreset::FocusGlide.duration_secs() * hz).ceil() as usize;
            let mut latest = scaled;
            for elapsed_frames in 5..=frames {
                // Continuous layout changes still end at the original deadline.
                latest = latest.translate(vec2(-1.0, 0.0));
                glide.track_current_target(latest);
                let next = glide.advance_frame(dt, dt, false).unwrap();
                assert!(latest.min.x <= next.min.x && next.min.x <= drawn.min.x);
                assert_eq!(glide.is_animating(), elapsed_frames != frames);
                drawn = next;
            }
            assert_eq!(drawn, latest);
            assert_eq!(glide.advance_frame(dt, 3_600.0, false), Some(latest));
            assert!(!glide.is_animating());
        }
    }

    #[test]
    fn m42m_focus_resize_reversal_reduced_motion_and_hidden_reentry_retire_old_glide() {
        for hz in [60.0_f32, 120.0] {
            let dt = 1.0 / hz;
            let a = Rect::from_min_size(pos2(10.0, 20.0), vec2(40.0, 20.0));
            let b = a.translate(vec2(240.0, 0.0));
            let mut glide = FocusRectSpring::new();
            glide.set_target(a, false);
            glide.set_target(b, false);
            let outward = glide.advance_frame(dt, dt, false).unwrap();
            glide.set_target(a, false);
            assert_eq!(glide.rect(), Some(outward));

            let scaled = Rect::from_min_size(pos2(12.0, 25.0), vec2(52.0, 28.0));
            glide.track_current_target(scaled);
            assert_eq!(glide.advance_frame(dt, 3_600.0, true), Some(scaled));
            assert!(!glide.is_animating());
            assert_eq!(glide.advance_frame(dt, dt, false), Some(scaled));
            assert!(!glide.is_animating());

            // Reflow can put the live target exactly at the already-painted
            // rect mid-flight. An invisible remainder must not keep waking.
            glide.set_target(b, false);
            let painted = glide.advance_frame(dt, dt, false).unwrap();
            assert!(glide.is_animating());
            glide.track_current_target(painted);
            assert!(!glide.is_animating());
            assert_eq!(glide.advance_frame(dt, dt, false), Some(painted));

            // Focus::discard_ring_visuals resets the trajectory behind a drawer.
            glide.set_target(b, false);
            assert!(glide.is_animating());
            glide.reset();
            assert_eq!(glide.rect(), None);
            assert_eq!(glide.target(), None);
            let reopened = scaled.translate(vec2(30.0, 5.0));
            glide.set_target(reopened, false);
            assert_eq!(glide.advance_frame(dt, 3_600.0, false), Some(reopened));
            assert!(!glide.is_animating());
        }
    }

    #[test]
    fn w52_focus_glide_uses_real_short_pause_without_charging_old_focus_time() {
        for (hz, late_steps) in [(60.0_f32, 3usize), (120.0, 5)] {
            let dt = 1.0 / hz;
            let start = Rect::from_min_size(pos2(10.0, 20.0), vec2(40.0, 20.0));
            let target = start.translate(vec2(120.0, 0.0));
            let mut old = FocusRectSpring::new();
            old.set_target(start, false);
            old.set_target(target, false);
            let mut actual = old;

            // Opening/reversing after idle must charge just one entrance step.
            assert_eq!(old.advance(dt, false), actual.advance_frame(dt, 100.0, false));
            let interrupted = actual.rect().unwrap();
            assert!(interrupted.min.x > start.min.x && interrupted.min.x < target.min.x);
            old.set_target(start, false);
            actual.set_target(start, false);
            assert_eq!(old.advance(dt, false), actual.advance_frame(dt, 0.041, false));

            // A retained target after a short pause is different: egui may
            // report predicted_dt as stable while actual time has advanced.
            old.advance(dt, false);
            actual.advance_frame(dt, dt * late_steps as f32, false);
            let mut old_count = 2;
            let mut actual_count = 2;
            while old.is_animating() {
                old.advance(dt, false);
                old_count += 1;
                assert!(old_count <= 20);
            }
            while actual.is_animating() {
                actual.advance_frame(dt, dt, false);
                actual_count += 1;
                assert!(actual_count <= 20);
            }
            assert_eq!(old_count - actual_count, late_steps - 1);
            assert_eq!(actual.rect(), Some(start));
            assert!(!actual.is_animating());
            assert_eq!(actual.advance_frame(dt, 0.04, false), Some(start));

            // A genuine suspension remains bounded; invalid elapsed time
            // cannot manufacture movement or extend the settled state.
            actual.set_target(target, false);
            actual.advance_frame(dt, 3600.0, false);
            let before_bad = actual.rect();
            assert_eq!(actual.advance_frame(dt, f32::NAN, false), before_bad);
            let mut capped = actual;
            assert_eq!(actual.advance_frame(dt, 3600.0, false), capped.advance(MAX_DT_SECS, false));
            assert!(actual.is_animating());
            assert_eq!(actual.advance_frame(dt, dt, true), Some(target));
            assert!(!actual.is_animating());
        }
    }

    #[test]
    fn w52_tab_focus_pill_reverse_skip_and_reflow_preserve_visible_origin() {
        let a=Rect::from_min_size(pos2(20.0,30.0),vec2(80.0,40.0));
        let b=Rect::from_min_size(pos2(140.0,30.0),vec2(100.0,40.0));
        let d=Rect::from_min_size(pos2(440.0,30.0),vec2(140.0,40.0));
        let scaled=Rect::from_min_size(pos2(280.0,45.0),vec2(130.0,60.0));
        for hz in [60.0,120.0] {
            let dt=1.0/hz;
            let mut spring=FocusRectSpring::new();
            spring.set_target(a,false);
            spring.set_target(b,false);
            let first=spring.advance_frame(dt,dt,false).unwrap();
            assert!(first.min.x>a.min.x && first.min.x<b.min.x);
            spring.set_target(a,false);
            assert_eq!(spring.rect(),Some(first));
            let reversed=spring.advance_frame(dt,0.05,false).unwrap();
            assert!(reversed.min.x<first.min.x && reversed.min.x>=a.min.x);
            spring.set_target(d,false);
            assert_eq!(spring.rect(),Some(reversed));
            let skipped=spring.advance_frame(dt,dt,false).unwrap();
            assert!(skipped.min.x>reversed.min.x && skipped.min.x<d.min.x);
            spring.set_target(scaled,false);
            assert_eq!(spring.rect(),Some(skipped));
            assert_eq!(spring.target(),Some(scaled));
            assert_eq!(spring.advance_frame(dt,dt,true),Some(scaled));
            assert!(!spring.is_animating());
            assert_eq!(spring.advance_frame(dt,1.0,false),Some(scaled));
        }
    }

    #[test]
    fn lerp_hardens_against_nan_inf_and_overflow() {
        assert_eq!(lerp(f32::NAN, 10.0, 0.5), 10.0);
        assert_eq!(lerp(10.0, f32::NAN, 0.5), 10.0);
        assert_eq!(lerp(f32::NAN, f32::INFINITY, 0.5), 0.0);
        assert_eq!(lerp(5.0, 15.0, f32::NAN), 5.0);
        assert_eq!(lerp(5.0, 15.0, f32::NEG_INFINITY), 5.0);
        assert_eq!(lerp(5.0, 15.0, f32::INFINITY), 15.0);

        // Large-magnitude difference that would overflow `b - a` stays finite.
        let wide = lerp(-f32::MAX, f32::MAX, 0.5);
        assert!(wide.is_finite());
        assert_eq!(lerp(-f32::MAX, f32::MAX, 0.0), -f32::MAX);
        assert_eq!(lerp(-f32::MAX, f32::MAX, 1.0), f32::MAX);
    }

    #[test]
    fn focus_rect_spring_resists_nan_inf_targets_suspend_spikes_and_midflight_reduced_motion() {
        let r1 = Rect::from_min_size(pos2(16.0, 24.0), vec2(120.0, 60.0));
        let r2 = Rect::from_min_size(pos2(400.0, 200.0), vec2(180.0, 90.0));
        let nan_rect = Rect::from_min_max(pos2(f32::NAN, 0.0), pos2(100.0, 50.0));
        let inf_rect = Rect::from_min_max(pos2(0.0, f32::INFINITY), pos2(100.0, 50.0));

        let mut spring = FocusRectSpring::new();
        // Non-finite initial targets are ignored without initializing poison state.
        spring.set_target(nan_rect, false);
        spring.set_target(inf_rect, true);
        spring.set_target(Rect::NOTHING, false);
        assert_eq!(spring.rect(), None);
        assert!(!spring.is_animating());

        spring.set_target(r1, false);
        spring.set_target(r2, false);
        assert!(spring.is_animating());

        // Non-finite targets mid-flight do not poison current/target rects.
        spring.set_target(nan_rect, false);
        spring.set_target(inf_rect, false);
        assert_eq!(spring.target(), Some(r2));

        // Non-finite / negative dt leaves state untouched; suspend/resume spike (3600s) clamps to MAX_DT_SECS.
        for bad_dt in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0, 0.0] {
            let cur = spring.advance(bad_dt, false).unwrap();
            assert_eq!(cur, r1);
            assert!(spring.is_animating());
        }
        let after_suspend = spring.advance(3_600.0, false).unwrap();
        assert!(rect_is_finite(after_suspend));
        assert!(after_suspend.min.x > r1.min.x && after_suspend.min.x < r2.min.x);
        assert!(spring.is_animating());

        // Enabling reduced_motion mid-flight snaps immediately to target with 0 extra frames.
        let snapped = spring.advance(0.008, true).unwrap();
        assert_eq!(snapped, r2);
        assert!(!spring.is_animating());
    }

    #[test]
    fn steam_toggle_curve_overshoots_but_bounded_consumers_do_not() {
        assert_eq!(cubic_bezier_steam_toggle(0.0), 0.0);
        assert_eq!(cubic_bezier_steam_toggle(1.0), 1.0);
        assert_eq!(cubic_bezier_steam_toggle(f32::NAN), 0.0);
        assert_eq!(cubic_bezier_steam_toggle(f32::INFINITY), 1.0);
        let sample = cubic_bezier_steam_toggle(0.75);
        assert!(sample > 1.1 && sample < 1.3, "{sample}");
        assert_eq!(eval_cubic_bezier(0.1, 0.12, 0.53, 1.72, 0.75), 1.0);
        for i in 0..=100 {
            let t = i as f32 / 100.0;
            assert!((0.0..=1.0).contains(&cubic_bezier_steam_focus(t)));
        }
    }

    #[test]
    fn cubic_bezier_steam_focus_endpoints_monotonicity_and_nan_safety() {
        assert_eq!(cubic_bezier_steam_focus(0.0), 0.0);
        assert_eq!(cubic_bezier_steam_focus(1.0), 1.0);
        assert_eq!(cubic_bezier_steam_focus(-2.5), 0.0);
        assert_eq!(cubic_bezier_steam_focus(2.5), 1.0);
        assert_eq!(cubic_bezier_steam_focus(f32::NAN), 0.0);
        assert_eq!(cubic_bezier_steam_focus(f32::NEG_INFINITY), 0.0);
        assert_eq!(cubic_bezier_steam_focus(f32::INFINITY), 1.0);

        let mut prev = 0.0;
        for step in 0..=200 {
            let t = step as f32 / 200.0;
            let v = cubic_bezier_steam_focus(t);
            assert!(v.is_finite(), "cubic_bezier_steam_focus({t}) must be finite");
            assert!(
                (0.0..=1.0).contains(&v),
                "cubic_bezier_steam_focus({t}) = {v} out of [0.0, 1.0]"
            );
            assert!(
                v >= prev - 1e-6,
                "cubic_bezier_steam_focus must be monotonic: {v} < {prev} at t={t}"
            );
            prev = v;
        }

        // Steam's cubic-bezier(0.17, 0.45, 0.14, 0.83) accelerates rapidly up front.
        let mid = cubic_bezier_steam_focus(0.5);
        assert!(mid > 0.75 && mid < 0.90, "expected ~0.83 at t=0.5, got {mid}");
    }

    #[test]
    fn steam_focus_ring_4_stage_timeline_and_two_cycle_completion() {
        let mut ring = SteamFocusRingAnim::new();
        assert!(!ring.is_animating());
        let idle = ring.sample();
        assert_eq!(idle.outline_width_px, 2.0);
        assert_eq!(idle.outline_alpha, 0.6);
        assert_eq!(idle.flash_alpha, 0.0);
        assert!(!idle.animating);

        // t = 0.0 immediately after trigger(false)
        ring.trigger(false);
        assert!(ring.is_animating());
        let s0 = ring.sample();
        assert!((s0.outline_width_px - 12.0).abs() < 1e-5);
        assert!(s0.outline_alpha.abs() < 1e-5);
        assert!((s0.flash_alpha - 0.08).abs() < 1e-5);
        assert!(s0.animating);

        // Non-finite / negative dt does not advance or poison state.
        for bad_dt in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.5, 0.0] {
            let s = ring.advance(bad_dt, false);
            assert_eq!(s, s0);
        }

        // Advance to t = 0.2s (4 * 0.05s)
        let mut s_02 = s0;
        for _ in 0..4 {
            s_02 = ring.advance(0.05, false);
        }
        assert!(s_02.animating);
        assert!(
            s_02.outline_width_px > 2.0 && s_02.outline_width_px < 12.0,
            "at t=0.2s collapse should be mid-flight, got {}",
            s_02.outline_width_px
        );
        assert!(
            s_02.outline_alpha > 0.0 && s_02.outline_alpha < 0.6,
            "at t=0.2s fadeIn should be mid-flight, got {}",
            s_02.outline_alpha
        );
        assert!(
            s_02.flash_alpha > 0.0 && s_02.flash_alpha < 0.08,
            "at t=0.2s flash should be decaying, got {}",
            s_02.flash_alpha
        );

        // Advance to t = 0.4s (+4 * 0.05s): collapse & fadeIn finished, flash still active
        let mut s_04 = s_02;
        for _ in 0..4 {
            s_04 = ring.advance(0.05, false);
        }
        assert!(s_04.animating);
        assert!((s_04.outline_width_px - 2.0).abs() < 1e-4);
        assert!((s_04.outline_alpha - 0.6).abs() < 1e-4);
        assert!(s_04.flash_alpha > 0.0 && s_04.flash_alpha < 0.08);

        // Advance to t = 1.0s (+12 * 0.05s): flash finished (0.0), pulse at 50% trough (0.6 * 0.4 = 0.24)
        let mut s_10 = s_04;
        for _ in 0..12 {
            s_10 = ring.advance(0.05, false);
        }
        assert!(s_10.animating);
        assert!((s_10.outline_width_px - 2.0).abs() < 1e-4);
        assert!(s_10.flash_alpha.abs() < 1e-5);
        assert!(
            (s_10.outline_alpha - 0.24).abs() < 1e-3,
            "at t=1.0s (pulse 50% trough) expected ~0.24, got {}",
            s_10.outline_alpha
        );

        // Advance just past 2.8s: two pulses complete and the ring rests.
        let mut settled = s_10;
        for _ in 0..37 {
            settled = ring.advance(0.05, false);
        }
        assert!(!ring.is_animating(), "must settle after two pulse cycles (2.8s)");
        assert!(!settled.animating);
        assert_eq!(settled.outline_width_px, 2.0);
        assert_eq!(settled.outline_alpha, 0.6);
        assert_eq!(settled.flash_alpha, 0.0);
    }

    #[test]
    fn steam_ring_repaint_budget_tracks_flash_pulse_and_idle() {
        use std::time::Duration;
        let mut ring = SteamFocusRingAnim::new();
        assert_eq!(ring.next_repaint_delay(), None);
        ring.trigger(false);
        assert_eq!(ring.next_repaint_delay(), Some(Duration::ZERO));
        for _ in 0..9 { ring.advance(0.05, false); }
        assert_eq!(ring.next_repaint_delay(), Some(Duration::ZERO));
        ring.advance(0.05, false);
        assert_eq!(ring.next_repaint_delay(), Some(Duration::from_millis(33)));
        for _ in 0..45 { ring.advance(0.05, false); }
        assert_eq!(ring.next_repaint_delay(), Some(Duration::from_millis(33)));
        for _ in 0..2 { ring.advance(0.05, false); }
        assert_eq!(ring.next_repaint_delay(), None);
        ring.trigger(true);
        assert_eq!(ring.next_repaint_delay(), None);
    }

    #[test]
    fn steam_ring_tail_wakes_at_the_terminal_frame_at_120hz() {
        use std::time::Duration;

        let mut ring = SteamFocusRingAnim::new();
        ring.trigger(false);
        for _ in 0..335 {
            ring.advance(1.0 / 120.0, false);
        }
        let delay = ring.next_repaint_delay().expect("pending terminal frame");
        assert!(delay > Duration::from_millis(8) && delay < Duration::from_millis(9));
        assert!(!ring.advance(delay.as_secs_f32(), false).animating);
        assert_eq!(ring.next_repaint_delay(), None);
    }

    #[test]
    fn w52_steam_ring_nominal_terminal_has_no_rounding_wake_at_native_cadences() {
        use std::time::Duration;
        // 2.8s nominal pulse lifetime under constant cadence or a 60/120 Hz
        // switch halfway through. At 60 Hz f32 accumulation formerly left
        // ~2us pending after frame 168, causing another compositor wake.
        for (first_hz, first_frames, second_hz, second_frames) in [
            (60.0_f32, 168, 60.0, 0),
            (120.0, 336, 120.0, 0),
            (60.0, 84, 120.0, 168),
            (120.0, 168, 60.0, 84),
        ] {
            let mut ring = SteamFocusRingAnim::new();
            ring.trigger(false);
            let total = first_frames + second_frames;
            for i in 0..total {
                let dt = if i < first_frames {
                    1.0 / first_hz
                } else {
                    1.0 / second_hz
                };
                let before = ring.next_repaint_delay().expect("active animation");
                if i == total - 1 {
                    assert!(!before.is_zero());
                    assert!((before.as_secs_f64() - f64::from(dt)).abs() < 0.000_001);
                }
                let sample = ring.advance(dt, false);
                assert_eq!(sample.animating, i + 1 < total, "frame {i}");
            }
            assert_eq!(ring.next_repaint_delay(), None);
            assert_eq!(ring.advance(1.0 / second_hz, false), SteamFocusRingAnim::new().sample());
            // New focus is a real event, not an autonomous idle wake.
            ring.trigger(false);
            assert_eq!(ring.next_repaint_delay(), Some(Duration::ZERO));
            ring.advance(1.0 / first_hz, true);
            assert_eq!(ring.next_repaint_delay(), None);
        }
        assert!(SteamFocusRingAnim::at_elapsed(2.799_99, false).animating);
        assert!(!SteamFocusRingAnim::at_elapsed(2.8, false).animating);
    }

    #[test]
    fn w52_steam_ring_late_output_frames_use_real_elapsed_without_expired_tail() {
        use std::time::Duration;
        // Integer boundaries come from exact synthetic mHz observations,
        // not rounded nominal Hz or a requested FPS. No hardware probe.
        // Late frames actually span multiple presentation periods.
        for (first_mhz, second_mhz) in [
            (59_940_u64,119_880_u64),(119_880,90_000),(89_910,60_000),
            (60_000,90_000),(90_000,120_000),(120_000,60_000),
        ] {
            let mut ring=SteamFocusRingAnim::new();
            ring.trigger(false);
            let mut previous=0_u64;
            let mut absolute=0_u64;
            let mut settled=false;
            for (segment,mhz) in [(0,first_mhz),(1,second_mhz)] {
                let base=absolute;
                let mut ticks=0_u64;
                while ticks<300 {
                    ticks+=if ticks%13==7 {9}else{1};
                    absolute=base+(ticks*1_000_000_000_000)/mhz;
                    let elapsed=Duration::from_nanos(absolute-previous);
                    previous=absolute;
                    let sample=ring.advance(elapsed.as_secs_f32(),false);
                    let expected=SteamFocusRingAnim::at_elapsed(absolute as f32 / 1e9,false);
                    // The existing sub-microsecond terminal tolerance also
                    // covers fractional boundaries just below nominal 2.8s.
                    if absolute >= 2_800_000_000 || !expected.animating {
                        assert!(!sample.animating,"late terminal {first_mhz}->{second_mhz}");
                        assert_eq!(ring.next_repaint_delay(),None);
                        settled=true;
                        break;
                    }
                    assert!(sample.animating);
                    assert!((sample.outline_alpha-expected.outline_alpha).abs()<0.000_01);
                    assert!((sample.flash_alpha-expected.flash_alpha).abs()<0.000_01);
                    assert!(ring.next_repaint_delay().is_some());
                    if segment==0 && absolute>=1_100_000_000 { break; }
                }
                if settled {break;}
            }
            assert!(settled,"continuous native-clock sequence terminates");
            assert_eq!(ring.advance(1.0,false),SteamFocusRingAnim::new().sample());
        }
    }

    #[test]
    fn w52_steam_ring_resume_and_clock_rollback_never_reopen_terminal() {
        let mut ring=SteamFocusRingAnim::new();
        ring.trigger(false);
        // The preceding idle gap is not the new focus's first paint.
        assert!(ring.advance(3600.0,false).animating);
        let entry=ring.sample();
        for invalid in [f32::NAN,f32::INFINITY,-1.0,0.0] {
            assert_eq!(ring.advance(invalid,false),entry);
        }
        assert!(!ring.advance(3600.0,false).animating);
        assert_eq!(ring.next_repaint_delay(),None);
        assert_eq!(ring.advance(-20.0,false),SteamFocusRingAnim::new().sample());
        ring.trigger(false);
        // A zero-time first sample is consumed; the next late actual
        // callback must expire, not be mistaken for the preceding idle.
        assert!(ring.advance(0.0,false).animating);
        assert!(!ring.advance(3.2,false).animating);
        assert_eq!(ring.next_repaint_delay(),None);
        ring.trigger(false);
        assert!(!ring.advance(0.01,true).animating);
        assert_eq!(ring.next_repaint_delay(),None);
    }

    #[test]
    fn steam_ring_motion_toggle_preserves_independent_repaint_deadlines() {
        use crate::bigpicture::frame_pacer::FramePacerState;
        use std::time::Duration;

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let ms = Duration::from_millis;
        let tick = 1.0 / 120.0;
        let mut paint_frame = |n, ring: &SteamFocusRingAnim, deadlines: [Option<Duration>; 3]| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    time: Some(f64::from(n) / 120.0),
                    predicted_dt: tick,
                    ..egui::RawInput::default()
                },
                |ui| {
                    if let Some(delay) = ring.next_repaint_delay() {
                        ui.ctx().request_repaint_after(delay);
                    }
                    // Synthetic OSK, drawer and Toast requests go directly to
                    // egui, as the native owners do; they are not pacer reasons.
                    for deadline in deadlines.into_iter().flatten() {
                        ui.ctx().request_repaint_after(deadline);
                    }
                    let mut pacer = FramePacerState::new();
                    pacer.begin_frame();
                    if deadlines.iter().any(Option::is_some) {
                        pacer.set_clock_boundary_ms(1_000);
                    }
                    pacer.plan_repaint(0).apply(ui.ctx());
                },
            );
            textures.finish(&mut output);
            output
                .viewport_output
                .get(&egui::ViewportId::ROOT)
                .expect("ROOT output")
                .repaint_delay
        };

        let mut ring = SteamFocusRingAnim::new();
        // Consume egui's bootstrap repaint before checking the competing timers.
        for n in 0..3 {
            paint_frame(n, &ring, [None; 3]);
        }
        ring.trigger(false);
        for _ in 0..333 {
            ring.advance(tick, false);
        }
        let terminal = ring.next_repaint_delay().unwrap();
        assert!(terminal > ms(24) && terminal < ms(26));
        assert_eq!(
            paint_frame(3, &ring, [Some(ms(500)), Some(ms(28)), Some(ms(29))]),
            terminal
        );

        // Neither toggle happens as the old pulse naturally finishes.
        // Without the snap/retirement the ring would still beat Toast here.
        let mut uninterrupted = ring;
        assert!(uninterrupted.advance(tick, false).animating);
        assert!(uninterrupted.next_repaint_delay().unwrap() < ms(21));
        ring.advance(tick, true);
        assert_eq!(
            paint_frame(4, &ring, [Some(ms(492)), Some(ms(1_000)), Some(ms(21))]),
            ms(21)
        );
        assert!(uninterrupted.advance(tick, false).animating);
        assert!(uninterrupted.next_repaint_delay().unwrap() < ms(13));
        ring.advance(tick, false);
        assert_eq!(
            paint_frame(5, &ring, [Some(ms(483)), Some(ms(992)), Some(ms(13))]),
            ms(13)
        );
        assert_eq!(
            paint_frame(7, &ring, [Some(ms(467)), Some(ms(975)), None]),
            ms(467)
        );
        assert_eq!(paint_frame(131, &ring, [None; 3]), Duration::MAX);
    }

    #[test]
    fn m43f_reduced_motion_retires_reversed_focus_and_only_fresh_navigation_rearms() {
        for hz in [15.0_f32, 120.0] {
            let step = 1.0 / hz;
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut glide = FocusRectSpring::new();
            let mut ring = SteamFocusRingAnim::new();
            let a = Rect::from_min_size(pos2(10.0, 20.0), vec2(40.0, 20.0));
            let b = a.translate(vec2(240.0, 0.0));
            let c = a.translate(vec2(95.0, 15.0));
            let mut time = 1.0;
            let mut frame = |toggle: Option<bool>, target: Option<Rect>| {
                time += f64::from(step);
                let mut pose = None;
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        time: Some(time),
                        predicted_dt: step,
                        ..Default::default()
                    },
                    |ui| {
                        if let Some(reduced) = toggle {
                            set_reduced_motion_ctx(ui.ctx(), reduced);
                        }
                        let reduced = is_reduced_motion_ctx(ui.ctx());
                        let (stable, elapsed) = ui.input(|i| (i.stable_dt, i.unstable_dt));
                        if let Some(target) = target {
                            glide.set_target(target, reduced);
                            ring.trigger(reduced);
                        }
                        let rect = glide.advance_frame(stable, elapsed, reduced);
                        let ring_sample = ring.advance(elapsed, reduced);
                        pose = Some((rect, glide.is_animating(), ring_sample, ring.next_repaint_delay()));
                    },
                );
                textures.finish(&mut out);
                pose.expect("the synthetic egui frame ran")
            };

            assert_eq!(frame(None, Some(a)).0, Some(a));
            let outward = frame(None, Some(b));
            let outward_rect = outward.0.unwrap();
            assert!(a.min.x < outward_rect.min.x && outward_rect.min.x < b.min.x);
            assert!(outward.1 && outward.2.animating && outward.3.is_some());

            let reversing = frame(None, Some(a));
            let reverse_rect = reversing.0.unwrap();
            assert!(a.min.x < reverse_rect.min.x && reverse_rect.min.x < outward_rect.min.x);
            assert!(reversing.1 && reversing.2.animating);

            let resting_ring = SteamFocusRingAnim::new().sample();
            let settled = (Some(a), false, resting_ring, None);
            assert_eq!(frame(Some(true), None), settled);
            // The previous trajectory would not have finished at this
            // cadence yet; turning motion on must not display it again.
            assert_eq!(frame(Some(false), None), settled);

            let fresh = frame(None, Some(c));
            let fresh_rect = fresh.0.unwrap();
            assert!(a.min.x < fresh_rect.min.x && fresh_rect.min.x < c.min.x);
            assert!(fresh.1 && fresh.2.animating && fresh.3.is_some());
            assert_eq!(frame(Some(true), Some(b)), (Some(b), false, resting_ring, None));
            assert_eq!(frame(Some(false), None), (Some(b), false, resting_ring, None));
        }
    }

    #[test]
    fn steam_focus_ring_reduced_motion_snaps_instantly_zero_repaints() {
        let mut ring = SteamFocusRingAnim::new();
        ring.trigger(true);
        assert!(!ring.is_animating());
        let s = ring.sample();
        assert_eq!(s.outline_width_px, 2.0);
        assert_eq!(s.outline_alpha, 0.6);
        assert_eq!(s.flash_alpha, 0.0);
        assert!(!s.animating);

        // Mid-flight reduced_motion toggle snaps immediately on next advance.
        ring.trigger(false);
        assert!(ring.is_animating());
        let _ = ring.advance(0.05, false);
        assert!(ring.is_animating());
        let snapped = ring.advance(0.016, true);
        assert!(!ring.is_animating());
        assert!(!snapped.animating);
        assert_eq!(snapped.outline_width_px, 2.0);
        assert_eq!(snapped.outline_alpha, 0.6);
        assert_eq!(snapped.flash_alpha, 0.0);
    }

    #[test]
    fn m56k_off_clip_diagonal_reversals_do_not_repaint_the_enclosing_corner() {
        use std::time::Duration;

        let clip = Rect::from_min_max(pos2(155.0, 155.0), pos2(185.0, 185.0));
        let box_at = |x, y| Rect::from_min_size(pos2(x, y), vec2(15.0, 15.0));
        let a = box_at(32.0, 153.0);
        let b = box_at(153.0, 32.0);
        let c = box_at(162.0, 161.0);
        let outset = 26.0;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut glide = FocusRectSpring::new();
        glide.set_target(a, false);
        let mut time = 2.0;
        let mut frame = |gap: f64, next, reduced| {
            time += gap;
            let mut sample = None;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    time: Some(time),
                    predicted_dt: 1.0 / 120.0,
                    ..Default::default()
                },
                |ui| {
                    if let Some(next) = next {
                        glide.set_target(next, reduced);
                    }
                    let dt = ui.input(|i| (i.stable_dt, i.unstable_dt));
                    let rect = glide.advance_frame(dt.0, dt.1, reduced).unwrap();
                    let wake = glide.is_animating()
                        && focus_motion_may_reach_clip(rect, glide.target(), clip, outset);
                    if wake {
                        ui.ctx().request_repaint();
                    }
                    sample = Some((rect, wake, glide.is_animating()));
                },
            );
            textures.finish(&mut output);
            let repaint = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
            (sample.unwrap(), repaint)
        };

        // Consume bootstrap; no focus animation or competing repaint is armed.
        for _ in 0..3 {
            frame(1.0 / 120.0, None, false);
        }
        for (i, target) in [b, a, b, a].into_iter().enumerate() {
            let ((rect, wake, moving), repaint) = frame(1.0 / 120.0, Some(target), false);
            assert!(moving);
            assert!(!rect.expand(outset).intersects(clip));
            if i == 0 {
                assert!(rect.union(target).expand(outset).intersects(clip));
            }
            assert!(!wake, "the bounding corner is not on the diagonal sweep");
            assert_eq!(repaint, Duration::MAX);
        }

        // A newly reachable retarget uses a fresh clock, then the active old
        // segment caps a synthetic resume gap without reopening a settled pose.
        let ((rect, wake, moving), _) = frame(3_600.0, Some(c), false);
        assert!(wake && moving && rect != c);
        let ((rect, wake, moving), _) = frame(3_600.0, None, false);
        assert!(wake && moving && rect != c);
        assert_eq!(frame(0.001, None, true).0, (c, false, false));
        assert_eq!(frame(0.001, None, false).0, (c, false, false));
    }

    #[test]
    fn m56k_swept_clip_keeps_crossings_resized_edges_and_stroke_touches() {
        let clip = Rect::from_min_max(pos2(100.0, 100.0), pos2(140.0, 140.0));
        let left = Rect::from_min_max(pos2(40.0, 82.0), pos2(60.0, 92.0));
        let right = Rect::from_min_max(pos2(180.0, 74.0), pos2(191.0, 92.0));
        assert!(!left.expand(8.0).intersects(clip));
        assert!(!right.expand(8.0).intersects(clip));
        // Both endpoints are off-clip; only the stroke can touch at midflight.
        assert!(focus_motion_may_reach_clip(left, Some(right), clip, 8.0));
        assert!(focus_motion_may_reach_clip(right, Some(left), clip, 8.0));
        assert!(!focus_motion_may_reach_clip(left, Some(right), clip, 7.5));
        // A current visible rectangle remains eligible while leaving the clip.
        let inside = Rect::from_min_max(pos2(118.0, 123.0), pos2(125.0, 127.0));
        assert!(focus_motion_may_reach_clip(inside, Some(right), clip, 0.0));
        assert!(!focus_motion_may_reach_clip(inside, None, Rect::NOTHING, 0.0));
    }

}
