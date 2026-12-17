//! SteamOS-grade smooth handheld animation, easing, and reduced-motion engine.
//!
//! Provides deterministic, frame-pacer-friendly primitives for Big Picture:
//! - Exact SteamOS motion timing presets (`MotionPreset`).
//! - Scalar interpolator (`AnimValue`) and smooth `egui::Rect` focus glide
//!   (`FocusRectSpring`) with strict `dt` clamping (`0.0..=0.05` s) so waking
//!   from sleep or a frame stall never overshoots or produces `NaN`.
//! - Strict `reduced_motion` support that snaps immediately in 0 ms with
//!   `is_animating() == false` (zero wasted frames).
//! - Critically damped smooth scroll (`ScrollMomentum`) for D-pad and stick
//!   page scrolling with target clamping inside `[0.0, max_scroll]` and crisp
//!   snap when `< 0.5 px` remaining.

#![allow(dead_code)]

use egui::{Rect, pos2};

/// Maximum per-frame delta time accepted by any motion primitive (50 ms / 20 FPS floor).
///
/// Prevents sleep/wake jumps or GC/OS pauses from causing wild overshoot or `NaN`.
pub const MAX_DT_SECS: f32 = 0.05;

/// Resting scale for an unfocused game capsule card.
pub const CARD_SCALE_REST: f32 = 1.0;

/// Popped scale for a focused game capsule card.
pub const CARD_SCALE_FOCUSED: f32 = 1.04;

/// Starting scale for a modal dialog fading in.
pub const MODAL_SCALE_HIDDEN: f32 = 0.96;

/// Resting scale for a fully visible modal dialog.
pub const MODAL_SCALE_VISIBLE: f32 = 1.0;

/// Distance threshold (in logical pixels) below which `ScrollMomentum` snaps cleanly to target.
pub const SCROLL_SNAP_EPSILON_PX: f32 = 0.5;

/// Default angular frequency (rad/s) for critically damped handheld scroll momentum.
pub const DEFAULT_SCROLL_OMEGA: f32 = 18.0;

const VALUE_EPSILON: f32 = 1e-4;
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

/// Evaluate a CSS `cubic-bezier(x1, y1, x2, y2)` timing function at normalized
/// time `t` in `[0.0, 1.0]` using safeguarded Newton-Raphson + bisection.
fn eval_cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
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

    sample_y(u).clamp(0.0, 1.0)
}

