//! SteamOS / Steam Deck Game Mode interactive component primitives.
//!
//! Pure layout helpers and `egui` 0.37 painter primitives matching the SteamOS
//! Big Picture visual language for wiring into non-web Big Picture screens
//! (Library, Settings, Quick Access, Downloads, Friends, and footer bars).

#![allow(dead_code)]

use egui::epaint::Shadow;
use egui::{Align2, Color32, CornerRadius, Painter, Pos2, Rect, Stroke, StrokeKind, Vec2, pos2, vec2};
use ui::widgets as w;

use super::paint;
use super::steam_sp_tokens::SpPalette;

// ---------- SteamOS / Steam Deck Game Mode palette (single-source SpPalette) ----------

/// Deepest background canvas (`#0e141b`, `sp.css` `--color-greyneutral-2`).
pub const BG_DEEP: Color32 = SpPalette::GREYNEUTRAL_2;
/// Primary surface panel (`#141a21`, `sp.css` `--color-greyneutral-3`).
pub const SURFACE_BASE: Color32 = SpPalette::GREYNEUTRAL_3;
/// Elevated interactive control surface (`#23262e`, `sp.css` `--color-greyneutral-6`).
pub const SURFACE_ELEVATED: Color32 = SpPalette::GREYNEUTRAL_6;
/// High-contrast focused control fill (`#ffffff`).
pub const FOCUS_FILL: Color32 = SpPalette::FOCUS_BG;
/// High-contrast text on `FOCUS_FILL` (`#0e141b`).
pub const FOCUS_TEXT: Color32 = SpPalette::FOCUS_INK;
/// SteamOS active blue accent (`#1a9fff`).
pub const ACCENT_BLUE: Color32 = SpPalette::BLUE_8;
/// Primary body and control label text (`#b8bcbf`, `sp.css` `--color-greyneutral-12`).
pub const TEXT_PRIMARY: Color32 = SpPalette::GREYNEUTRAL_12;
/// Secondary / muted label text (`#8b929a`, `sp.css` `--color-greyneutral-11`).
pub const TEXT_SECONDARY: Color32 = SpPalette::GREYNEUTRAL_11;
/// Play / launch button green (`#59bf40`).
pub const PLAY_GREEN: Color32 = SpPalette::PLAY_GREEN;

/// Gamepad face button colors (exact SteamOS palette).
pub const GLYPH_A: Color32 = SpPalette::PLAY_GREEN;
pub const GLYPH_B: Color32 = SpPalette::DANGER;
pub const GLYPH_X: Color32 = SpPalette::BLUE_8;
pub const GLYPH_Y: Color32 = SpPalette::AMBER;

/// Supporting control surface & track tones.
pub const TOGGLE_OFF_TRACK: Color32 = SpPalette::GREYNEUTRAL_8;
pub const SLIDER_TRACK_BG: Color32 = SpPalette::GREYNEUTRAL_8;
pub const DISABLED_SURFACE: Color32 = SpPalette::GREYNEUTRAL_5;
pub const DISABLED_TEXT: Color32 = SpPalette::GREYNEUTRAL_10;
pub const FOCUS_SUBTITLE: Color32 = SpPalette::GREYNEUTRAL_8;
pub const GLYPH_SHOULDER_BG: Color32 = SpPalette::GREYNEUTRAL_8;
pub const GLYPH_SYSTEM_BG: Color32 = SpPalette::GREYNEUTRAL_7;

/// Standard SteamOS bottom footer bar height at 100% UI scale.
pub const FOOTER_HEIGHT_BASE: f32 = 48.0;
/// Minimum accessible touch/controller interactive target height in logical px.
pub const MIN_INTERACTIVE_HEIGHT: f32 = 44.0;

/// Enforce the `>= 44px` minimum interactive button/row/toggle/slider/pill height at any UI scale.
pub fn min_interactive_height(base: f32, scale: f32) -> f32 {
    let s = sanitize_scale(scale);
    let b = if base.is_finite() && base > 0.0 { base } else { MIN_INTERACTIVE_HEIGHT };
    (b * s).max(MIN_INTERACTIVE_HEIGHT)
}

/// Enforce the `>= 44px` minimum interactive height on a widget hit rect centered vertically around `rect`.
pub fn interactive_hit_rect(rect: Rect, scale: f32) -> Rect {
    let rect = sanitize_rect(rect);
    let min_h = min_interactive_height(MIN_INTERACTIVE_HEIGHT, scale);
    if rect.height() >= min_h {
        rect
    } else {
        let cy = rect.center().y;
        safe_rect(pos2(rect.left(), cy - min_h * 0.5), vec2(rect.width(), min_h))
    }
}

/// Standard segmented tab strip height enforcing the `>= 44px` interactive floor at any scale.
pub fn segmented_tab_strip_height(scale: f32) -> f32 {
    min_interactive_height(MIN_INTERACTIVE_HEIGHT, scale)
}

// ---------- Pure geometry & color helpers ----------

/// Clamp UI scale factor to a safe finite positive value.
pub fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 4.0)
    } else {
        1.0
    }
}

/// Normalize any rect so width and height are guaranteed non-negative and finite.
pub fn sanitize_rect(rect: Rect) -> Rect {
    let min_x = if rect.min.x.is_finite() { rect.min.x } else { 0.0 };
    let min_y = if rect.min.y.is_finite() { rect.min.y } else { 0.0 };
    let max_x = if rect.max.x.is_finite() { rect.max.x.max(min_x) } else { min_x };
    let max_y = if rect.max.y.is_finite() { rect.max.y.max(min_y) } else { min_y };
    Rect::from_min_max(pos2(min_x, min_y), pos2(max_x, max_y))
}

/// Construct a non-negative `Rect` from an origin and size.
pub fn safe_rect(min: Pos2, size: Vec2) -> Rect {
    let w = if size.x.is_finite() { size.x.max(0.0) } else { 0.0 };
    let h = if size.y.is_finite() { size.y.max(0.0) } else { 0.0 };
    let x = if min.x.is_finite() { min.x } else { 0.0 };
    let y = if min.y.is_finite() { min.y } else { 0.0 };
    Rect::from_min_size(pos2(x, y), vec2(w, h))
}

/// Convert a float corner radius to `egui::CornerRadius` safely.
pub fn corner_radius(r: f32) -> CornerRadius {
    let v = if r.is_finite() { r.clamp(0.0, 255.0).round() as u8 } else { 0 };
    CornerRadius::same(v)
}