/// Verbatim SteamOS `sp.css` item-focus timing curve:
/// `cubic-bezier(0.17, 0.45, 0.14, 0.83)`.
#[inline]
pub fn cubic_bezier_steam_focus(t: f32) -> f32 {
    eval_cubic_bezier(0.17, 0.45, 0.14, 0.83, t)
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

/// Scale `rect` uniformly around its center by `scale`.
///
/// Non-finite input rectangles safely fall back to `Rect::ZERO`, and
/// non-finite/negative scales or overflow fall back cleanly to finite bounds.
#[inline]
pub fn scale_rect_around_center(rect: Rect, scale: f32) -> Rect {
    if !rect_is_finite(rect) {
        return Rect::ZERO;
    }
    let s = if scale.is_finite() && scale >= 0.0 {
        scale
    } else {
        1.0
    };
    let scaled = Rect::from_center_size(rect.center(), rect.size() * s);
    if rect_is_finite(scaled) { scaled } else { rect }
}

#[inline]
fn rect_is_finite(rect: Rect) -> bool {
    rect.min.x.is_finite()
        && rect.min.y.is_finite()
        && rect.max.x.is_finite()
        && rect.max.y.is_finite()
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

/// Exact SteamOS handheld motion presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MotionPreset {
    /// 220 ms, cubic ease-out — Left Steam Menu & Right QAM drawers.
    DrawerSlide,
    /// 140 ms, cubic ease-out — focus ring / selection pill transition.
    FocusGlide,
    /// 120 ms, cubic ease-out — 1.00 -> 1.04 focused game capsule pop.
    CardScalePop,
    /// 160 ms, cubic ease-out — 0.96 -> 1.00 scale + opacity modal transition.
    ModalFadeScale,
    /// 200 ms, cubic ease-out — toast notification slide.
    ToastSlide,
    /// 320 ms, `cubic-bezier(0.17, 0.45, 0.14, 0.83)` — verbatim `sp.css` item focus transform.
    SteamItemFocus,
}

impl MotionPreset {
    /// Preset duration in milliseconds.
    #[inline]
    pub const fn duration_ms(self) -> u32 {
        match self {
            Self::DrawerSlide => 220,
            Self::FocusGlide => 140,
            Self::CardScalePop => 120,
            Self::ModalFadeScale => 160,
            Self::ToastSlide => 200,
            Self::SteamItemFocus => 320,
        }
    }

    /// Preset duration in seconds.
    #[inline]
    pub const fn duration_secs(self) -> f32 {
        match self {
            Self::DrawerSlide => 0.22,
            Self::FocusGlide => 0.14,
            Self::CardScalePop => 0.12,
            Self::ModalFadeScale => 0.16,
            Self::ToastSlide => 0.20,
            Self::SteamItemFocus => 0.32,
        }
    }

    /// Evaluate the preset's easing curve for normalized time `t` in `[0.0, 1.0]`.
    #[inline]
    pub fn ease(self, t: f32) -> f32 {
        match self {
            Self::DrawerSlide
            | Self::FocusGlide
            | Self::CardScalePop
            | Self::ModalFadeScale
            | Self::ToastSlide => ease_out_cubic(t),
            Self::SteamItemFocus => cubic_bezier_steam_focus(t),
        }
    }

    /// Sample an eased value between `from` and `to` at normalized time `t`.
    #[inline]
    pub fn sample_range(self, from: f32, to: f32, t: f32) -> f32 {
        lerp(from, to, self.ease(t))
    }

    /// Compute the game capsule pop scale (`1.00..=1.04`) for normalized time `t`.
    #[inline]
    pub fn card_scale_pop(t: f32) -> f32 {
        Self::CardScalePop
            .sample_range(CARD_SCALE_REST, CARD_SCALE_FOCUSED, t)
            .clamp(CARD_SCALE_REST, CARD_SCALE_FOCUSED)
    }

    /// Compute `(scale, opacity)` for a modal transition (`0.96..=1.00`, `0.0..=1.0`).
    #[inline]
    pub fn modal_fade_scale(t: f32) -> (f32, f32) {
        let eased = Self::ModalFadeScale.ease(t);
        let scale = lerp(MODAL_SCALE_HIDDEN, MODAL_SCALE_VISIBLE, eased)
            .clamp(MODAL_SCALE_HIDDEN, MODAL_SCALE_VISIBLE);
        let opacity = eased.clamp(0.0, 1.0);
        (scale, opacity)
    }
}

/// Scalar `f32` interpolator driven by a `MotionPreset`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnimValue {
    preset: MotionPreset,
    start: f32,
    current: f32,
    target: f32,
    elapsed: f32,
    animating: bool,
}

impl AnimValue {
    /// Create a settled `AnimValue` at `initial` using `preset`.
    pub fn new(initial: f32, preset: MotionPreset) -> Self {
        let safe = if initial.is_finite() { initial } else { 0.0 };
        Self {
            preset,
            start: safe,
            current: safe,
            target: safe,
            elapsed: 0.0,
            animating: false,
        }
    }

    /// Create a `CardScalePop` animator initialized to rest (`1.00`) or focused (`1.04`).
    pub fn card_scale(focused: bool) -> Self {
        let initial = if focused {
            CARD_SCALE_FOCUSED
        } else {
            CARD_SCALE_REST
        };
        Self::new(initial, MotionPreset::CardScalePop)
    }

    /// Create a `ModalFadeScale` animator initialized to hidden (`0.0`) or visible (`1.0`).
    pub fn modal_progress(visible: bool) -> Self {
        Self::new(if visible { 1.0 } else { 0.0 }, MotionPreset::ModalFadeScale)
    }

    /// Active motion preset.
    #[inline]
    pub const fn preset(&self) -> MotionPreset {
        self.preset
    }

    /// Update the motion preset used for subsequent transitions.
    #[inline]
    pub fn set_preset(&mut self, preset: MotionPreset) {
        self.preset = preset;
    }

    /// Current interpolated value.
    #[inline]
    pub const fn value(&self) -> f32 {
        self.current
    }

    /// Current target value.
    #[inline]
    pub const fn target(&self) -> f32 {
        self.target
    }

    /// Normalized progress in `[0.0, 1.0]`. Returns `1.0` when settled.
    #[inline]
    pub fn progress(&self) -> f32 {
        if !self.animating {
            return 1.0;
        }
        let duration = self.preset.duration_secs();
        if duration <= 0.0 {
            1.0
        } else if !self.elapsed.is_finite() || self.elapsed <= 0.0 {
            0.0
        } else {
            (self.elapsed / duration).clamp(0.0, 1.0)
        }
    }

    /// Returns `true` while a transition is still in progress.
    ///
    /// Frame pacers can drop back to idle the exact frame this returns `false`.
    #[inline]
    pub const fn is_animating(&self) -> bool {
        self.animating
    }

    /// Immediately snap to `value` with zero animation frames.
    pub fn snap_to(&mut self, value: f32) {
        if !value.is_finite() {
            return;
        }
        self.start = value;
        self.current = value;
        self.target = value;
        self.elapsed = 0.0;
        self.animating = false;
    }

    /// Set a new target value.
    ///
    /// When `reduced_motion` is `true`, snaps immediately to `target` in 0 ms
    /// (`is_animating() == false`).
    pub fn set_target(&mut self, target: f32, reduced_motion: bool) {
        if !target.is_finite() {
            return;
        }
        if reduced_motion {
            self.snap_to(target);
            return;
        }
        if (self.target - target).abs() <= VALUE_EPSILON {
            if !self.animating {
                self.snap_to(target);
            }
            return;
        }
        if (self.current - target).abs() <= VALUE_EPSILON {
            self.snap_to(target);
            return;
        }
        self.start = self.current;
        self.target = target;
        self.elapsed = 0.0;
        self.animating = true;
    }

    /// Convenience helper for `CardScalePop` animators: targets `1.04` when focused, `1.00` otherwise.
    pub fn set_card_focused(&mut self, focused: bool, reduced_motion: bool) {
        let target = if focused {
            CARD_SCALE_FOCUSED
        } else {
            CARD_SCALE_REST
        };
        self.set_target(target, reduced_motion);
    }

    /// Advance the animation by `dt` seconds (strictly clamped to `0.0..=0.05` s).
    ///
    /// Returns the updated value.
    pub fn advance(&mut self, dt: f32, reduced_motion: bool) -> f32 {
        if reduced_motion {
            if self.target.is_finite() {
                self.snap_to(self.target);
            } else {
                self.snap_to(if self.current.is_finite() { self.current } else { 0.0 });
            }
            return self.current;
        }
        if !self.animating {
            return self.current;
        }
        if !self.start.is_finite() || !self.target.is_finite() {
            let safe = if self.target.is_finite() {
                self.target
            } else if self.current.is_finite() {
                self.current
            } else {
                0.0
            };
            self.snap_to(safe);
            return self.current;
        }
        if !self.elapsed.is_finite() || self.elapsed < 0.0 {
            self.elapsed = 0.0;
        }
        let dt = clamp_dt(dt);
        if dt == 0.0 {
            return self.current;
        }
        self.elapsed += dt;
        let duration = self.preset.duration_secs();
        if duration <= 0.0 || self.elapsed >= duration {
            self.current = self.target;
            self.start = self.target;
            self.elapsed = duration;
            self.animating = false;
        } else {
            let t = (self.elapsed / duration).clamp(0.0, 1.0);
            let eased = self.preset.ease(t);
            let next = lerp(self.start, self.target, eased);
            if !next.is_finite() {
                self.snap_to(self.target);
            } else {
                self.current = next;
            }
        }
        self.current
    }
}