/// WCAG 2.1 relative luminance for an opaque sRGB `Color32`.
pub fn relative_luminance(c: Color32) -> f32 {
    fn linearize(channel: u8) -> f32 {
        let v = f32::from(channel) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * linearize(c.r()) + 0.7152 * linearize(c.g()) + 0.0722 * linearize(c.b())
}

/// WCAG 2.1 contrast ratio between two opaque colors (range `1.0..=21.0`).
pub fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Radius of the circular white thumb inside a pill toggle `track`.
pub fn toggle_thumb_radius(track: Rect) -> f32 {
    let track = sanitize_rect(track);
    let h = track.height();
    let pad = (h * 0.12).max(1.5).min(h * 0.5);
    (h * 0.5 - pad).max(0.0)
}

/// Center of the toggle thumb for an arbitrary animation progress `t` in `0.0..=1.0`.
pub fn toggle_thumb_center_lerp(track: Rect, t: f32) -> Pos2 {
    let track = sanitize_rect(track);
    let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
    let h = track.height();
    let pad = (h * 0.12).max(1.5).min(h * 0.5);
    let r = (h * 0.5 - pad).max(0.0);
    let left_x = (track.left() + pad + r).min(track.right());
    let right_x = (track.right() - pad - r).max(left_x);
    let x = left_x + (right_x - left_x) * t;
    pos2(x, track.center().y)
}

/// Center of the circular thumb inside a pill toggle `track` for `on` / `off`.
pub fn toggle_thumb_center(track: Rect, on: bool) -> Pos2 {
    toggle_thumb_center_lerp(track, if on { 1.0 } else { 0.0 })
}

/// Compute a toggle pill track rect aligned to the right edge of `container`.
pub fn toggle_track_rect(container: Rect, scale: f32) -> Rect {
    let container = sanitize_rect(container);
    let s = sanitize_scale(scale);
    let h = (26.0 * s).min(container.height());
    let w = (48.0 * s).min(container.width());
    let min_x = (container.right() - w).max(container.left());
    let min_y = container.center().y - h * 0.5;
    safe_rect(pos2(min_x, min_y), vec2(w, h))
}

/// Normalized slider fill fraction in `0.0..=1.0`, optionally snapped to `steps` ticks.
///
/// When `steps` is `Some(n)` with `n >= 2`, the range `[min, max]` is divided into
/// `n - 1` equal intervals and the fraction snaps to the nearest tick.
pub fn slider_fill_fraction(value: f32, min: f32, max: f32, steps: Option<u32>) -> f32 {
    if !value.is_finite() || !min.is_finite() || !max.is_finite() || max <= min {
        return 0.0;
    }
    let raw = ((value - min) / (max - min)).clamp(0.0, 1.0);
    match steps {
        Some(n) if n >= 2 => {
            let intervals = (n - 1) as f32;
            ((raw * intervals).round() / intervals).clamp(0.0, 1.0)
        }
        _ => raw,
    }
}

/// Snap a slider value onto one of `steps` evenly spaced ticks within `[min, max]`.
pub fn snap_slider_value(value: f32, min: f32, max: f32, steps: u32) -> f32 {
    if !min.is_finite() || !max.is_finite() {
        return 0.0;
    }
    if max <= min {
        return min;
    }
    let f = slider_fill_fraction(value, min, max, (steps >= 2).then_some(steps));
    min + (max - min) * f
}

/// X coordinate of tick `tick_index` (in `0..steps`) along `track`.
pub fn slider_tick_x(track: Rect, tick_index: u32, steps: u32) -> f32 {
    let track = sanitize_rect(track);
    if steps < 2 {
        return track.left();
    }
    let clamped = tick_index.min(steps - 1);
    let frac = clamped as f32 / (steps - 1) as f32;
    track.left() + track.width() * frac
}

/// Active white underline bar geometry for a segmented tab rect.
pub fn tab_underline_rect(tab_rect: Rect, scale: f32) -> Rect {
    let tab_rect = sanitize_rect(tab_rect);
    let s = sanitize_scale(scale);
    let bar_h = (3.0 * s).min(tab_rect.height());
    let inset_x = (8.0 * s).min(tab_rect.width() * 0.25);
    let left = tab_rect.left() + inset_x;
    let right = (tab_rect.right() - inset_x).max(left);
    let bottom = tab_rect.bottom();
    let top = (bottom - bar_h).max(tab_rect.top());
    Rect::from_min_max(pos2(left, top), pos2(right, bottom.max(top)))
}

/// Supported gamepad prompt glyphs for the SteamOS 48px bottom footer bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GamepadGlyph {
    A,
    B,
    X,
    Y,
    Lb,
    Rb,
    Lt,
    Rt,
    Steam,
    Qam,
}

impl GamepadGlyph {
    pub const ALL: [Self; 10] = [
        Self::A,
        Self::B,
        Self::X,
        Self::Y,
        Self::Lb,
        Self::Rb,
        Self::Lt,
        Self::Rt,
        Self::Steam,
        Self::Qam,
    ];
}

/// Visual specification for a gamepad prompt badge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlyphStyle {
    pub bg: Color32,
    pub fg: Color32,
    pub text: &'static str,
    pub round: bool,
}

/// Exact SteamOS color and shape specification for each gamepad glyph.
pub fn glyph_palette(glyph: GamepadGlyph) -> GlyphStyle {
    match glyph {
        GamepadGlyph::A => GlyphStyle { bg: GLYPH_A, fg: BG_DEEP, text: "A", round: true },
        GamepadGlyph::B => GlyphStyle { bg: GLYPH_B, fg: FOCUS_FILL, text: "B", round: true },
        GamepadGlyph::X => GlyphStyle { bg: GLYPH_X, fg: BG_DEEP, text: "X", round: true },
        GamepadGlyph::Y => GlyphStyle { bg: GLYPH_Y, fg: BG_DEEP, text: "Y", round: true },
        GamepadGlyph::Lb => GlyphStyle { bg: GLYPH_SHOULDER_BG, fg: TEXT_PRIMARY, text: "LB", round: false },
        GamepadGlyph::Rb => GlyphStyle { bg: GLYPH_SHOULDER_BG, fg: TEXT_PRIMARY, text: "RB", round: false },
        GamepadGlyph::Lt => GlyphStyle { bg: GLYPH_SHOULDER_BG, fg: TEXT_PRIMARY, text: "LT", round: false },
        GamepadGlyph::Rt => GlyphStyle { bg: GLYPH_SHOULDER_BG, fg: TEXT_PRIMARY, text: "RT", round: false },
        GamepadGlyph::Steam => GlyphStyle { bg: GLYPH_SYSTEM_BG, fg: FOCUS_FILL, text: "STEAM", round: false },
        GamepadGlyph::Qam => GlyphStyle { bg: GLYPH_SYSTEM_BG, fg: FOCUS_FILL, text: "•••", round: false },
    }
}

// ---------- 1. steam_focus_button ----------

/// Shape variant for [`steam_focus_button`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonShape {
    /// Pill / capsule button (e.g. Play, dialog actions, primary CTAs).
    Capsule,
    /// Full-width list or menu row button.
    Row,
}

/// Configuration for [`steam_focus_button`].
#[derive(Clone, Copy, Debug)]
pub struct FocusButtonProps<'a> {
    pub label: &'a str,
    pub subtitle: Option<&'a str>,
    pub trailing: Option<&'a str>,
    pub shape: ButtonShape,
    pub focused: bool,
    pub enabled: bool,
    pub accent_play: bool,
}

impl<'a> FocusButtonProps<'a> {
    pub const fn row(label: &'a str, focused: bool) -> Self {
        Self {
            label,
            subtitle: None,
            trailing: None,
            shape: ButtonShape::Row,
            focused,
            enabled: true,
            accent_play: false,
        }
    }

    pub const fn capsule(label: &'a str, focused: bool) -> Self {
        Self {
            label,
            subtitle: None,
            trailing: None,
            shape: ButtonShape::Capsule,
            focused,
            enabled: true,
            accent_play: false,
        }
    }
}