/// Smooth `egui::Rect` focus ring / selection pill glide interpolator.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FocusRectSpring {
    preset: MotionPreset,
    start: Option<Rect>,
    current: Option<Rect>,
    target: Option<Rect>,
    elapsed: f32,
    animating: bool,
}

impl Default for FocusRectSpring {
    fn default() -> Self {
        Self::new()
    }
}

impl FocusRectSpring {
    /// Create a new `FocusRectSpring` using `MotionPreset::FocusGlide` (140 ms).
    pub const fn new() -> Self {
        Self::with_preset(MotionPreset::FocusGlide)
    }

    /// Create a new `FocusRectSpring` with a custom `MotionPreset`.
    pub const fn with_preset(preset: MotionPreset) -> Self {
        Self {
            preset,
            start: None,
            current: None,
            target: None,
            elapsed: 0.0,
            animating: false,
        }
    }

    /// Active motion preset.
    #[inline]
    pub const fn preset(&self) -> MotionPreset {
        self.preset
    }

    /// Current interpolated focus rectangle, if initialized.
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
        self.animating = false;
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
        self.animating = false;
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
            if !self.animating {
                self.snap_to(target);
            }
            return;
        }
        if rect_approx_eq(current, target, RECT_EPSILON_PX) {
            self.snap_to(target);
            return;
        }
        self.start = Some(current);
        self.target = Some(target);
        self.elapsed = 0.0;
        self.animating = true;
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
        }
        let dt = clamp_dt(dt);
        if dt == 0.0 {
            return self.current;
        }
        self.elapsed += dt;
        let duration = self.preset.duration_secs();
        if duration <= 0.0 || self.elapsed >= duration {
            self.snap_to(target);
        } else {
            let t = (self.elapsed / duration).clamp(0.0, 1.0);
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

/// Critically damped smooth scroll controller for D-pad and stick page scrolling.
///
/// Uses the closed-form analytical solution for a critically damped harmonic
/// oscillator (`zeta = 1.0`), guaranteeing zero overshoot, unconditional
/// numerical stability, strict `[0.0, max_scroll]` target clamping, and crisp
/// snapping when `< 0.5 px` remains.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollMomentum {
    offset: f32,
    target: f32,
    velocity: f32,
    max_scroll: f32,
    omega: f32,
    animating: bool,
}

impl Default for ScrollMomentum {
    fn default() -> Self {
        Self::new(0.0)
    }
}

impl ScrollMomentum {
    /// Create a new `ScrollMomentum` with `max_scroll` (clamped to `>= 0.0`).
    pub fn new(max_scroll: f32) -> Self {
        Self::with_omega(max_scroll, DEFAULT_SCROLL_OMEGA)
    }

    /// Create a new `ScrollMomentum` with custom angular frequency `omega` (rad/s).
    pub fn with_omega(max_scroll: f32, omega: f32) -> Self {
        let safe_max = if max_scroll.is_finite() && max_scroll > 0.0 {
            max_scroll
        } else {
            0.0
        };
        let safe_omega = if omega.is_finite() && omega > 0.0 {
            omega
        } else {
            DEFAULT_SCROLL_OMEGA
        };
        Self {
            offset: 0.0,
            target: 0.0,
            velocity: 0.0,
            max_scroll: safe_max,
            omega: safe_omega,
            animating: false,
        }
    }

    /// Current scroll offset in logical pixels (`0.0..=max_scroll`).
    #[inline]
    pub const fn offset(&self) -> f32 {
        self.offset
    }

    /// Target scroll offset in logical pixels (`0.0..=max_scroll`).
    #[inline]
    pub const fn target(&self) -> f32 {
        self.target
    }

    /// Current maximum scroll bound (`>= 0.0`).
    #[inline]
    pub const fn max_scroll(&self) -> f32 {
        self.max_scroll
    }

    /// Current scroll velocity in logical pixels per second.
    #[inline]
    pub const fn velocity(&self) -> f32 {
        self.velocity
    }