/// Paint a SteamOS capsule or row button with high-contrast `#ffffff` focus fill,
/// `#0e141b` focus text, subtle outer focus glow, and `#23262e` unfocused surface.
pub fn steam_focus_button(
    p: &Painter,
    rect: Rect,
    props: FocusButtonProps<'_>,
    scale: f32,
) -> Rect {
    let rect = sanitize_rect(rect);
    let s = sanitize_scale(scale);
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return rect;
    }

    let r = match props.shape {
        ButtonShape::Capsule => rect.height() * 0.5,
        ButtonShape::Row => (6.0 * s).min(rect.height() * 0.5),
    };
    let cr = corner_radius(r);

    let (bg, fg, sub_fg) = if !props.enabled {
        (DISABLED_SURFACE, DISABLED_TEXT, DISABLED_TEXT)
    } else if props.focused {
        (FOCUS_FILL, FOCUS_TEXT, FOCUS_SUBTITLE)
    } else if props.accent_play {
        (PLAY_GREEN, FOCUS_TEXT, FOCUS_TEXT)
    } else {
        (SURFACE_ELEVATED, TEXT_PRIMARY, TEXT_SECONDARY)
    };

    if props.focused && props.enabled {
        let glow = Shadow {
            offset: [0, 0],
            blur: (16.0 * s).clamp(0.0, 255.0).round() as u8,
            spread: (2.0 * s).clamp(0.0, 255.0).round() as u8,
            color: Color32::from_white_alpha(64),
        };
        p.add(glow.as_shape(rect, cr));
    }

    p.rect_filled(rect, cr, bg);

    if !props.focused {
        let border = if props.enabled {
            Color32::from_white_alpha(18)
        } else {
            Color32::from_white_alpha(10)
        };
        p.rect_stroke(rect, cr, Stroke::new(s.max(1.0), border), StrokeKind::Inside);
    }

    let pad_x = (16.0 * s).min(rect.width() * 0.25);
    let inner_w = (rect.width() - pad_x * 2.0).max(0.0);
    let label_font = w::font_bold(17.0 * s);

    if props.shape == ButtonShape::Capsule && props.subtitle.is_none() && props.trailing.is_none() {
        paint::line(p, rect.center(), Align2::CENTER_CENTER, props.label, label_font, fg, inner_w);
    } else {
        let mut reserved_right = 0.0;
        if let Some(trailing) = props.trailing {
            let trail_font = w::font_semibold(15.0 * s);
            let trail_max_w = (inner_w * 0.42).max(1.0);
            let drawn = paint::line(
                p,
                pos2(rect.right() - pad_x, rect.center().y),
                Align2::RIGHT_CENTER,
                trailing,
                trail_font,
                if props.focused && props.enabled { FOCUS_TEXT } else { sub_fg },
                trail_max_w,
            );
            reserved_right = drawn.width() + 12.0 * s;
        }
        let text_max_w = (inner_w - reserved_right).max(1.0);
        if let Some(sub) = props.subtitle {
            let top_y = rect.center().y - 9.0 * s;
            let bot_y = rect.center().y + 10.0 * s;
            paint::line(p, pos2(rect.left() + pad_x, top_y), Align2::LEFT_CENTER, props.label, label_font, fg, text_max_w);
            paint::line(
                p,
                pos2(rect.left() + pad_x, bot_y),
                Align2::LEFT_CENTER,
                sub,
                w::font(13.0 * s),
                sub_fg,
                text_max_w,
            );
        } else {
            paint::line(
                p,
                pos2(rect.left() + pad_x, rect.center().y),
                Align2::LEFT_CENTER,
                props.label,
                label_font,
                fg,
                text_max_w,
            );
        }
    }

    rect
}

// ---------- 2. steam_toggle_switch ----------

/// Paint a SteamOS pill toggle switch (`#1a9fff` ON track + white circular thumb,
/// `#3d4450` OFF track) with an outer white focus ring when focused.
pub fn steam_toggle_switch(
    p: &Painter,
    track: Rect,
    on: bool,
    focused: bool,
    enabled: bool,
    scale: f32,
) -> Rect {
    let track = sanitize_rect(track);
    let s = sanitize_scale(scale);
    if track.width() <= 0.0 || track.height() <= 0.0 {
        return track;
    }

    let cr = corner_radius(track.height() * 0.5);

    if focused && enabled {
        let ring = track.expand(2.5 * s);
        let ring_cr = corner_radius(ring.height() * 0.5);
        let glow = Shadow {
            offset: [0, 0],
            blur: (12.0 * s).clamp(0.0, 255.0).round() as u8,
            spread: (1.0 * s).clamp(0.0, 255.0).round() as u8,
            color: Color32::from_white_alpha(56),
        };
        p.add(glow.as_shape(ring, ring_cr));
        p.rect_stroke(
            ring,
            ring_cr,
            Stroke::new((2.0 * s).max(1.5), FOCUS_FILL),
            StrokeKind::Inside,
        );
    }

    let track_fill = if !enabled {
        DISABLED_SURFACE
    } else if on {
        ACCENT_BLUE
    } else {
        TOGGLE_OFF_TRACK
    };
    p.rect_filled(track, cr, track_fill);

    let thumb_center = toggle_thumb_center(track, on);
    let thumb_r = toggle_thumb_radius(track);
    let thumb_color = if enabled { FOCUS_FILL } else { DISABLED_TEXT };
    if thumb_r > 0.0 {
        p.circle_filled(thumb_center, thumb_r, thumb_color);
    }

    track
}

// ---------- 3. steam_stepped_slider ----------

/// Computed layout rects for [`steam_stepped_slider`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SliderGeometry {
    pub track: Rect,
    pub active_fill: Rect,
    pub knob_center: Pos2,
    pub knob_radius: f32,
    pub value_pill: Rect,
}

/// Configuration for [`steam_stepped_slider`].
#[derive(Clone, Copy, Debug)]
pub struct SteppedSliderProps<'a> {
    pub value: f32,
    pub min: f32,
    pub max: f32,
    pub steps: Option<u32>,
    pub value_label: &'a str,
    pub focused: bool,
    pub enabled: bool,
}

/// Pure layout computation for a SteamOS stepped slider within `rect`.
pub fn slider_geometry(rect: Rect, fraction: f32, scale: f32) -> SliderGeometry {
    let rect = sanitize_rect(rect);
    let s = sanitize_scale(scale);
    let frac = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };

    let pill_w = (72.0 * s).min(rect.width() * 0.35).max(0.0);
    let pill_h = (28.0 * s).min(rect.height()).max(0.0);
    let pill_x = (rect.right() - pill_w).max(rect.left());
    let pill_y = rect.center().y - pill_h * 0.5;
    let value_pill = safe_rect(pos2(pill_x, pill_y), vec2(pill_w, pill_h));

    let avail_w = (value_pill.left() - rect.left()).max(0.0);
    let gap = (12.0 * s).min(avail_w * 0.25);
    let knob_radius = (9.0 * s).min(rect.height() * 0.45).min((avail_w - gap).max(0.0) * 0.25);

    let track_left = (rect.left() + knob_radius).min(value_pill.left());
    let track_right = (value_pill.left() - gap - knob_radius).max(track_left);
    let track_h = (6.0 * s).min(rect.height()).max(0.0);
    let track_y = rect.center().y - track_h * 0.5;
    let track = safe_rect(pos2(track_left, track_y), vec2(track_right - track_left, track_h));

    let fill_w = (track.width() * frac).clamp(0.0, track.width());
    let active_fill = safe_rect(track.min, vec2(fill_w, track.height()));
    let knob_center = pos2(track.left() + fill_w, track.center().y);

    SliderGeometry {
        track,
        active_fill,
        knob_center,
        knob_radius,
        value_pill,
    }
}