    /// Returns `true` while scroll momentum is still settling toward `target`.
    #[inline]
    pub const fn is_animating(&self) -> bool {
        self.animating
    }

    /// Update the maximum scroll extent, re-clamping `offset` and `target` inside `[0.0, max_scroll]`.
    pub fn set_max_scroll(&mut self, max_scroll: f32, reduced_motion: bool) {
        self.max_scroll = if max_scroll.is_finite() && max_scroll > 0.0 {
            max_scroll
        } else {
            0.0
        };
        self.target = self.target.clamp(0.0, self.max_scroll);
        self.offset = self.offset.clamp(0.0, self.max_scroll);
        if reduced_motion || (self.target - self.offset).abs() < SCROLL_SNAP_EPSILON_PX {
            self.offset = self.target;
            self.velocity = 0.0;
            self.animating = false;
        }
    }

    /// Immediately snap scroll offset and target to `offset` (clamped to `[0.0, max_scroll]`).
    pub fn snap_to(&mut self, offset: f32) {
        if !offset.is_finite() {
            return;
        }
        let clamped = offset.clamp(0.0, self.max_scroll);
        self.offset = clamped;
        self.target = clamped;
        self.velocity = 0.0;
        self.animating = false;
    }

    /// Set a new target scroll offset, strictly clamped inside `[0.0, max_scroll]`.
    ///
    /// Snaps immediately when `reduced_motion` is `true` or `< 0.5 px` remains.
    pub fn set_target(&mut self, target: f32, reduced_motion: bool) {
        if !target.is_finite() {
            return;
        }
        let clamped = target.clamp(0.0, self.max_scroll);
        self.target = clamped;
        if reduced_motion || (self.target - self.offset).abs() < SCROLL_SNAP_EPSILON_PX {
            self.offset = clamped;
            self.velocity = 0.0;
            self.animating = false;
        } else {
            self.animating = true;
        }
    }

    /// Adjust the target scroll offset by `delta_px` (clamped inside `[0.0, max_scroll]`).
    pub fn scroll_by(&mut self, delta_px: f32, reduced_motion: bool) {
        if !delta_px.is_finite() {
            return;
        }
        let next = (self.target + delta_px).clamp(0.0, self.max_scroll);
        self.set_target(next, reduced_motion);
    }