/// Paint a SteamOS horizontal stepped slider with tick notches, `#1a9fff` active fill,
/// white knob, and a right-aligned value pill.
pub fn steam_stepped_slider(
    p: &Painter,
    rect: Rect,
    props: SteppedSliderProps<'_>,
    scale: f32,
) -> SliderGeometry {
    let s = sanitize_scale(scale);
    let frac = slider_fill_fraction(props.value, props.min, props.max, props.steps);
    let geom = slider_geometry(rect, frac, s);

    if geom.track.height() > 0.0 && geom.track.width() > 0.0 {
        let track_cr = corner_radius(geom.track.height() * 0.5);
        let bg = if props.enabled { SLIDER_TRACK_BG } else { DISABLED_SURFACE };
        p.rect_filled(geom.track, track_cr, bg);

        if geom.active_fill.width() > 0.5 {
            let fill = if props.enabled { ACCENT_BLUE } else { DISABLED_TEXT };
            p.rect_filled(geom.active_fill, track_cr, fill);
        }

        if let Some(steps) = props.steps {
            if steps >= 2 {
                let tick_h = (4.0 * s).min(geom.track.height() * 0.8);
                let tick_w = (1.5 * s).max(1.0);
                let tick_top = geom.track.bottom() + 2.0 * s;
                let max_ticks = steps.min(64);
                for i in 0..max_ticks {
                    let x = slider_tick_x(geom.track, i, max_ticks);
                    let tick_frac = i as f32 / (max_ticks - 1) as f32;
                    let tick_color = if !props.enabled {
                        DISABLED_TEXT
                    } else if tick_frac <= frac + 1e-4 {
                        ACCENT_BLUE
                    } else {
                        TEXT_SECONDARY
                    };
                    p.line_segment(
                        [pos2(x, tick_top), pos2(x, tick_top + tick_h)],
                        Stroke::new(tick_w, tick_color),
                    );
                }
            }
        }
    }

    if geom.knob_radius > 0.0 {
        if props.focused && props.enabled {
            p.circle_filled(
                geom.knob_center,
                geom.knob_radius + 4.0 * s,
                Color32::from_white_alpha(64),
            );
        }
        let knob_color = if props.enabled { FOCUS_FILL } else { DISABLED_TEXT };
        p.circle_filled(geom.knob_center, geom.knob_radius, knob_color);
    }

    if geom.value_pill.width() > 0.0 && geom.value_pill.height() > 0.0 {
        let pill_cr = corner_radius(6.0 * s);
        let (pill_bg, pill_fg) = if !props.enabled {
            (DISABLED_SURFACE, DISABLED_TEXT)
        } else if props.focused {
            (FOCUS_FILL, FOCUS_TEXT)
        } else {
            (SURFACE_ELEVATED, TEXT_PRIMARY)
        };
        p.rect_filled(geom.value_pill, pill_cr, pill_bg);
        paint::line(
            p,
            geom.value_pill.center(),
            Align2::CENTER_CENTER,
            props.value_label,
            w::font_semibold(14.0 * s),
            pill_fg,
            (geom.value_pill.width() - 8.0 * s).max(1.0),
        );
    }

    geom
}

// ---------- 4. steam_selector_row ----------

/// Computed layout rects for [`steam_selector_row`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SelectorRowGeometry {
    pub row: Rect,
    pub label_rect: Rect,
    pub value_rect: Rect,
}

/// Configuration for [`steam_selector_row`].
#[derive(Clone, Copy, Debug)]
pub struct SelectorRowProps<'a> {
    pub label: &'a str,
    pub subtitle: Option<&'a str>,
    pub current_value: &'a str,
    pub can_step_left: bool,
    pub can_step_right: bool,
    pub focused: bool,
    pub enabled: bool,
}

/// Pure layout computation for a `< current_value >` D-pad L/R cycle row.
pub fn selector_row_geometry(rect: Rect, scale: f32) -> SelectorRowGeometry {
    let row = sanitize_rect(rect);
    let s = sanitize_scale(scale);
    let pad_x = (16.0 * s).min(row.width() * 0.2);
    let inner_w = (row.width() - pad_x * 2.0).max(0.0);
    let gap = (12.0 * s).min(inner_w * 0.1);
    let value_w = (inner_w * 0.38).clamp((96.0 * s).min(inner_w), (280.0 * s).min(inner_w));
    let label_w = (inner_w - value_w - gap).max(0.0);

    let label_rect = safe_rect(pos2(row.left() + pad_x, row.top()), vec2(label_w, row.height()));
    let value_rect = safe_rect(
        pos2((row.right() - pad_x - value_w).max(label_rect.right()), row.top()),
        vec2(value_w, row.height()),
    );

    SelectorRowGeometry {
        row,
        label_rect,
        value_rect,
    }
}

/// Paint a SteamOS `< current_value >` D-pad L/R cycle row with label,
/// optional subtitle, and disabled/read-only state.
pub fn steam_selector_row(
    p: &Painter,
    rect: Rect,
    props: SelectorRowProps<'_>,
    scale: f32,
) -> SelectorRowGeometry {
    let s = sanitize_scale(scale);
    let geom = selector_row_geometry(rect, s);
    if geom.row.width() <= 0.0 || geom.row.height() <= 0.0 {
        return geom;
    }

    let cr = corner_radius((6.0 * s).min(geom.row.height() * 0.5));
    let (bg, fg, sub_fg, active_arrow, dim_arrow) = if !props.enabled {
        (DISABLED_SURFACE, DISABLED_TEXT, DISABLED_TEXT, DISABLED_TEXT, DISABLED_TEXT)
    } else if props.focused {
        (
            FOCUS_FILL,
            FOCUS_TEXT,
            FOCUS_SUBTITLE,
            FOCUS_TEXT,
            Color32::from_rgba_unmultiplied(
                SpPalette::FOCUS_INK.r(),
                SpPalette::FOCUS_INK.g(),
                SpPalette::FOCUS_INK.b(),
                80,
            ),
        )
    } else {
        (
            SURFACE_ELEVATED,
            TEXT_PRIMARY,
            TEXT_SECONDARY,
            TEXT_PRIMARY,
            Color32::from_rgba_unmultiplied(
                SpPalette::GREYNEUTRAL_11.r(),
                SpPalette::GREYNEUTRAL_11.g(),
                SpPalette::GREYNEUTRAL_11.b(),
                96,
            ),
        )
    };

    if props.focused && props.enabled {
        let glow = Shadow {
            offset: [0, 0],
            blur: (16.0 * s).clamp(0.0, 255.0).round() as u8,
            spread: (2.0 * s).clamp(0.0, 255.0).round() as u8,
            color: Color32::from_white_alpha(64),
        };
        p.add(glow.as_shape(geom.row, cr));
    }

    p.rect_filled(geom.row, cr, bg);
    if !props.focused {
        p.rect_stroke(
            geom.row,
            cr,
            Stroke::new(s.max(1.0), Color32::from_white_alpha(16)),
            StrokeKind::Inside,
        );
    }

    let label_font = w::font_bold(17.0 * s);
    let label_max_w = geom.label_rect.width().max(1.0);
    if let Some(sub) = props.subtitle {
        paint::line(
            p,
            pos2(geom.label_rect.left(), geom.row.center().y - 9.0 * s),
            Align2::LEFT_CENTER,
            props.label,
            label_font,
            fg,
            label_max_w,
        );
        paint::line(
            p,
            pos2(geom.label_rect.left(), geom.row.center().y + 10.0 * s),
            Align2::LEFT_CENTER,
            sub,
            w::font(13.0 * s),
            sub_fg,
            label_max_w,
        );
    } else {
        paint::line(
            p,
            pos2(geom.label_rect.left(), geom.row.center().y),
            Align2::LEFT_CENTER,
            props.label,
            label_font,
            fg,
            label_max_w,
        );
    }

    if geom.value_rect.width() > 0.0 {
        let arrow_w = (18.0 * s).min(geom.value_rect.width() * 0.25);
        let arrow_font = w::font_bold(16.0 * s);
        let left_color = if props.enabled && props.can_step_left { active_arrow } else { dim_arrow };
        let right_color = if props.enabled && props.can_step_right { active_arrow } else { dim_arrow };

        p.text(
            pos2(geom.value_rect.left() + arrow_w * 0.5, geom.value_rect.center().y),
            Align2::CENTER_CENTER,
            "<",
            arrow_font.clone(),
            left_color,
        );
        p.text(
            pos2(geom.value_rect.right() - arrow_w * 0.5, geom.value_rect.center().y),
            Align2::CENTER_CENTER,
            ">",
            arrow_font,
            right_color,
        );

        let val_max_w = (geom.value_rect.width() - arrow_w * 2.0 - 4.0 * s).max(1.0);
        paint::line(
            p,
            geom.value_rect.center(),
            Align2::CENTER_CENTER,
            props.current_value,
            w::font_semibold(16.0 * s),
            fg,
            val_max_w,
        );
    }

    geom
}

// ---------- 5. steam_segmented_tabs ----------

/// Single tab entry for [`steam_segmented_tabs`].
#[derive(Clone, Copy, Debug)]
pub struct SegmentedTab<'a> {
    pub label: &'a str,
    pub badge_count: Option<u32>,
}

/// Pure horizontal layout dividing `strip` into `count` non-overlapping tab rects.
pub fn segmented_tab_rects(strip: Rect, count: usize, gap: f32) -> Vec<Rect> {
    let strip = sanitize_rect(strip);
    if count == 0 {
        return Vec::new();
    }
    let gap = if gap.is_finite() { gap.max(0.0) } else { 0.0 };
    let total_gap = gap * (count.saturating_sub(1)) as f32;
    let effective_gap = if total_gap > strip.width() && count > 1 {
        strip.width() / (count - 1) as f32
    } else {
        gap
    };
    let tab_w = ((strip.width() - effective_gap * (count.saturating_sub(1)) as f32) / count as f32).max(0.0);

    (0..count)
        .map(|i| {
            let x = strip.left() + i as f32 * (tab_w + effective_gap);
            safe_rect(pos2(x, strip.top()), vec2(tab_w, strip.height()))
        })
        .collect()
}

/// Paint a horizontal SteamOS segmented tab strip with an active white underline bar,
/// bold `#ffffff` active text, `#8b929a` inactive text, and optional badge count pill.
pub fn steam_segmented_tabs(
    p: &Painter,
    strip: Rect,
    tabs: &[SegmentedTab<'_>],
    active_index: usize,
    focused_index: Option<usize>,
    scale: f32,
) -> Vec<Rect> {
    let strip = sanitize_rect(strip);
    let s = sanitize_scale(scale);
    let rects = segmented_tab_rects(strip, tabs.len(), 6.0 * s);
    if rects.is_empty() || strip.height() <= 0.0 {
        return rects;
    }

    // Subtle baseline divider across the tab strip.
    p.line_segment(
        [pos2(strip.left(), strip.bottom()), pos2(strip.right(), strip.bottom())],
        Stroke::new(s.max(1.0), Color32::from_white_alpha(20)),
    );

    for (idx, (tab, &tab_rect)) in tabs.iter().zip(rects.iter()).enumerate() {
        let is_active = idx == active_index;
        let is_focused = focused_index == Some(idx);

        if is_focused {
            let cr = corner_radius(6.0 * s);
            p.rect_filled(tab_rect, cr, Color32::from_white_alpha(22));
            p.rect_stroke(
                tab_rect,
                cr,
                Stroke::new((1.5 * s).max(1.0), Color32::from_white_alpha(160)),
                StrokeKind::Inside,
            );
        }

        let font = if is_active {
            w::font_bold(16.0 * s)
        } else {
            w::font_semibold(16.0 * s)
        };
        let text_color = if is_active || is_focused { FOCUS_FILL } else { TEXT_SECONDARY };

        let badge_text = tab.badge_count.map(|n| {
            if n > 999 {
                "999+".to_string()
            } else {
                n.to_string()
            }
        });
        let badge_font = w::font_bold(12.0 * s);
        let badge_h = (20.0 * s).min(tab_rect.height() * 0.7);
        let badge_w = badge_text.as_deref().map_or(0.0, |txt| {
            (paint::text_width(p, txt, badge_font.clone()) + 12.0 * s).max(badge_h)
        });
        let badge_gap = if badge_text.is_some() { 8.0 * s } else { 0.0 };

        let pad_x = (10.0 * s).min(tab_rect.width() * 0.2);
        let max_label_w = (tab_rect.width() - pad_x * 2.0 - badge_w - badge_gap).max(1.0);
        let raw_label_w = paint::text_width(p, tab.label, font.clone()).min(max_label_w);
        let group_w = raw_label_w + badge_gap + badge_w;
        let start_x = tab_rect.center().x - group_w * 0.5;
        let center_y = tab_rect.center().y - 1.5 * s;

        paint::line(
            p,
            pos2(start_x, center_y),
            Align2::LEFT_CENTER,
            tab.label,
            font,
            text_color,
            max_label_w,
        );

        if let Some(txt) = badge_text.as_deref() {
            let pill = safe_rect(
                pos2(start_x + raw_label_w + badge_gap, center_y - badge_h * 0.5),
                vec2(badge_w, badge_h),
            );
            let (pill_bg, pill_fg) = if is_active {
                (ACCENT_BLUE, FOCUS_TEXT)
            } else {
                (SURFACE_ELEVATED, TEXT_SECONDARY)
            };
            p.rect_filled(pill, corner_radius(pill.height() * 0.5), pill_bg);
            p.text(pill.center(), Align2::CENTER_CENTER, txt, badge_font, pill_fg);
        }

        if is_active {
            let underline = tab_underline_rect(tab_rect, s);
            p.rect_filled(underline, corner_radius(underline.height() * 0.5), FOCUS_FILL);
        }
    }

    rects
}

// ---------- 6. steam_button_glyph ----------

/// Computed layout rects for [`steam_button_glyph`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphPromptGeometry {
    pub badge: Rect,
    pub total: Rect,
}

/// Pure layout computation for a gamepad prompt badge + label pair inside the 48px footer bar.
pub fn button_glyph_geometry(
    left_center: Pos2,
    glyph: GamepadGlyph,
    label_width: f32,
    scale: f32,
) -> GlyphPromptGeometry {
    let s = sanitize_scale(scale);
    let style = glyph_palette(glyph);
    let badge_h = 24.0 * s;
    let badge_w = if style.round {
        badge_h
    } else {
        let approx_chars = style.text.chars().count() as f32;
        (approx_chars * 9.5 * s + 12.0 * s).max(badge_h * 1.35)
    };
    let badge = safe_rect(
        pos2(left_center.x, left_center.y - badge_h * 0.5),
        vec2(badge_w, badge_h),
    );
    let label_w = if label_width.is_finite() { label_width.max(0.0) } else { 0.0 };
    let gap = if label_w > 0.0 { 8.0 * s } else { 0.0 };
    let total = safe_rect(badge.min, vec2(badge.width() + gap + label_w, badge.height()));
    GlyphPromptGeometry { badge, total }
}

/// Paint a crisp SteamOS circular/pill gamepad prompt badge (`A`/`B`/`X`/`Y`/`LB`/`RB`/`LT`/`RT`/`STEAM`/`QAM`)
/// paired with its action label for the 48px bottom footer bar.
pub fn steam_button_glyph(
    p: &Painter,
    left_center: Pos2,
    glyph: GamepadGlyph,
    label: &str,
    scale: f32,
) -> GlyphPromptGeometry {
    let s = sanitize_scale(scale);
    let style = glyph_palette(glyph);
    let label_font = w::font_semibold(15.0 * s);
    let label_w = if label.is_empty() {
        0.0
    } else {
        paint::text_width(p, label, label_font.clone())
    };
    let geom = button_glyph_geometry(left_center, glyph, label_w, s);

    let glyph_font = w::font_bold(if style.round { 14.0 * s } else { 12.0 * s });
    if style.round {
        let r = geom.badge.height() * 0.5;
        p.circle_filled(geom.badge.center(), r, style.bg);
    } else {
        let cr = corner_radius(6.0 * s);
        p.rect_filled(geom.badge, cr, style.bg);
        p.rect_stroke(
            geom.badge,
            cr,
            Stroke::new(s.max(1.0), Color32::from_white_alpha(48)),
            StrokeKind::Inside,
        );
    }
    p.text(geom.badge.center(), Align2::CENTER_CENTER, style.text, glyph_font, style.fg);

    if !label.is_empty() {
        p.text(
            pos2(geom.badge.right() + 8.0 * s, geom.badge.center().y),
            Align2::LEFT_CENTER,
            label,
            label_font,
            TEXT_PRIMARY,
        );
    }

    geom
}

// ---------- 7. Verbatim sp.css slider, toggle pill & settings row painters (Contract B2) ----------