    /// Advance critically damped scroll physics by `dt` seconds (clamped to `0.0..=0.05` s).
    ///
    /// Snaps cleanly to `target` with `is_animating() == false` once `< 0.5 px` remains.
    pub fn advance(&mut self, dt: f32, reduced_motion: bool) -> f32 {
        if reduced_motion {
            self.offset = self.target;
            self.velocity = 0.0;
            self.animating = false;
            return self.offset;
        }
        if !self.animating {
            return self.offset;
        }
        let dt = clamp_dt(dt);
        if dt == 0.0 {
            return self.offset;
        }

        let x0 = self.offset - self.target;
        let v0 = self.velocity;
        let w = self.omega;
        let decay = (-w * dt).exp();
        let coeff = v0 + w * x0;
        let next_x = decay * (x0 + coeff * dt);
        let next_v = decay * (v0 - w * coeff * dt);
        let mut next_offset = self.target + next_x;
        let mut next_velocity = next_v;

        if !next_offset.is_finite() || !next_velocity.is_finite() {
            self.offset = self.target;
            self.velocity = 0.0;
            self.animating = false;
            return self.offset;
        }

        if next_offset <= 0.0 {
            next_offset = 0.0;
            if next_velocity < 0.0 {
                next_velocity = 0.0;
            }
        } else if next_offset >= self.max_scroll {
            next_offset = self.max_scroll;
            if next_velocity > 0.0 {
                next_velocity = 0.0;
            }
        }

        if (self.target - next_offset).abs() < SCROLL_SNAP_EPSILON_PX {
            self.offset = self.target;
            self.velocity = 0.0;
            self.animating = false;
        } else {
            self.offset = next_offset;
            self.velocity = next_velocity;
        }
        self.offset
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
const FOCUS_RING_PULSE_CYCLES: u32 = 20;
const FOCUS_RING_TOTAL_SECS: f32 =
    FOCUS_RING_PULSE_DELAY_SECS + FOCUS_RING_PULSE_PERIOD_SECS * (FOCUS_RING_PULSE_CYCLES as f32);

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

/// Verbatim `sp.css` 4-stage `.FocusRing` state machine:
/// - `collapse`: `12px -> 2px` over `0.4s ease`
/// - `flash`: `0.08 -> 0.0` white background wash over `0.5s ease`
/// - `fadeIn`: `0.0 -> 0.6` outline alpha over `0.4s ease`
/// - `pulse`: `1.2s ease-in-out` starting at `0.4s` for `20` cycles (`1.0 -> 0.4 -> 1.0`),
///   then resting cleanly at `2.0px` @ `0.6` alpha with `is_animating() == false`.
///
/// Under `reduced_motion == true`, snaps immediately to steady `2.0px` @ `0.6` alpha
/// with `flash_alpha == 0.0` and `animating == false` (zero wasted repaints).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SteamFocusRingAnim {
    elapsed_secs: f32,
    animating: bool,
    reduced_motion: bool,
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
        }
    }

    /// Trigger the 4-stage `.FocusRing` animation on focus target change.
    ///
    /// When `reduced_motion` is `true`, snaps immediately to steady resting state
    /// (`2.0px`, `0.6` alpha, `0.0` flash, `animating == false`).
    pub fn trigger(&mut self, reduced_motion: bool) {
        self.reduced_motion = reduced_motion;
        if reduced_motion {
            self.elapsed_secs = FOCUS_RING_TOTAL_SECS;
            self.animating = false;
        } else {
            self.elapsed_secs = 0.0;
            self.animating = true;
        }
    }

    /// Advance the focus ring timeline by `dt_secs` (clamped to `0.0..=MAX_DT_SECS`).
    pub fn advance(&mut self, dt_secs: f32, reduced_motion: bool) -> SteamFocusRingSample {
        if reduced_motion {
            self.reduced_motion = true;
            self.elapsed_secs = FOCUS_RING_TOTAL_SECS;
            self.animating = false;
            return self.sample();
        }
        self.reduced_motion = false;
        if !self.animating {
            return self.sample();
        }
        if !self.elapsed_secs.is_finite() || self.elapsed_secs < 0.0 {
            self.elapsed_secs = 0.0;
        }
        let dt = clamp_dt(dt_secs);
        if dt > 0.0 {
            self.elapsed_secs += dt;
            if self.elapsed_secs >= FOCUS_RING_TOTAL_SECS {
                self.elapsed_secs = FOCUS_RING_TOTAL_SECS;
                self.animating = false;
            }
        }
        self.sample()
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
            self.elapsed_secs.min(FOCUS_RING_TOTAL_SECS)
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
    fn preset_durations_match_steamos_spec() {
        assert_eq!(MotionPreset::DrawerSlide.duration_ms(), 220);
        assert_eq!(MotionPreset::FocusGlide.duration_ms(), 140);
        assert_eq!(MotionPreset::CardScalePop.duration_ms(), 120);
        assert_eq!(MotionPreset::ModalFadeScale.duration_ms(), 160);
        assert_eq!(MotionPreset::ToastSlide.duration_ms(), 200);
        assert_eq!(MotionPreset::SteamItemFocus.duration_ms(), 320);
        assert!((MotionPreset::SteamItemFocus.duration_secs() - 0.32).abs() < 1e-6);
        assert_eq!(CARD_SCALE_FOCUSED, 1.04);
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
        let mut anim = AnimValue::new(0.0, MotionPreset::DrawerSlide);
        anim.set_target(1.0, true);
        assert_eq!(anim.value(), 1.0);
        assert!(!anim.is_animating());

        // Switching reduced_motion on mid-flight also snaps immediately on next advance.
        let mut mid = AnimValue::new(0.0, MotionPreset::ToastSlide);
        mid.set_target(1.0, false);
        assert!(mid.is_animating());
        assert_eq!(mid.advance(0.016, true), 1.0);
        assert!(!mid.is_animating());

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

        // ScrollMomentum snaps immediately under reduced_motion.
        let mut scroll = ScrollMomentum::new(1000.0);
        scroll.set_target(420.0, true);
        assert_eq!(scroll.offset(), 420.0);
        assert!(!scroll.is_animating());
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

        // AnimValue: dt = NaN does not poison; dt = 100.0 clamps to 0.05 s (partway through 220 ms).
        let mut anim = AnimValue::new(0.0, MotionPreset::DrawerSlide);
        anim.set_target(1.0, false);
        let after_nan = anim.advance(f32::NAN, false);
        assert!(after_nan.is_finite());
        assert_eq!(after_nan, 0.0);
        assert!(anim.is_animating());

        let after_wake = anim.advance(100.0, false);
        assert!(after_wake.is_finite());
        assert!(after_wake > 0.0 && after_wake < 1.0);
        assert!(anim.is_animating());

        // Non-finite target is ignored safely.
        anim.set_target(f32::NAN, false);
        assert!(anim.target().is_finite());
        assert!(anim.value().is_finite());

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

        // ScrollMomentum: dt = NaN and dt = 100.0 never overshoot or produce NaN.
        let mut scroll = ScrollMomentum::new(500.0);
        scroll.set_target(300.0, false);
        let s_nan = scroll.advance(f32::NAN, false);
        assert_eq!(s_nan, 0.0);
        let s_wake = scroll.advance(100.0, false);
        assert!(s_wake.is_finite());
        assert!(s_wake > 0.0 && s_wake <= 300.0);
    }

    #[test]
    fn card_scale_pop_stays_within_exact_bounds() {
        for step in 0..=100 {
            let t = step as f32 / 100.0;
            let scale = MotionPreset::card_scale_pop(t);
            assert!(
                (CARD_SCALE_REST..=CARD_SCALE_FOCUSED).contains(&scale),
                "card_scale_pop({t}) = {scale} outside 1.0..=1.04"
            );
        }
        assert_eq!(MotionPreset::card_scale_pop(0.0), 1.0);
        assert_eq!(MotionPreset::card_scale_pop(1.0), 1.04);

        // Animate focus in (1.00 -> 1.04) and out (1.04 -> 1.00) over 120 ms.
        let mut card = AnimValue::card_scale(false);
        assert_eq!(card.value(), 1.0);
        card.set_card_focused(true, false);
        assert!(card.is_animating());
        for _ in 0..10 {
            let s = card.advance(0.016, false);
            assert!((1.0..=1.04).contains(&s), "scale {s} outside 1.0..=1.04");
        }
        assert!(!card.is_animating());
        assert_eq!(card.value(), 1.04);

        card.set_card_focused(false, false);
        assert!(card.is_animating());
        for _ in 0..10 {
            let s = card.advance(0.016, false);
            assert!((1.0..=1.04).contains(&s), "scale {s} outside 1.0..=1.04");
        }
        assert!(!card.is_animating());
        assert_eq!(card.value(), 1.0);
    }

    #[test]
    fn modal_fade_scale_stays_within_bounds() {
        assert_eq!(MotionPreset::modal_fade_scale(0.0), (0.96, 0.0));
        assert_eq!(MotionPreset::modal_fade_scale(1.0), (1.0, 1.0));
        let (scale, opacity) = MotionPreset::modal_fade_scale(0.5);
        assert!((0.96..=1.0).contains(&scale));
        assert!((0.0..=1.0).contains(&opacity));
        assert!(opacity > 0.5);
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
    fn scroll_momentum_clamps_target_and_converges_without_overshoot() {
        let mut scroll = ScrollMomentum::new(600.0);

        // Target clamps inside [0.0, max_scroll].
        scroll.set_target(999.0, false);
        assert_eq!(scroll.target(), 600.0);
        assert!(scroll.is_animating());

        let mut prev = scroll.offset();
        let mut frames = 0;
        while scroll.is_animating() && frames < 120 {
            let cur = scroll.advance(0.016, false);
            assert!(cur >= prev, "scroll must approach monotonically without bounce");
            assert!(cur <= 600.0, "critically damped scroll must not overshoot target");
            prev = cur;
            frames += 1;
        }
        assert!(!scroll.is_animating(), "scroll should settle well within 120 frames");
        assert_eq!(scroll.offset(), 600.0);
        assert_eq!(scroll.velocity(), 0.0);

        // Negative scroll clamps to 0.0 and snaps cleanly when < 0.5 px remaining.
        scroll.scroll_by(-10_000.0, false);
        assert_eq!(scroll.target(), 0.0);
        let mut down_frames = 0;
        while scroll.is_animating() && down_frames < 120 {
            let cur = scroll.advance(0.016, false);
            assert!((0.0..=600.0).contains(&cur));
            down_frames += 1;
        }
        assert!(!scroll.is_animating());
        assert_eq!(scroll.offset(), 0.0);

        // Target within < 0.5 px snaps immediately without starting an animation.
        scroll.set_target(0.4, false);
        assert!(!scroll.is_animating());
        assert_eq!(scroll.offset(), 0.4);
    }

    #[test]
    fn lerp_and_scale_rect_harden_against_nan_inf_and_overflow() {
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

        // Non-finite input rect or scale never produces NaN/Inf.
        assert_eq!(scale_rect_around_center(Rect::NOTHING, 1.04), Rect::ZERO);
        let finite = Rect::from_min_size(pos2(10.0, 20.0), vec2(100.0, 50.0));
        assert_eq!(scale_rect_around_center(finite, f32::NAN), finite);
        assert_eq!(scale_rect_around_center(finite, -2.0), finite);
        assert_eq!(scale_rect_around_center(finite, f32::INFINITY), finite);
        assert!(rect_is_finite(scale_rect_around_center(finite, f32::MAX)));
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
    fn scroll_momentum_handles_overflow_nan_suspend_and_midflight_reduced_motion() {
        let mut scroll = ScrollMomentum::new(1_000.0);
        scroll.scroll_by(f32::MAX, false);
        assert_eq!(scroll.target(), 1_000.0);
        assert!(scroll.is_animating());

        // Non-finite delta/target ignored safely.
        scroll.scroll_by(f32::NAN, false);
        scroll.scroll_by(f32::INFINITY, false);
        scroll.set_target(f32::NEG_INFINITY, false);
        assert_eq!(scroll.target(), 1_000.0);

        // Suspend/resume spike clamps to MAX_DT_SECS without overshoot.
        let after_suspend = scroll.advance(7_200.0, false);
        assert!(after_suspend.is_finite());
        assert!(after_suspend > 0.0 && after_suspend <= 1_000.0);

        // Enabling reduced_motion mid-flight snaps immediately and zeroes velocity.
        let snapped = scroll.advance(0.008, true);
        assert_eq!(snapped, 1_000.0);
        assert_eq!(scroll.velocity(), 0.0);
        assert!(!scroll.is_animating());

        // Negative overflow clamps cleanly to 0.0.
        scroll.scroll_by(-f32::MAX, true);
        assert_eq!(scroll.offset(), 0.0);
        assert_eq!(scroll.target(), 0.0);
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
        assert_eq!(MotionPreset::SteamItemFocus.ease(0.5), mid);
    }

    #[test]
    fn steam_focus_ring_4_stage_timeline_and_20_cycle_completion() {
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

        // Advance to t = 25.0s (+480 * 0.05s): all 20 pulse cycles complete (24.4s), clean rest
        let mut s_25 = s_10;
        for _ in 0..480 {
            s_25 = ring.advance(0.05, false);
        }
        assert!(!ring.is_animating(), "must settle after 20 pulse cycles (24.4s)");
        assert!(!s_25.animating);
        assert_eq!(s_25.outline_width_px, 2.0);
        assert_eq!(s_25.outline_alpha, 0.6);
        assert_eq!(s_25.flash_alpha, 0.0);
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
}