/// Verbatim `sp.css` slider track height at `1.0x` scale (`6px`).
pub const SP_SLIDER_TRACK_HEIGHT: f32 = 6.0;
/// Verbatim `sp.css` slider track corner radius at `1.0x` scale (`3px`).
pub const SP_SLIDER_TRACK_RADIUS: f32 = 3.0;
/// Verbatim `sp.css` focused vertical-line slider handle width at `1.0x` scale (`11px`).
pub const SP_SLIDER_FOCUSED_HANDLE_WIDTH: f32 = 11.0;
/// Verbatim `sp.css` focused vertical-line slider handle height at `1.0x` scale (`28px`).
pub const SP_SLIDER_FOCUSED_HANDLE_HEIGHT: f32 = 28.0;

/// Pure geometry computed for [`paint_sp_slider_track`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SpSliderTrackGeometry {
    pub track: Rect,
    pub active_fill: Rect,
    pub handle: Rect,
    pub track_radius: f32,
}

/// Compute verbatim `sp.css` `6px` slider track (`3px` radius) and `11x28px`
/// focused vertical-line handle geometry inside `rect`.
pub(crate) fn compute_sp_slider_track_geometry(
    rect: Rect,
    fraction: f32,
    focused: bool,
    scale: f32,
) -> SpSliderTrackGeometry {
    let rect = sanitize_rect(rect);
    let s = sanitize_scale(scale);
    let frac = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };

    let handle_w = if focused {
        (SP_SLIDER_FOCUSED_HANDLE_WIDTH * s).min(rect.width())
    } else {
        (16.0 * s).min(rect.width())
    };
    let handle_h = if focused {
        (SP_SLIDER_FOCUSED_HANDLE_HEIGHT * s).min(rect.height().max(SP_SLIDER_TRACK_HEIGHT * s))
    } else {
        handle_w.min(rect.height().max(SP_SLIDER_TRACK_HEIGHT * s))
    };

    let inset_x = (handle_w * 0.5).min(rect.width() * 0.5);
    let track_left = rect.left() + inset_x;
    let track_right = (rect.right() - inset_x).max(track_left);
    let track_h = (SP_SLIDER_TRACK_HEIGHT * s).min(rect.height()).max(0.0);
    let track_y = rect.center().y - track_h * 0.5;
    let track = safe_rect(pos2(track_left, track_y), vec2(track_right - track_left, track_h));

    let fill_w = (track.width() * frac).clamp(0.0, track.width());
    let active_fill = safe_rect(track.min, vec2(fill_w, track.height()));

    let handle_cx = track.left() + fill_w;
    let handle = safe_rect(
        pos2(handle_cx - handle_w * 0.5, track.center().y - handle_h * 0.5),
        vec2(handle_w, handle_h),
    );
    let track_radius = (SP_SLIDER_TRACK_RADIUS * s).min(track_h * 0.5);

    SpSliderTrackGeometry {
        track,
        active_fill,
        handle,
        track_radius,
    }
}

/// Paint a verbatim `sp.css` `6px` `SliderTrack` (`3px` radius, `rgba(255,255,255,0.15)`
/// unfilled, `#1A9FFF` active left fill, and `11x28px` `#99D4FF` focused vertical-line handle).
pub(crate) fn paint_sp_slider_track(
    painter: &egui::Painter,
    rect: egui::Rect,
    fraction: f32,
    focused: bool,
    scale: f32,
) {
    let rect = sanitize_rect(rect);
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let s = sanitize_scale(scale);
    let geom = compute_sp_slider_track_geometry(rect, fraction, focused, s);
    let track_cr = corner_radius(geom.track_radius);

    if geom.track.width() > 0.0 && geom.track.height() > 0.0 {
        painter.rect_filled(geom.track, track_cr, SpPalette::SLIDER_TRACK_UNFILLED);
        if geom.active_fill.width() > 0.5 {
            painter.rect_filled(geom.active_fill, track_cr, SpPalette::BLUE_8);
        }
    }

    if geom.handle.width() > 0.0 && geom.handle.height() > 0.0 {
        if focused {
            let handle_cr = corner_radius(SP_SLIDER_TRACK_RADIUS * s);
            painter.rect_filled(geom.handle, handle_cr, SpPalette::SLIDER_HANDLE_FOCUSED);
            painter.rect_stroke(
                geom.handle,
                handle_cr,
                Stroke::new((1.0 * s).max(1.0), SpPalette::FOCUS_BG),
                StrokeKind::Inside,
            );
        } else {
            let r = (geom.handle.width().min(geom.handle.height()) * 0.5).max(0.0);
            if r > 0.0 {
                painter.circle_filled(geom.handle.center(), r, SpPalette::FOCUS_BG);
                painter.circle_stroke(
                    geom.handle.center(),
                    r,
                    Stroke::new((1.0 * s).max(1.0), SpPalette::GREYNEUTRAL_2),
                );
            }
        }
    }
}

/// Paint a verbatim `sp.css` toggle pill switch centered inside `rect`.
pub(crate) fn paint_sp_toggle_pill(
    painter: &egui::Painter,
    rect: egui::Rect,
    enabled: bool,
    focused: bool,
    scale: f32,
) {
    let rect = sanitize_rect(rect);
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let s = sanitize_scale(scale);
    let track_w = (48.0 * s).min(rect.width());
    let track_h = (26.0 * s).min(rect.height());
    let track = safe_rect(
        pos2(rect.center().x - track_w * 0.5, rect.center().y - track_h * 0.5),
        vec2(track_w, track_h),
    );
    if track.width() <= 0.0 || track.height() <= 0.0 {
        return;
    }

    let cr = corner_radius(track.height() * 0.5);
    let track_fill = if enabled {
        SpPalette::BLUE_8
    } else if focused {
        SpPalette::SETTINGS_FOCUS_END
    } else {
        SpPalette::GREYNEUTRAL_8
    };
    painter.rect_filled(track, cr, track_fill);

    if focused {
        let ring = track.expand(2.0 * s);
        painter.rect_stroke(
            ring,
            corner_radius(ring.height() * 0.5),
            Stroke::new((1.5 * s).max(1.0), SpPalette::FOCUS_BG),
            StrokeKind::Inside,
        );
    }

    let thumb_center = toggle_thumb_center(track, enabled);
    let thumb_r = toggle_thumb_radius(track);
    if thumb_r > 0.0 {
        painter.circle_filled(thumb_center, thumb_r, SpPalette::FOCUS_BG);
    }
}

/// Paint a verbatim `sp.css` settings row background (`ItemFocusAnim-darkGreySettings`:
/// `#23262E -> #383A41`, primary focus inversion `#FFFFFF`/`#0E141B`, `>= 44px` hit target).
pub(crate) fn paint_sp_settings_row_bg(
    painter: &egui::Painter,
    rect: egui::Rect,
    focused: bool,
    scale: f32,
) {
    let rect = sanitize_rect(rect);
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let s = sanitize_scale(scale);
    let cr = corner_radius(4.0 * s);
    if focused {
        painter.rect_filled(rect, cr, SpPalette::FOCUS_BG);
        painter.rect_stroke(
            rect,
            cr,
            Stroke::new((1.5 * s).max(1.0), SpPalette::BLUE_8),
            StrokeKind::Inside,
        );
    } else {
        painter.rect_filled(rect, cr, SpPalette::GREYNEUTRAL_6);
        painter.rect_stroke(
            rect,
            cr,
            Stroke::new((1.0 * s).max(1.0), SpPalette::SETTINGS_FOCUS_END),
            StrokeKind::Inside,
        );
    }
}

// ---------- Unit tests ----------

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_non_negative(rect: Rect, name: &str) {
        assert!(rect.width() >= 0.0, "{name} width was negative: {}", rect.width());
        assert!(rect.height() >= 0.0, "{name} height was negative: {}", rect.height());
        assert!(rect.min.x.is_finite() && rect.min.y.is_finite(), "{name} min not finite");
        assert!(rect.max.x.is_finite() && rect.max.y.is_finite(), "{name} max not finite");
    }

    #[test]
    fn focus_contrast_meets_wcag_aaa() {
        let ratio = contrast_ratio(FOCUS_TEXT, FOCUS_FILL);
        assert!(
            ratio >= 7.0,
            "FOCUS_TEXT (#0e141b) on FOCUS_FILL (#ffffff) must meet WCAG AAA (>= 7.0), got {ratio:.2}"
        );
        // Exact sRGB contrast for #0e141b on #ffffff is ~18.5:1.
        assert!(ratio > 18.0 && ratio < 19.0, "unexpected contrast ratio {ratio:.2}");
    }

    #[test]
    fn exact_steamos_palette_values() {
        assert_eq!(BG_DEEP, SpPalette::GREYNEUTRAL_2);
        assert_eq!(SURFACE_BASE, SpPalette::GREYNEUTRAL_3);
        assert_ne!(SURFACE_BASE, SpPalette::DESKTOP_NAVY_SENTINEL);
        assert_eq!(SURFACE_ELEVATED, SpPalette::GREYNEUTRAL_6);
        assert_eq!(FOCUS_FILL, SpPalette::FOCUS_BG);
        assert_eq!(FOCUS_TEXT, SpPalette::FOCUS_INK);
        assert_eq!(ACCENT_BLUE, SpPalette::BLUE_8);
        assert_eq!(TEXT_PRIMARY, SpPalette::GREYNEUTRAL_12);
        assert_eq!(TEXT_SECONDARY, SpPalette::GREYNEUTRAL_11);
        assert_eq!(PLAY_GREEN, SpPalette::PLAY_GREEN);
        assert_eq!(GLYPH_A, SpPalette::PLAY_GREEN);
        assert_eq!(GLYPH_B, SpPalette::DANGER);
        assert_eq!(GLYPH_X, SpPalette::BLUE_8);
        assert_eq!(GLYPH_Y, SpPalette::AMBER);
    }

    #[test]
    fn sp_slider_track_6px_and_focused_11x28_handle_geometry_and_nan_resilience() {
        let host = Rect::from_min_size(pos2(20.0, 40.0), vec2(240.0, 44.0));
        let focused = compute_sp_slider_track_geometry(host, 0.5, true, 1.0);
        assert!((focused.track.height() - 6.0).abs() < 1e-4, "track must be 6px at 1.0x");
        assert!((focused.track_radius - 3.0).abs() < 1e-4, "track radius must be 3px at 1.0x");
        assert!((focused.handle.width() - 11.0).abs() < 1e-4, "focused handle width must be 11px");
        assert!((focused.handle.height() - 28.0).abs() < 1e-4, "focused handle height must be 28px");
        assert!(
            (focused.active_fill.width() - focused.track.width() * 0.5).abs() < 1e-4,
            "active left track must match 50% fraction"
        );

        let scaled = compute_sp_slider_track_geometry(
            Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 66.0)),
            1.0,
            true,
            1.5,
        );
        assert!((scaled.track.height() - 9.0).abs() < 1e-4);
        assert!((scaled.handle.width() - 16.5).abs() < 1e-4);
        assert!((scaled.handle.height() - 42.0).abs() < 1e-4);

        // NaN / Inf / degenerate inputs must never panic or produce non-finite geometry.
        for (rect, frac, scale) in [
            (host, f32::NAN, 1.0),
            (host, f32::INFINITY, f32::NAN),
            (Rect::from_min_max(pos2(f32::NAN, 0.0), pos2(10.0, f32::INFINITY)), -5.0, -1.0),
            (Rect::NOTHING, 0.5, 0.0),
        ] {
            let g = compute_sp_slider_track_geometry(rect, frac, true, scale);
            assert_non_negative(g.track, "nan sp slider track");
            assert_non_negative(g.active_fill, "nan sp slider active_fill");
            assert_non_negative(g.handle, "nan sp slider handle");
            assert!(g.track_radius.is_finite() && g.track_radius >= 0.0);
        }

        // Headless egui 0.37 painter smoke test for all three Contract B2 primitives.
        let ctx = egui::Context::default();
        let out = ctx.run_ui(Default::default(), |ui| {
            let painter = ui.painter();
            paint_sp_settings_row_bg(painter, host, false, 1.0);
            paint_sp_settings_row_bg(painter, host, true, 1.0);
            paint_sp_slider_track(painter, host, 0.65, true, 1.0);
            paint_sp_slider_track(painter, host, f32::NAN, false, f32::NAN);
            paint_sp_toggle_pill(painter, host, true, true, 1.0);
            paint_sp_toggle_pill(painter, host, false, false, 1.0);
        });
        assert!(!out.shapes.is_empty(), "Contract B2 painters should emit shapes");
    }

    #[test]
    fn calibrated_surfaces_meet_wcag_and_hit_target_floors() {
        assert!(contrast_ratio(TEXT_PRIMARY, SURFACE_BASE) >= 4.5);
        assert!(contrast_ratio(TEXT_PRIMARY, SURFACE_ELEVATED) >= 4.5);
        assert!(contrast_ratio(TEXT_SECONDARY, SURFACE_BASE) >= 4.5);
        assert!(contrast_ratio(TEXT_SECONDARY, SURFACE_ELEVATED) >= 4.5);
        assert!(contrast_ratio(ACCENT_BLUE, SURFACE_BASE) >= 3.0);
        assert!(contrast_ratio(ACCENT_BLUE, SURFACE_ELEVATED) >= 3.0);
        assert!(contrast_ratio(PLAY_GREEN, SURFACE_ELEVATED) >= 3.0);

        assert!(FOOTER_HEIGHT_BASE >= 44.0);
        assert!(MIN_INTERACTIVE_HEIGHT >= 44.0);
        assert!(min_interactive_height(48.0, 0.67) >= 44.0);
        assert!(min_interactive_height(36.0, 0.67) >= 44.0);
        assert!(min_interactive_height(56.0, 1.0) >= 56.0);
    }

    #[test]
    fn glyph_palette_covers_all_buttons() {
        assert_eq!(glyph_palette(GamepadGlyph::A).bg, GLYPH_A);
        assert!(glyph_palette(GamepadGlyph::A).round);
        assert_eq!(glyph_palette(GamepadGlyph::B).bg, GLYPH_B);
        assert!(glyph_palette(GamepadGlyph::B).round);
        assert_eq!(glyph_palette(GamepadGlyph::X).bg, GLYPH_X);
        assert!(glyph_palette(GamepadGlyph::X).round);
        assert_eq!(glyph_palette(GamepadGlyph::Y).bg, GLYPH_Y);
        assert!(glyph_palette(GamepadGlyph::Y).round);
        for g in [
            GamepadGlyph::Lb,
            GamepadGlyph::Rb,
            GamepadGlyph::Lt,
            GamepadGlyph::Rt,
            GamepadGlyph::Steam,
            GamepadGlyph::Qam,
        ] {
            let style = glyph_palette(g);
            assert!(!style.round, "{g:?} should be pill-shaped");
            assert!(!style.text.is_empty());
        }
    }

    #[test]
    fn slider_tick_snapping_and_clamping() {
        // Continuous mode.
        assert!((slider_fill_fraction(50.0, 0.0, 100.0, None) - 0.5).abs() < 1e-6);
        assert_eq!(slider_fill_fraction(-10.0, 0.0, 100.0, None), 0.0);
        assert_eq!(slider_fill_fraction(150.0, 0.0, 100.0, None), 1.0);

        // Stepped mode: 5 ticks => 0.0, 0.25, 0.5, 0.75, 1.0.
        assert!((slider_fill_fraction(12.0, 0.0, 100.0, Some(5)) - 0.0).abs() < 1e-6);
        assert!((slider_fill_fraction(13.0, 0.0, 100.0, Some(5)) - 0.25).abs() < 1e-6);
        assert!((slider_fill_fraction(62.0, 0.0, 100.0, Some(5)) - 0.5).abs() < 1e-6);
        assert!((slider_fill_fraction(88.0, 0.0, 100.0, Some(5)) - 1.0).abs() < 1e-6);

        // Refresh rate snapping: 40..=90 Hz in 6 steps (40, 50, 60, 70, 80, 90).
        assert!((snap_slider_value(58.0, 40.0, 90.0, 6) - 60.0).abs() < 1e-5);
        assert!((snap_slider_value(44.0, 40.0, 90.0, 6) - 40.0).abs() < 1e-5);
        assert!((snap_slider_value(87.0, 40.0, 90.0, 6) - 90.0).abs() < 1e-5);

        // Degenerate inputs never produce NaN or out-of-range fractions.
        assert_eq!(slider_fill_fraction(f32::NAN, 0.0, 100.0, Some(5)), 0.0);
        assert_eq!(slider_fill_fraction(50.0, 100.0, 100.0, Some(5)), 0.0);
        assert_eq!(slider_fill_fraction(50.0, 100.0, 0.0, Some(5)), 0.0);
    }

    #[test]
    fn geometry_at_800p_100pct_and_1080p_150pct() {
        let profiles = [
            ("800p@100%", vec2(1280.0, 800.0), 1.0_f32),
            ("1080p@150%", vec2(1920.0, 1080.0), 1.5_f32),
        ];

        for (label, viewport, scale) in profiles {
            let row_w = viewport.x * 0.65;
            let row = Rect::from_min_size(pos2(48.0 * scale, 120.0 * scale), vec2(row_w, 56.0 * scale));

            // Toggle geometry.
            let track = toggle_track_rect(row, scale);
            assert_non_negative(track, &format!("{label} toggle track"));
            let off_c = toggle_thumb_center(track, false);
            let on_c = toggle_thumb_center(track, true);
            let thumb_r = toggle_thumb_radius(track);
            assert!(off_c.x < on_c.x, "{label}: ON thumb must be right of OFF thumb");
            assert!(off_c.x - thumb_r >= track.left() - 1e-4);
            assert!(on_c.x + thumb_r <= track.right() + 1e-4);
            assert!((off_c.y - track.center().y).abs() < 1e-4);

            // Stepped slider geometry.
            let frac = slider_fill_fraction(70.0, 40.0, 90.0, Some(6));
            let sgeom = slider_geometry(row, frac, scale);
            assert_non_negative(sgeom.track, &format!("{label} slider track"));
            assert_non_negative(sgeom.active_fill, &format!("{label} slider active_fill"));
            assert_non_negative(sgeom.value_pill, &format!("{label} slider value_pill"));
            assert!(sgeom.track.right() <= sgeom.value_pill.left() + 1e-4);
            assert!(sgeom.knob_center.x >= sgeom.track.left() && sgeom.knob_center.x <= sgeom.track.right());

            // Selector row geometry.
            let rgeom = selector_row_geometry(row, scale);
            assert_non_negative(rgeom.row, &format!("{label} selector row"));
            assert_non_negative(rgeom.label_rect, &format!("{label} selector label"));
            assert_non_negative(rgeom.value_rect, &format!("{label} selector value"));
            assert!(rgeom.label_rect.right() <= rgeom.value_rect.left() + 1e-4);

            // Segmented tabs & underline geometry.
            let strip = Rect::from_min_size(pos2(40.0 * scale, 64.0 * scale), vec2(viewport.x - 80.0 * scale, 44.0 * scale));
            let tabs = segmented_tab_rects(strip, 5, 6.0 * scale);
            assert_eq!(tabs.len(), 5);
            for (i, &t) in tabs.iter().enumerate() {
                assert_non_negative(t, &format!("{label} tab {i}"));
                let ul = tab_underline_rect(t, scale);
                assert_non_negative(ul, &format!("{label} tab underline {i}"));
                assert!(ul.left() >= t.left() && ul.right() <= t.right());
                assert!(ul.top() >= t.top() && ul.bottom() <= t.bottom());
                if i > 0 {
                    assert!(tabs[i - 1].right() <= t.left() + 1e-4);
                }
            }

            // Footer bar gamepad glyphs (48px * scale height).
            let footer_h = FOOTER_HEIGHT_BASE * scale;
            let footer_y = viewport.y - footer_h * 0.5;
            let mut cursor_x = 24.0 * scale;
            for glyph in GamepadGlyph::ALL {
                let g = button_glyph_geometry(pos2(cursor_x, footer_y), glyph, 64.0 * scale, scale);
                assert_non_negative(g.badge, &format!("{label} glyph {glyph:?} badge"));
                assert_non_negative(g.total, &format!("{label} glyph {glyph:?} total"));
                assert!(g.badge.height() <= footer_h, "{label}: glyph exceeds footer height");
                cursor_x = g.total.right() + 16.0 * scale;
            }
        }
    }

    #[test]
    fn zero_negative_rects_on_degenerate_inputs() {
        let inverted = Rect::from_min_max(pos2(100.0, 100.0), pos2(10.0, 20.0));
        let tiny = Rect::from_min_size(pos2(0.0, 0.0), vec2(2.0, 2.0));

        for rect in [inverted, tiny, Rect::NOTHING] {
            let track = toggle_track_rect(rect, 1.5);
            assert_non_negative(track, "degenerate toggle track");
            let _ = toggle_thumb_center(track, true);
            let _ = toggle_thumb_center(track, false);

            let sg = slider_geometry(rect, 0.5, 1.5);
            assert_non_negative(sg.track, "degenerate slider track");
            assert_non_negative(sg.active_fill, "degenerate slider active_fill");
            assert_non_negative(sg.value_pill, "degenerate slider value_pill");

            let rg = selector_row_geometry(rect, 1.5);
            assert_non_negative(rg.row, "degenerate selector row");
            assert_non_negative(rg.label_rect, "degenerate selector label");
            assert_non_negative(rg.value_rect, "degenerate selector value");

            for t in segmented_tab_rects(rect, 4, 12.0) {
                assert_non_negative(t, "degenerate tab");
                assert_non_negative(tab_underline_rect(t, 1.5), "degenerate underline");
            }
        }
    }

    #[test]
    fn widgets_hit_target_floor_and_nan_scale_resilience() {
        let base_row = Rect::from_min_size(pos2(16.0, 24.0), vec2(400.0, 32.0));
        for scale in [0.67_f32, 1.0, 1.5, 0.0, -2.0, f32::NAN, f32::INFINITY] {
            assert!(min_interactive_height(32.0, scale) >= MIN_INTERACTIVE_HEIGHT);
            assert!(min_interactive_height(f32::NAN, scale) >= MIN_INTERACTIVE_HEIGHT);
            assert!(segmented_tab_strip_height(scale) >= MIN_INTERACTIVE_HEIGHT);

            let hit = interactive_hit_rect(base_row, scale);
            assert_non_negative(hit, "interactive_hit_rect");
            assert!(hit.height() >= MIN_INTERACTIVE_HEIGHT);

            let track = toggle_track_rect(hit, scale);
            assert_non_negative(track, "toggle_track_rect");
            let sg = slider_geometry(hit, f32::NAN, scale);
            assert_non_negative(sg.track, "nan slider track");
            assert_non_negative(sg.value_pill, "nan slider pill");
            let rg = selector_row_geometry(hit, scale);
            assert_non_negative(rg.row, "nan selector row");
            let gg = button_glyph_geometry(pos2(f32::NAN, f32::INFINITY), GamepadGlyph::A, f32::NAN, scale);
            assert_non_negative(gg.badge, "nan glyph badge");
            assert_non_negative(gg.total, "nan glyph total");
        }
    }
}
