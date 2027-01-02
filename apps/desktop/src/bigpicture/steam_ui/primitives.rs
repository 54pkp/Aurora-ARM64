//! Custom `egui::Painter` SteamOS Game Mode widget primitives (`sp.css` empirical 1:1 spec).
//!
//! M1+M2+M3-active primitives (every item has a verified live caller):
//! - Geometry & sanitization helpers ([`sanitize_scale`], [`rect_is_finite`], [`corner_radius`])
//! - Verbatim `mod 52733` slim slider ([`SpSliderGeometry`], [`compute_sp_slider_geometry`],
//!   [`paint_sp_slider_track`]): `6px` track (`3px` radius) + `24x24px` white circular handle
//!   + `3px` focus halo + optional discrete notches
//! - Verbatim `mod 2053` compact pill toggle ([`toggle_track_rect`], [`sp_toggle`]):
//!   `38x22px` track, `22px` white circular thumb, `16px` travel (`0ms` snap under reduced motion)
//! - Verbatim `mod 18402` 4-stage `.FocusRing` ([`sp_focus_frame`])
//! - Horizontal center-peaked gradient hairline ([`sp_gradient_divider`])
//! - Temporary M1 legacy settings row background ([`paint_sp_legacy_row_bg`])
//! - Verbatim `mod 20566` / `mod 39287` capsule card ([`SpCapsuleStyle`], [`sp_capsule_card_rect`],
//!   [`sp_capsule_card`]): `1.04x` focus zoom, zero overlaid text inside capsule
//! - Verbatim `mod 62645` centered tab strip ([`SpTabItem`], [`sp_tab_bar`]) flanked by vector `[LB]`/`[RB]`
//! - Verbatim `mod 18831` slide-over drawer shell ([`sp_slide_drawer`]) & vertical scroll fades ([`sp_scroll_fades`])
//! - Verbatim `mod 19390` / `mod 44658` / `mod 96821` / `mod 2053` / `mod 6276` M3 gradients, buttons,
//!   flat `Field.Classic` rows, modal shell, warning callout, and dropdown overlay
//!   ([`sp_radial_backdrop`], [`sp_horizontal_gradient`], [`sp_vertical_gradient`], [`SpButtonKind`],
//!   [`sp_button`], [`sp_section_header`], [`sp_row_action`], [`sp_row_toggle`], [`sp_row_info`],
//!   [`SpModalChrome`], [`sp_modal_shell`], [`sp_warning_callout`], [`SpDropdownOutcome`],
//!   [`sp_dropdown_overlay`])

use std::sync::Arc;

use egui::epaint::Shadow;
use egui::text::{LayoutJob, TextFormat};
use egui::{
    Align2, Color32, CornerRadius, FontId, Galley, Id, Painter, Pos2, Rect, Sense, Stroke,
    StrokeKind, Ui, Vec2, pos2, vec2,
};
use ui::{icons, widgets as w};

use super::super::focus::{Focus, Hit, Place};
use super::super::input::Press;
use super::super::paint::{self, GlyphFamily};
use super::super::steam_skin::{SpMetrics, SpMotion, SpPalette, SpTypography};
use super::super::ui_motion::{self, SteamFocusRingSample};
use super::library::gap15::CardArtProbe;
use super::glyphs::SteamGlyph;

#[inline]
fn is_high_contrast_ctx(ctx: &egui::Context) -> bool {
    ctx.data(|d| {
        d.get_temp::<bool>(egui::Id::unique("aurora_decky_live_high_contrast"))
            .unwrap_or(false)
    })
}

include!("chrome_geometry.rs");
include!("capsule_fallback_paint.rs");
#[cfg(test)]
#[path = "library_projection_paint.rs"]
mod library_projection_paint;

fn sanitize_rect(rect: Rect) -> Rect {
    let min_x = if rect.min.x.is_finite() { rect.min.x } else { 0.0 };
    let min_y = if rect.min.y.is_finite() { rect.min.y } else { 0.0 };
    let max_x = if rect.max.x.is_finite() {
        rect.max.x.max(min_x)
    } else {
        min_x
    };
    let max_y = if rect.max.y.is_finite() {
        rect.max.y.max(min_y)
    } else {
        min_y
    };
    let w = max_x - min_x;
    let h = max_y - min_y;
    if !w.is_finite() || !h.is_finite() {
        return Rect::from_min_size(pos2(min_x, min_y), Vec2::ZERO);
    }
    Rect::from_min_size(pos2(min_x, min_y), vec2(w, h))
}

/// Pure geometry computed for [`paint_sp_slider_track`] (`6px` track + `24px` circle handle).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SpSliderGeometry {
    pub track: Rect,
    pub active_fill: Rect,
    pub handle_center: Pos2,
    pub handle_radius: f32,
    pub track_radius: f32,
}

/// Compute verbatim `sp.css` `mod 52733` slider geometry:
/// `6px` track (`3px` radius) + `24px` circular handle (`12px` radius), uncrushed even when
/// callers pass a `6px`-tall `rect`.
pub(crate) fn compute_sp_slider_geometry(
    rect: Rect,
    fraction: f32,
    scale: f32,
) -> SpSliderGeometry {
    let rect = sanitize_rect(rect);
    let s = sanitize_scale(scale);
    let frac = if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };

    let handle_radius = (0.5 * SpMetrics::SLIDER_HANDLE_DIAMETER * s).min(rect.width() * 0.5);
    let inset_x = handle_radius.min(rect.width() * 0.5);
    let track_left = rect.left() + inset_x;
    let track_right = (rect.right() - inset_x).max(track_left);
    let track_h = (SpMetrics::SLIDER_TRACK_HEIGHT * s)
        .min(rect.height())
        .max(0.0);
    let track_y = rect.center().y - track_h * 0.5;
    let track = Rect::from_min_size(
        pos2(track_left, track_y),
        vec2((track_right - track_left).max(0.0), track_h),
    );

    let fill_w = (track.width() * frac).clamp(0.0, track.width());
    let active_fill = Rect::from_min_size(track.min, vec2(fill_w, track.height()));
    let handle_center = pos2(track.left() + fill_w, track.center().y);
    let track_radius = (SpMetrics::SLIDER_TRACK_RADIUS * s)
        .min(track_h * 0.5)
        .max(0.0);

    SpSliderGeometry {
        track,
        active_fill,
        handle_center,
        handle_radius,
        track_radius,
    }
}

/// Paint verbatim SteamOS `mod 52733` slim slider:
/// - `6px` rounded track (`3px` radius): unfilled `SpPalette::SLIDER_TRACK_UNFILLED`
///   (or `SpPalette::SLIDER_UNFILLED_ON_LIGHT` when `on_light_bg == true`), `#1a9fff` active fill.
/// - Optional discrete notch ticks (`notch_count: Option<u8>`, when `>= 2`).
/// - Pure white `24x24px` circular handle (`#ffffff`, `SpPalette::SHADOW_SUBTLE` 1px rim/shadow).
/// - Focused state adds `3px` outer halo (`SpPalette::SURFACE_TRANSLUCENT_15` on dark,
///   `SpPalette::BLUE_8.gamma_multiply(0.35)` when `on_light_bg == true`).
pub(crate) fn paint_sp_slider_track(
    p: &Painter,
    rect: Rect,
    fraction: f32,
    notch_count: Option<u8>,
    focused: bool,
    on_light_bg: bool,
    scale: f32,
) {
    paint_sp_slider_control(p, rect, fraction, notch_count, focused, on_light_bg, scale, false, None);
}

/// Paint the rail across its full outer bounds, as on the wide QAM, but
/// return the inset center-to-center thumb travel for input and labels.
pub(crate) fn paint_sp_slider_full_track(
    p: &Painter,
    rect: Rect,
    fraction: f32,
    focused: bool,
    scale: f32,
) -> Rect {
    paint_sp_slider_control(p, rect, fraction, None, focused, false, scale, true, None)
}

const SLIDER_FOCUS_POP_SECS: f64 = 0.2;

#[derive(Clone, Copy)]
pub(crate) struct SpSliderFocus {
    pub id: Id,
    pub animate: bool,
}

#[derive(Clone, Copy)]
struct SliderFocusPop {
    last_frame: u64,
    since: Option<f64>,
}

pub(super) fn slider_handle_scale(p: &Painter, rect: Rect, focused: bool, motion: Option<SpSliderFocus>) -> f32 {
    let Some(motion) = motion else { return 1.0; };
    let ctx = p.ctx();
    let key = motion.id.with(("sp-slider-focus-pop", ctx.viewport_id(), p.layer_id()));
    if !focused {
        ctx.data_mut(|data| { data.remove::<SliderFocusPop>(key); });
        return 1.0;
    }
    let frame = ctx.cumulative_frame_nr();
    let now = ctx.input(|i| i.time);
    let moving = motion.animate && !paint::is_reduced_motion_ctx(ctx)
        && rect.intersect(p.clip_rect()).is_positive() && super::super::handoff::focused(ctx);
    let progress = ctx.data_mut(|data| {
        let previous = data.get_temp::<SliderFocusPop>(key)
            .filter(|previous| frame.saturating_sub(previous.last_frame) <= 1);
        let since = if !moving {
            None
        } else if let Some(previous) = previous {
            previous.since
        } else {
            Some(now)
        };
        let progress = since.and_then(|since| control_window_progress(since, now, SLIDER_FOCUS_POP_SECS));
        data.insert_temp(key, SliderFocusPop { last_frame: frame, since: since.filter(|_| progress.is_some()) });
        progress
    });
    progress.map_or(1.0, |t| {
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
        ui_motion::lerp(1.4, 1.0, ui_motion::css_ease_out(t))
    })
}

/// Paint the interactive slim or full rail without altering thumb travel/input geometry.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_sp_slider_control(
    p: &Painter,
    rect: Rect,
    fraction: f32,
    notch_count: Option<u8>,
    focused: bool,
    on_light_bg: bool,
    scale: f32,
    full_track: bool,
    motion: Option<SpSliderFocus>,
) -> Rect {
    if !rect_is_finite(rect) {
        return Rect::NOTHING;
    }
    let s = sanitize_scale(scale);
    let frac = if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let geom = compute_sp_slider_geometry(rect, frac, s);
    let track_cr = corner_radius(geom.track_radius);
    let high_contrast = is_high_contrast_ctx(p.ctx());

    let unfilled_color = if on_light_bg {
        SpPalette::SLIDER_UNFILLED_ON_LIGHT
    } else {
        SpPalette::SLIDER_TRACK_UNFILLED
    };

    if geom.track.width() > 0.0 && geom.track.height() > 0.0 {
        let ink = if full_track {
            Rect::from_min_max(
                pos2(rect.left(), geom.track.top()),
                pos2(rect.right(), geom.track.bottom()),
            )
        } else {
            geom.track
        };
        p.rect_filled(ink, track_cr, unfilled_color);
        // A full rail has real visible fill before its inset thumb travel.
        // Keep zero empty, but do not use a nearly collapsed travel width
        // to suppress an otherwise visible segment or the maximum endcap.
        if (full_track && frac > 0.0) || geom.active_fill.width() > 0.5 {
            // With a full rail, the solid fill starts at its visible cap.
            // The thumb still tracks the true fraction over the inset travel.
            let filled = if full_track {
                let end = if frac == 1.0 { ink.right() } else { geom.handle_center.x };
                Rect::from_min_max(ink.min, pos2(end, ink.bottom()))
            } else {
                geom.active_fill
            };
            p.rect_filled(filled, track_cr, SpPalette::BLUE_8);
        }
    }

    if let Some(count) = notch_count {
        if count >= 2 && geom.track.width() > 0.0 {
            let tick_top = geom.track.bottom() + 2.0 * s;
            let tick_bottom = tick_top + 4.0 * s;
            let tick_w = (1.5 * s).max(1.0);
            let denom = f32::from(count - 1);
            for i in 0..count {
                let t = f32::from(i) / denom;
                let x = geom.track.left() + geom.track.width() * t;
                let tick_color = if t <= frac + 1e-4 {
                    SpPalette::BLUE_8
                } else if on_light_bg {
                    SpPalette::SLIDER_UNFILLED_ON_LIGHT
                } else {
                    SpPalette::GREYNEUTRAL_11
                };
                p.line_segment(
                    [pos2(x, tick_top), pos2(x, tick_bottom)],
                    Stroke::new(tick_w, tick_color),
                );
            }
        }
    }

    if geom.handle_radius > 0.0 {
        let scale = slider_handle_scale(p, rect, focused, motion);
        let radius = geom.handle_radius * scale;
        if focused {
            let halo_w = SpMetrics::SLIDER_FOCUS_HALO_PX * s * scale;
            let halo_color = if on_light_bg {
                SpPalette::BLUE_8.gamma_multiply(if high_contrast { 0.65 } else { 0.35 })
            } else if high_contrast {
                SpPalette::HIGH_EMPHASIS.gamma_multiply(0.45)
            } else {
                SpPalette::SURFACE_TRANSLUCENT_15
            };
            p.circle_stroke(
                geom.handle_center,
                radius + halo_w * 0.5,
                Stroke::new(halo_w, halo_color),
            );
        }

        p.circle_filled(geom.handle_center, radius, SpPalette::FOCUS_BG);
        let rim_color = if high_contrast && focused {
            SpPalette::FOCUS_INK
        } else {
            SpPalette::SHADOW_SUBTLE
        };
        p.circle_stroke(
            geom.handle_center,
            radius,
            Stroke::new((1.0 * s).max(1.0) * scale, rim_color),
        );
    }
    geom.track
}

/// Compute a right-aligned, vertically centered `38x22px` (`SpMetrics::TOGGLE_WIDTH x TOGGLE_HEIGHT`)
/// Valve compact toggle rect inside `container`.
pub(crate) fn toggle_track_rect(container: Rect, scale: f32) -> Rect {
    let container = sanitize_rect(container);
    let s = sanitize_scale(scale);
    let w = (SpMetrics::TOGGLE_WIDTH * s).min(container.width());
    let h = (SpMetrics::TOGGLE_HEIGHT * s).min(container.height());
    let min_x = (container.right() - w).max(container.left());
    let min_y = container.center().y - h * 0.5;
    Rect::from_min_size(pos2(min_x, min_y), vec2(w, h))
}

/// Paint verbatim SteamOS `mod 2053` `38x22px` compact pill toggle centered inside `rect`:
/// - Track: `#1a9fff` when `enabled`, `#23262e` when `!enabled && focused`, `hsla(0,0%,100%,0.15)` when idle OFF.
/// - Circular `22px` white thumb (`#ffffff`) with subtle `SpPalette::SHADOW_SUBTLE` rim,
///   elastic CSS translation along `16px * s` travel (or snapped immediately under reduced motion).
pub(crate) fn sp_toggle(
    p: &Painter,
    rect: Rect,
    enabled: bool,
    focused: bool,
    anim_t: f32,
    scale: f32,
) {
    let reduced = paint::is_reduced_motion_ctx(p.ctx());
    let position = TogglePosition {
        thumb: toggle_thumb_fraction(enabled, anim_t, reduced),
        rail: toggle_fraction_with_curve(enabled, anim_t, reduced, ui_motion::css_ease_out),
    };
    paint_toggle_at_fraction(p, rect, enabled, focused, position, scale);
}

// anim_t is the caller's normalized OFF-to-ON coordinate. Ease in the
// direction of travel; on the reverse path the overshoot is to the left.
fn toggle_thumb_fraction(enabled: bool, anim_t: f32, reduced_motion: bool) -> f32 {
    toggle_fraction_with_curve(enabled, anim_t, reduced_motion, ui_motion::cubic_bezier_steam_toggle)
}

fn toggle_fraction_with_curve(enabled: bool, anim_t: f32, reduced_motion: bool, ease: fn(f32) -> f32) -> f32 {
    if reduced_motion || !anim_t.is_finite() {
        return f32::from(u8::from(enabled));
    }
    let t = anim_t.clamp(0.0, 1.0);
    if enabled { ease(t) } else { 1.0 - ease(1.0 - t) }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TogglePosition {
    thumb: f32,
    rail: f32,
}

impl TogglePosition {
    fn endpoint(enabled: bool) -> Self {
        let end = f32::from(u8::from(enabled));
        Self { thumb: end, rail: end }
    }
}

fn paint_toggle_at_fraction(
    p: &Painter,
    rect: Rect,
    enabled: bool,
    focused: bool,
    position: TogglePosition,
    scale: f32,
) {
    if !rect_is_finite(rect) {
        return;
    }
    let s = sanitize_scale(scale);
    let track_w = (SpMetrics::TOGGLE_WIDTH * s).min(rect.width());
    let track_h = (SpMetrics::TOGGLE_HEIGHT * s).min(rect.height());
    let track = Rect::from_center_size(rect.center(), vec2(track_w, track_h));
    if !rect_is_finite(track) {
        return;
    }

    let high_contrast = is_high_contrast_ctx(p.ctx());
    // A reversed mid-flight transition can start at the elastic extremum.
    // Bound its geometry independently of the timing curve.
    let end = TogglePosition::endpoint(enabled);
    let t = if position.thumb.is_finite() { position.thumb.clamp(-0.25, 1.25) } else { end.thumb };
    let rail = if position.rail.is_finite() { position.rail.clamp(0.0, 1.0) } else { end.rail };
    let off_fill = if focused { SpPalette::GREYNEUTRAL_6 } else { SpPalette::SURFACE_TRANSLUCENT_15 };
    if rail >= 1.0 {
        super::settings_paint::paint_switch_track(p, track, SpPalette::BLUE_8);
    } else {
        super::settings_paint::paint_switch_track(p, track, off_fill);
        if rail > 0.0 && track.is_positive() {
            // The leading edge of Valve's blue ::before layer moves from
            // -27px to -11px on a 38px rail. Preserve the settled endpoints
            // (the remaining blue is covered by the thumb), and clip the moving
            // rectangular edge against the same rounded track as the base.
            let edge = track.left() + track.width() * ui_motion::lerp(11.0, 27.0, rail) / 38.0;
            let reveal = Rect::from_min_max(track.min, pos2(edge, track.bottom()));
            let rail_painter = p.with_clip_rect(reveal.intersect(p.clip_rect()));
            super::settings_paint::paint_switch_track(&rail_painter, track, SpPalette::BLUE_8);
        }
    }

    if focused && high_contrast {
        let outline_rect = track.expand(1.5 * s);
        p.rect_stroke(
            outline_rect,
            corner_radius(outline_rect.height() * 0.5),
            Stroke::new((2.0 * s).max(1.5), SpPalette::BLUE_8),
            StrokeKind::Outside,
        );
    }

    let thumb_d = (SpMetrics::TOGGLE_THUMB_DIAMETER * s)
        .min(track.height())
        .min(track.width());
    let thumb_r = thumb_d * 0.5;
    if thumb_r > 0.0 {
        let max_travel = (track.width() - thumb_d).max(0.0);
        let travel = (SpMetrics::TOGGLE_TRAVEL_PX * s).min(max_travel);
        let thumb_center = pos2(track.left() + thumb_r + travel * t, track.center().y);
        // The thumb may overshoot the rail endpoint by a few CSS pixels,
        // never escape its local painting allowance or the caller's clip.
        let thumb_painter = p.with_clip_rect(p.clip_rect().intersect(track.expand(5.0 * s)));
        super::settings_paint::paint_switch_thumb(&thumb_painter, Some((thumb_center, thumb_r)), SpPalette::FOCUS_BG);
        let rim = if high_contrast && focused {
            SpPalette::FOCUS_INK
        } else {
            SpPalette::SHADOW_SUBTLE
        };
        thumb_painter.circle_stroke(
            thumb_center,
            thumb_r,
            Stroke::new((1.0 * s).max(1.0), rim),
        );
    }
}

/// Paint verbatim `sp.css` `mod 18402` 4-stage `.FocusRing` (flash wash + collapsing outer outline)
/// clamped to SteamOS `2px`–`4px` rounding, guarding non-finite inputs.
pub(crate) fn sp_focus_frame(
    p: &Painter,
    rect: Rect,
    rounding: f32,
    scale: f32,
    sample: SteamFocusRingSample,
) {
    if !rect_is_finite(rect) {
        return;
    }
    let s = sanitize_scale(scale);
    let safe_r = if rounding.is_finite() {
        rounding
    } else {
        SpMetrics::RADIUS_SM * s
    };
    let steam_r = corner_radius(safe_r.clamp(SpMetrics::RADIUS_SM * s, 4.0 * s));
    let reduced_motion = paint::is_reduced_motion_ctx(p.ctx());
    let high_contrast = is_high_contrast_ctx(p.ctx());

    let raw_flash = if sample.flash_alpha.is_finite() {
        sample.flash_alpha.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let flash_alpha = if reduced_motion { 0.0 } else { raw_flash };
    if flash_alpha > 0.001 {
        p.rect_filled(rect, steam_r, SpPalette::FOCUS_BG.gamma_multiply(flash_alpha));
    }

    let raw_outline_alpha = if sample.outline_alpha.is_finite() {
        sample.outline_alpha.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let raw_outline_w = if sample.outline_width_px.is_finite() && sample.outline_width_px > 0.0 {
        sample.outline_width_px
    } else {
        0.0
    };

    let (mut outline_alpha, mut outline_w) = if reduced_motion
        && raw_outline_alpha > 0.001
        && raw_outline_w > 0.0
    {
        (0.6_f32, (2.0 * s).clamp(1.0, 24.0 * s))
    } else {
        let w = if raw_outline_w > 0.0 {
            (raw_outline_w * s).clamp(1.0, 24.0 * s)
        } else {
            0.0
        };
        (raw_outline_alpha, w)
    };

    if high_contrast && outline_alpha > 0.001 && outline_w > 0.0 {
        outline_alpha = 1.0;
        outline_w = outline_w.max(2.5 * s);
    }

    if outline_alpha > 0.001 && outline_w > 0.0 {
        let ring_rect = rect.expand(SpMetrics::FOCUS_RING_OFFSET * s);
        p.rect_stroke(
            ring_rect,
            steam_r,
            Stroke::new(outline_w, SpPalette::FOCUS_BG.gamma_multiply(outline_alpha)),
            StrokeKind::Outside,
        );
    }
}


/// Temporary M1 repoint for legacy `settings.rs` rows (deleted in M5 when `steam_ui/settings.rs` lands).
/// Uses sharp `2px` radius (`SpMetrics::RADIUS_SM`) and preserves `#ffffff` focused fill so legacy
/// `settings.rs`'s `#0e141b` `COLOR_FOCUS_TEXT` retains 16:1 WCAG contrast until M5 replaces the screen.
pub(crate) fn paint_sp_legacy_row_bg(p: &Painter, rect: Rect, focused: bool, scale: f32) {
    if !rect_is_finite(rect) {
        return;
    }
    let s = sanitize_scale(scale);
    let cr = corner_radius(SpMetrics::RADIUS_SM * s);
    let high_contrast = is_high_contrast_ctx(p.ctx());
    if focused {
        p.rect_filled(rect, cr, SpPalette::FOCUS_BG);
        if high_contrast {
            p.rect_stroke(
                rect,
                cr,
                Stroke::new((2.5 * s).max(2.0), SpPalette::FOCUS_INK),
                StrokeKind::Inside,
            );
            p.rect_stroke(
                rect.expand(1.0 * s),
                cr,
                Stroke::new((2.0 * s).max(2.0), SpPalette::BLUE_8),
                StrokeKind::Outside,
            );
        } else {
            p.rect_stroke(
                rect,
                cr,
                Stroke::new((1.5 * s).max(1.0), SpPalette::BLUE_8),
                StrokeKind::Inside,
            );
        }
    } else {
        p.rect_filled(rect, cr, SpPalette::GREYNEUTRAL_6);
        let border_col = if high_contrast {
            SpPalette::GREYNEUTRAL_11
        } else {
            SpPalette::SETTINGS_FOCUS_END
        };
        p.rect_stroke(
            rect,
            cr,
            Stroke::new((1.0 * s).max(1.0), border_col),
            StrokeKind::Inside,
        );
    }
}

/// Visual decoration options for [`sp_capsule_card`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SpCapsuleStyle {
    /// Ambient `.CarouselCapsuleBackgroundGlow` opacity behind card (`0.0` unfocused; `0.35` featured; `0.50` portrait).
    pub glow_alpha: f32,
    /// Diagonal light sheen progress (`0.0..1.0`) on focus entry.
    pub sheen_e: f32,
    /// Optional explicit 4-stage `.FocusRing` sample (pass `None` when `Focus::paint_ring()` paints the ring).
    pub ring_sample: Option<SteamFocusRingSample>,
}

/// Compute the visual rect of a SteamOS capsule card under focus zoom:
/// `1.0 + (ui_motion::CARD_SCALE_FOCUSED - 1.0) * ui_motion::cubic_bezier_steam_focus(glow)` (`1.04x` peak),
/// snapping strictly to `1.0x` when `reduced_motion` is true or inputs are non-finite.
/// Live caller: `sp_capsule_card`.
pub(crate) fn sp_capsule_card_rect(rect: Rect, glow: f32, reduced_motion: bool) -> Rect {
    if !rect_is_finite(rect) {
        return sanitize_rect(rect);
    }
    if reduced_motion || !glow.is_finite() || glow <= 0.0 {
        return rect;
    }
    let eased = ui_motion::cubic_bezier_steam_focus(glow.clamp(0.0, 1.0));
    let zoom = 1.0 + (ui_motion::CARD_SCALE_FOCUSED - 1.0) * eased;
    let shown = Rect::from_center_size(rect.center(), rect.size() * zoom);
    if rect_is_finite(shown) { shown } else { rect }
}

/// Paint a 1:1 SteamOS Game Mode capsule card (`sp.css` `mod 20566` / `mod 39287`):
/// - Evaluates `sp_capsule_card_rect(rect, hit.glow, reduced_motion)`.
/// - Paints ambient `.CarouselCapsuleBackgroundGlow` behind card when `style.glow_alpha > 0.01`.
/// - Paints elevation drop shadow (`rgba(0,0,0,0.60)` focused, subtle idle).
/// - Paints artwork via `w::paint_cover_first(ui, shown, urls, corner_radius(SpMetrics::RADIUS_SM * s))`
///   with clean `#23262e -> #141a21` gradient placeholder if art is unloaded.
/// - **STRICT INVARIANT**: Paints **ZERO `Shape::Text` shapes** inside the capsule rect.
/// - Paints `1px` dark inner keyline (`rgba(6,10,14,0.45)`) for light-art edge definition.
/// - Paints diagonal light sheen via `paint::sheen` when `hit.focused && !reduced_motion`.
/// - If `style.ring_sample` is `Some(sample)`, paints 4-stage `.FocusRing` via `sp_focus_frame`.
/// Returns the visual (zoomed) `Rect`.
/// Live caller in M2: `steam_ui::home::draw`.
pub(crate) fn sp_capsule_card(
    ui: &Ui,
    rect: Rect,
    urls: &[&str],
    hit: &Hit,
    style: SpCapsuleStyle,
    scale: f32,
) -> Rect {
    paint_capsule_card(
        ui,
        rect,
        urls,
        None,
        hit,
        style,
        scale,
        0.0,
        CapsuleArtTreatment::Standard,
        |_, _| {},
    )
}

/// The ordinary Odin Home row uses a single physical-pixel edge on stable,
/// already-loaded portrait art. The other surfaces keep the existing keyline.
pub(super) fn sp_capsule_card_odin_idle_portrait(
    ui: &Ui,
    rect: Rect,
    urls: &[&str],
    hit: &Hit,
    style: SpCapsuleStyle,
    scale: f32,
    placeholder: impl FnOnce(&Painter, Rect),
) -> Rect {
    paint_capsule_card(
        ui,
        rect,
        urls,
        None,
        hit,
        style,
        scale,
        0.0,
        CapsuleArtTreatment::OdinHomeIdle,
        placeholder,
    )
}

/// Artwork slot identity used for account-scoped resident texture retention
/// while an async lookup or decode is in flight (`CoverStatus::Loading`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum CapsuleCoverKind {
    Portrait,
    Header,
    Album,
}

impl CapsuleCoverKind {
    const fn fallback_kind(self) -> Option<Self> {
        match self {
            Self::Portrait => Some(Self::Header),
            Self::Header => Some(Self::Portrait),
            Self::Album => None,
        }
    }
}

/// Invariant sizing and retention scope for zero-flash capsule cover painting.
#[derive(Clone, Copy, Debug)]
pub(super) struct CapsuleCoverMeta {
    pub account: u32,
    pub app_id: u32,
    pub kind: CapsuleCoverKind,
    /// Invariant unzoomed card size used to compute the `#sir-fit=` texture URI
    /// bucket so focus zoom (`1.0x -> 1.04x`) never alters cache keys.
    pub request_size: Vec2,
    /// Carries both the actual source and whether its local probe is still pending.
    pub upstream_pending: CardArtProbe,
}

#[derive(Clone, Copy)]
pub(super) enum CapsuleArtTreatment {
    Standard,
    OdinHomeIdle,
    OdinLibraryIdle,
    OdinLibraryMeasuredIdle,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ResidentCoverKey {
    account: u32,
    app_id: u32,
    kind: CapsuleCoverKind,
    source: Id,
}

impl CapsuleCoverMeta {
    fn resident_key(self) -> ResidentCoverKey {
        ResidentCoverKey {
            account: self.account,
            app_id: self.app_id,
            kind: self.kind,
            source: self.upstream_pending.source(),
        }
    }
}

#[derive(Clone)]
struct ResidentArt {
    texture: egui::load::SizedTexture,
    uri_hint: String,
}

#[derive(Default)]
struct ResidentCoverEntry {
    art: Option<ResidentArt>,
    loading: bool,
    fade: Option<CoverFade>,
}

struct CoverFade {
    // None is the neutral matte observed while the very first cover loaded.
    base: Option<(ResidentArt, bool)>,
    start: f64,
    // Last non-zero opacity actually painted for the incoming art (0.0 until a visible frame paints alpha > 0).
    painted_opacity: f32,
    // True while holding a painted partial-opacity cover across a same-family size bucket load.
    held: bool,
}

impl CoverFade {
    fn is_early(&self, now: f64) -> bool {
        (0.0..0.075).contains(&(now - self.start))
    }

    fn has_painted_ink(&self) -> bool {
        (self.painted_opacity * 255.0).round() > 0.0
    }
}

impl ResidentCoverEntry {
    // Alternate cover kinds are not a shortcut to an incoming texture
    // that has not yet become the dominant visible layer. In particular,
    // an early or held cold fade deliberately has no usable base at all.
    fn visible_art(&self, now: f64) -> Option<&ResidentArt> {
        match self.fade.as_ref().filter(|fade| fade.is_early(now) || fade.held) {
            Some(fade) => fade.base.as_ref().map(|(art, _)| art),
            None => self.art.as_ref(),
        }
    }
}

struct CoverLayers {
    base: Option<(ResidentArt, bool)>,
    opacity: f32,
}

struct RetainedCover {
    base: Option<(ResidentArt, bool)>,
    art: ResidentArt,
    exact: bool,
    opacity: f32,
}

fn same_other_bucket(ctx: &egui::Context, art: &ResidentArt, urls: &[&str], px: Vec2) -> bool {
    let Some((base, cover, _, _)) = w::parse_sized(&art.uri_hint) else { return false; };
    if !cover || !urls.contains(&base) || !cover_is_live(ctx, art.texture) { return false; }
    let target = w::sized_url(base, px, true);
    target != art.uri_hint && w::parse_sized(&target).is_some()
}

fn same_size_family(a_uri: &str, b_uri: &str) -> bool {
    let (Some((base_a, cover_a, _, _)), Some((base_b, cover_b, _, _))) =
        (w::parse_sized(a_uri), w::parse_sized(b_uri)) else { return false; };
    cover_a && cover_b && base_a == base_b && a_uri != b_uri
}

fn cover_is_live(ctx: &egui::Context, texture: egui::load::SizedTexture) -> bool {
    let size=texture.size;
    if !size.x.is_finite() || !size.y.is_finite() || size.x<=0.0 || size.y<=0.0{return false;}
    match texture.id {
        // An old decoder receipt can still name an allocated ID whose
        // storage now has different dimensions. Never sample it with the
        // old UV/aspect or take it as a Ready replacement.
        egui::TextureId::Managed(_) => ctx.tex_manager().read().meta(texture.id)
            .is_some_and(|meta|size==vec2(meta.size[0] as f32,meta.size[1] as f32)),
        // The synthetic/external User texture contract has no egui-managed
        // metadata. Its provided finite dimensions are still required.
        egui::TextureId::User(_) => true,
    }
}

/// Bounded account, root and language-scoped LRU retaining painted GPU textures so
/// transient `Lookup::Pending` / `TexturePoll::Pending` frames keep showing
/// resident art instead of flashing black or white title text.
#[derive(Default)]
struct ResidentCoverCache {
    entries: egui::mutex::Mutex<
        std::collections::VecDeque<(ResidentCoverKey, ResidentCoverEntry)>,
    >,
}

impl ResidentCoverCache {
    const MAX_ENTRIES: usize = 256;

    fn with_entry<R>(
        &self, key: ResidentCoverKey, now: f64,
        f: impl FnOnce(&mut ResidentCoverEntry, Option<&ResidentArt>) -> R,
    ) -> R {
        let mut entries = self.entries.lock();
        let mut entry = entries.iter().position(|(k, _)| *k == key)
            .and_then(|i| entries.remove(i)).map(|(_, e)| e).unwrap_or_default();
        let alt = key.kind.fallback_kind().and_then(|kind| {
            let other = ResidentCoverKey { kind, ..key };
            entries.iter().find(|(k, _)| *k == other)?.1.visible_art(now)
        });
        let result = f(&mut entry, alt);
        if entries.len() >= Self::MAX_ENTRIES { entries.pop_front(); }
        entries.push_back((key, entry));
        result
    }

    fn ready(
        &self, ctx: &egui::Context, key: ResidentCoverKey, art: ResidentArt, now: f64, reduced: bool,
    ) -> CoverLayers {
        let solid = || CoverLayers { base: None, opacity: 1.0 };
        if key.app_id == 0 || key.account == 0 || !cover_is_live(ctx,art.texture) { return solid(); }
        self.with_entry(key, now, |entry, alt| {
            let prior = entry.art.take().filter(|p| cover_is_live(ctx, p.texture));
            // A new animated frame of one resident URI is not a new cover.
            let unseen = entry.loading && !alt.is_some_and(|p| p.texture.id == art.texture.id && cover_is_live(ctx, p.texture));
            let changed = prior.as_ref().map_or(unseen, |p|
                p.texture.id != art.texture.id && (entry.loading || p.uri_hint != art.uri_hint));
            if reduced || !now.is_finite() {
                entry.fade = None;
            } else if changed {
                let continue_fade = prior.as_ref().is_some_and(|p| same_size_family(&p.uri_hint, &art.uri_hint))
                    && entry.fade.as_ref().is_some_and(|f| {
                        f.has_painted_ink()
                            && f.base.as_ref().is_none_or(|(p, _)| cover_is_live(ctx, p.texture))
                    });
                if !continue_fade {
                    // A replacement before the midpoint must not briefly promote a barely visible image.
                    let base = match entry.fade.take().filter(|fade| fade.is_early(now) || fade.held) {
                        // None here means the matte was the actual dominant
                        // source. Do not replace it with the unseen incoming
                        // texture (or another size that was never on this card).
                        Some(fade) => fade.base.filter(|(p, _)| cover_is_live(ctx, p.texture)),
                        None => prior.map(|p| (p, true)).or_else(|| alt
                            .filter(|p| cover_is_live(ctx, p.texture)).cloned().map(|p| (p, false))),
                    };
                    entry.fade = (!base.as_ref().is_some_and(|(p, _)| p.texture.id == art.texture.id))
                        .then_some(CoverFade { base, start: now, painted_opacity: 0.0, held: false });
                }
            }
            entry.loading = false;
            entry.art = Some(art);
            if let Some(fade) = &mut entry.fade {
                fade.held = false;
                let t = (now - fade.start) / 0.150;
                if (0.0..1.0).contains(&t)
                    && fade.base.as_ref().is_none_or(|(p, _)| cover_is_live(ctx, p.texture))
                {
                    let t = t as f32;
                    return CoverLayers {
                        base: fade.base.clone(),
                        opacity: t * t * (3.0 - 2.0 * t),
                    };
                }
                entry.fade = None;
            }
            solid()
        })
    }

    fn note_painted_fade(&self, key: ResidentCoverKey, id: egui::TextureId, opacity: f32) {
        if key.app_id == 0 || key.account == 0 || !(opacity > 0.0 && opacity < 1.0) { return; }
        let mut entries = self.entries.lock();
        if let Some((_, entry)) = entries.iter_mut().find(|(k, _)| *k == key)
            && entry.art.as_ref().is_some_and(|a| a.texture.id == id)
            && let Some(fade) = &mut entry.fade
        {
            fade.painted_opacity = opacity;
        }
    }

    fn remove(&self, key: ResidentCoverKey) {
        self.entries.lock().retain(|(k, _)| *k != key);
    }

    /// A checked failure of a newly requested size is not a failure of the
    /// already decoded, still listed source. Permit only this exact owner's
    /// same cover kind and URI family, never an old account/app/removed
    /// candidate or the same bucket's permanent Missing result.
    fn retain_other_bucket(&self,ctx:&egui::Context,key:ResidentCoverKey,urls:&[&str],px:Vec2)
        ->Option<ResidentArt>{
        if key.app_id==0 || key.account==0{return None;}
        let now = ctx.input(|i| i.time);
        self.with_entry(key,now,|entry,_|{
            // A fade never promotes an unseen or revoked candidate on a miss.
            let art=match entry.fade.as_ref().filter(|f|f.is_early(now)||f.held) {
                Some(fade) => fade.base.as_ref().filter(|(a,exact)|*exact&&same_other_bucket(ctx,a,urls,px))
                    .map(|(a,_)|a.clone()),
                None => entry.art.as_ref().filter(|a|same_other_bucket(ctx,a,urls,px)).cloned(),
            }?;
            entry.art=Some(art.clone());
            entry.fade=None;
            entry.loading=false;
            Some(art)
        })
    }

    #[cfg(test)]
    fn lookup_live(
        &self, ctx: &egui::Context, key: ResidentCoverKey,
    ) -> Option<(egui::load::SizedTexture, bool)> {
        self.lookup_live_for_request(ctx, key, &[], Vec2::ZERO)
            .map(|retained| (retained.art.texture, retained.exact))
    }

    fn lookup_live_for_request(
        &self, ctx: &egui::Context, key: ResidentCoverKey, urls: &[&str], px: Vec2,
    ) -> Option<RetainedCover> {
        if key.app_id == 0 || key.account == 0 { return None; }
        let now = ctx.input(|i| i.time);
        self.with_entry(key, now, |entry, alt| {
            entry.loading = true;
            if let Some(fade) = &entry.fade {
                let active = (0.0..0.150).contains(&(now - fade.start)) || fade.held;
                if active
                    && fade.has_painted_ink()
                    && entry.art.as_ref().is_some_and(|a| same_other_bucket(ctx, a, urls, px))
                {
                    let fade = entry.fade.as_mut().unwrap();
                    fade.held = true;
                    if fade.base.as_ref().is_some_and(|(p, _)| !cover_is_live(ctx, p.texture)) {
                        fade.base = None;
                    }
                    let base = fade.base.clone();
                    let art = entry.art.as_ref().unwrap().clone();
                    return Some(RetainedCover {
                        base,
                        art,
                        exact: true,
                        opacity: fade.painted_opacity,
                    });
                }
            }
            if let Some(fade) = entry.fade.take().filter(|f| f.is_early(now) || f.held) {
                let visible = fade.base.filter(|(p, _)| cover_is_live(ctx, p.texture));
                entry.art = visible.as_ref().filter(|(_, exact)| *exact).map(|(p, _)| p.clone());
                // A cold/retired base is authoritative absence. The pending
                // sample cannot promote the incoming texture to full ink.
                return visible.map(|(p, exact)| RetainedCover {
                    base: None,
                    art: p,
                    exact,
                    opacity: 1.0,
                });
            }
            if let Some(art) = &entry.art {
                if cover_is_live(ctx, art.texture) {
                    return Some(RetainedCover { base: None, art: art.clone(), exact: true, opacity: 1.0 });
                }
                entry.art = None;
            }
            alt.filter(|p| cover_is_live(ctx, p.texture))
                .map(|p| RetainedCover { base: None, art: p.clone(), exact: false, opacity: 1.0 })
        })
    }
}

// A texture invalidation listener, not a compressed-byte cache: decoder and
// uploader byte reclamation must leave visible art and its fade intact.
impl egui::load::TextureLoader for ResidentCoverCache {
    fn id(&self) -> &str {
        egui::generate_loader_id!(ResidentCoverCache)
    }

    fn load(&self, _: &egui::Context, _: &str, _: egui::TextureOptions, _: egui::SizeHint) -> egui::load::TextureLoadResult {
        Err(egui::load::LoadError::NotSupported)
    }

    fn forget(&self, uri: &str) {
        let retired = |art: &ResidentArt| crate::sized_images::forgotten_image_matches(&art.uri_hint, uri);
        self.entries.lock().retain_mut(|(_, entry)| {
            // The fade base can belong to the forgotten source while the
            // incoming art is valid and different. Clear just the fade in
            // that case; never reveal a retired base on the next lookup.
            if entry.fade.as_ref().and_then(|f| f.base.as_ref()).is_some_and(|(p, _)| retired(p)) {
                entry.fade = None;
            }
            // Keep the prior exact-forget policy for a retired current art:
            // remove its whole entry instead of promoting any former base.
            entry.art.as_ref().is_none_or(|p| !retired(p))
        });
    }

    fn forget_all(&self) {
        self.entries.lock().clear();
    }

    fn byte_size(&self) -> usize {
        0
    }
}

fn resident_cover_cache(ui: &Ui) -> Arc<ResidentCoverCache> {
    use egui::load::TextureLoader as _;
    let cache = ui.data_mut(|d| {
        d.get_temp_mut_or_default::<Arc<ResidentCoverCache>>(Id::unique("steam-resident-cover-cache"))
            .clone()
    });
    if !ui.ctx().is_loader_installed(cache.id()) {
        ui.ctx().add_texture_loader(cache.clone());
    }
    cache
}

/// Shared zero-flash capsule painter used by SteamOS Home and Library.
/// Computes `#sir-fit=` texture buckets from invariant `meta.request_size`
/// (never animated focus-zoom `shown`), retains already-resident textures
/// during `CoverStatus::Loading`, paints ONLY dark neutral matte on cold
/// `Loading`, and invokes `placeholder` strictly on permanent `CoverStatus::Missing`.
#[allow(clippy::too_many_arguments)]
pub(super) fn sp_capsule_card_with_meta(
    ui: &Ui,
    rect: Rect,
    urls: &[&str],
    meta: CapsuleCoverMeta,
    hit: &Hit,
    style: SpCapsuleStyle,
    scale: f32,
    spread: f32,
    treatment: CapsuleArtTreatment,
    placeholder: impl FnOnce(&Painter, Rect),
) -> Rect {
    paint_capsule_card(
        ui,
        rect,
        urls,
        Some(meta),
        hit,
        style,
        scale,
        spread,
        treatment,
        placeholder,
    )
}

#[allow(clippy::too_many_arguments)]
fn paint_capsule_card(
    ui: &Ui,
    rect: Rect,
    urls: &[&str],
    meta: Option<CapsuleCoverMeta>,
    hit: &Hit,
    style: SpCapsuleStyle,
    scale: f32,
    spread: f32,
    treatment: CapsuleArtTreatment,
    placeholder: impl FnOnce(&Painter, Rect),
) -> Rect {
    if !rect_is_finite(rect) {
        return sanitize_rect(rect);
    }
    let s = sanitize_scale(scale);
    let reduced_motion = paint::is_reduced_motion_ctx(ui.ctx());
    let shown = sp_capsule_card_rect(rect, hit.glow, reduced_motion);
    let cr = corner_radius(SpMetrics::RADIUS_SM * s);
    let p = ui.painter();
    // A hidden/discarded pass owns no paint-side texture access or fade
    // wake. Geometry is still returned for virtualized focus registration.
    if !ui.is_visible() || ui.ctx().will_discard() || p.opacity() <= 0.0
        || !shown.is_positive() || !p.clip_rect().is_positive()
    {
        return shown;
    }

    let elev_t = if reduced_motion {
        if hit.focused { 1.0 } else { 0.0 }
    } else if hit.glow.is_finite() {
        hit.glow.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if hit.focused || elev_t > 0.01 {
        // 1. Ambient `.CarouselCapsuleBackgroundGlow` bloom strictly behind card.
        if style.glow_alpha.is_finite() && style.glow_alpha > 0.01 {
            let glow_a = style.glow_alpha.clamp(0.0, 1.0);
            let bloom_alpha = (glow_a * 160.0).round().clamp(1.0, 255.0) as u8;
            let bloom = Shadow {
                offset: [0, (4.0 * s).clamp(0.0, 127.0) as i8],
                blur: (44.0 * s).clamp(1.0, 255.0) as u8,
                spread: (6.0 * s).clamp(0.0, 255.0) as u8,
                color: Color32::from_rgba_unmultiplied(180, 210, 240, bloom_alpha),
            };
            p.add(bloom.as_shape(shown, cr));
        }

        let shadow_alpha = (72.0 + 81.0 * elev_t).round().clamp(0.0, 255.0) as u8;
        let drop = Shadow {
            offset: [0, ((4.0 + 6.0 * elev_t) * s).clamp(0.0, 127.0) as i8],
            blur: ((14.0 + 18.0 * elev_t) * s).clamp(1.0, 255.0) as u8,
            spread: 0,
            color: Color32::from_rgba_unmultiplied(0, 0, 0, shadow_alpha),
        };
        p.add(drop.as_shape(shown, cr));
    } else {
        paint_capsule_resting_shadow(p, shown, cr, s);
    }

    // A shadow, date or logical hit may overlap the body while the actual
    // cover is clipped. Preserve the shadow just drawn, but do not resolve
    // images, touch the resident LRU or advance/wake a fade for unseen art.
    // The measured idle painter independently snaps its actual raster;
    // don't discard a fractional physical edge it can really paint.
    let measured_edge = matches!(treatment, CapsuleArtTreatment::OdinLibraryMeasuredIdle)
        && super::library_material_paint::visible_portrait_raster(
            p, shown, p.pixels_per_point(), false,
        ).is_some();
    if !shown.intersect(p.clip_rect()).is_positive() && !measured_edge {
        return shown;
    }

    // 3. Capsule artwork, retained resident cover, dark Loading matte, or Missing title fallback.
    // Always key `#sir-fit=` off the invariant unzoomed card size (never animated `shown`).
    let request_size = meta
        .map(|m| m.request_size)
        .filter(|sz| sz.x.is_finite() && sz.y.is_finite() && sz.x > 0.0 && sz.y > 0.0)
        .unwrap_or_else(|| rect.size());

    let paint_texture = |texture: egui::load::SizedTexture, exact_aspect: bool, opacity: f32| -> bool {
        let a = (255.0 * opacity).round() as u8;
        if a == 0 { return true; }
        // Resolve/retain/fade with the existing texture first. Only the
        // portrait capsule's final sampling changes; a wide header or album
        // still uses its original cover treatment. The fallback's matte is
        // part of this same opacity layer, including a resident old texture.
        let portrait = meta.is_none_or(|m| m.kind == CapsuleCoverKind::Portrait);
        let tint = if matches!(treatment, CapsuleArtTreatment::OdinHomeIdle) {
            Color32::from_rgba_unmultiplied(230, 230, 230, a)
        } else { Color32::from_white_alpha(a) };
        let soften = match treatment {
            CapsuleArtTreatment::OdinHomeIdle => None,
            CapsuleArtTreatment::OdinLibraryMeasuredIdle if exact_aspect => None,
            _ => (spread > 0.0).then_some((spread, opacity)),
        };
        if portrait && w::paint_portrait_fallback_banner_at(ui, shown, texture, cr, tint, soften) {
            return true;
        }
        match treatment {
            CapsuleArtTreatment::OdinHomeIdle => {
                // Keep BasicUI's 90% RGB independent of the transition's opacity.
                w::paint_tinted_cover_texture_at(ui, shown, texture, cr, Color32::from_rgba_unmultiplied(230, 230, 230, a));
                true
            }
            CapsuleArtTreatment::OdinLibraryMeasuredIdle if exact_aspect => {
                let mut ink = p.clone();
                ink.multiply_opacity(opacity);
                super::library_material_paint::paint_resting_portrait(
                    &ink, shown, texture, ui.pixels_per_point(),
                )
            }
            _ if spread > 0.0 => {
                w::paint_soft_cover_layer(ui, shown, texture, cr, spread, false, opacity);
                true
            }
            _ => {
                w::paint_tinted_cover_texture_at(ui, shown, texture, cr, Color32::from_white_alpha(a));
                true
            }
        }
    };

    // A retained draw does not go through try_load_texture this pass. Renew
    // the exact owner, not the newly requested URI or another fade layer.
    // Custom/animated/offline loaders may not belong to the bounded LRU;
    // a declined lease does not invalidate an independently live texture.
    let paint_retained = |art: ResidentArt, exact: bool, opacity: f32| {
        if (255.0 * opacity).round() > 0.0 {
            crate::image_cache::retain_linear_still_for_pass(ui.ctx(), &art.uri_hint, art.texture.id);
        }
        paint_texture(art.texture, exact, opacity)
    };

    let (mut status, mut resolved) = if meta.is_some_and(|m| m.upstream_pending.is_pending()) && urls.is_empty() {
        (w::CoverStatus::Loading, None)
    } else if urls.is_empty() {
        (w::CoverStatus::Missing, None)
    } else {
        w::cover_texture_first_with_uri(ui, request_size, urls)
    };

    // A custom candidate may be Missing while the same owner's local
    // 2x probe is still Pending. Do not erase its last usable thumbnail
    // or flash title before all current sources have actually been checked.
    if status==w::CoverStatus::Missing && meta.is_some_and(|m|m.upstream_pending.is_pending()){
        status=w::CoverStatus::Loading;
    }
    if resolved.as_ref().is_some_and(|(texture,_)|!cover_is_live(ui.ctx(),*texture)){
        // The loader reported Ready for a retired/resized texture. Forget
        // only its exact URI so the approved current source can re-decode.
        // Never paint or promote this stale receipt.
        if let Some((_,uri_hint))=resolved.take(){ui.ctx().forget_image(&uri_hint);}
        status=w::CoverStatus::Loading;
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(32));
    }

    // In QA only, inspect actual clipped paint output (including accidental
    // fallback text during loading), independent of placeholder control flow.
    let probe = if paint::qa_paint_enabled() {
        meta.and_then(|m| super::super::qa_cover::Probe::start(p, shown, m.app_id, hit.focused))
    } else { None };
    let mut resident = false;
    let exact_loaded = match (status, resolved) {
        (w::CoverStatus::Ready, Some((texture, uri_hint))) => {
            let layers = meta.map_or(CoverLayers { base: None, opacity: 1.0 }, |m| {
                resident_cover_cache(ui).ready(ui.ctx(), m.resident_key(), ResidentArt { texture, uri_hint },
                    ui.input(|i| i.time), reduced_motion)
            });
            let mut base_exact = None;
            if layers.opacity < 1.0 {
                base_exact = layers.base.and_then(|(old, exact)| paint_retained(old, exact, 1.0).then_some(exact));
                if base_exact.is_none() { paint_unloaded_capsule_background(p, shown, cr); }
                ui.ctx().request_repaint();
            }
            if (layers.opacity * 255.0).round() == 0.0 {
                base_exact.unwrap_or(false)
            } else if paint_texture(texture, true, layers.opacity) {
                if layers.opacity < 1.0 && let Some(m) = meta {
                    resident_cover_cache(ui).note_painted_fade(m.resident_key(), texture.id, layers.opacity);
                }
                true
            } else {
                if layers.opacity == 1.0 { paint_unloaded_capsule_background(p, shown, cr); }
                base_exact.unwrap_or(false)
            }
        }
        (w::CoverStatus::Loading, _) | (w::CoverStatus::Ready, None) => {
            let retained = meta.and_then(|m| {
                resident_cover_cache(ui).lookup_live_for_request(
                    ui.ctx(), m.resident_key(), urls, request_size * ui.pixels_per_point(),
                )
            });
            if let Some(retained) = retained {
                if retained.opacity < 1.0 {
                    let base_exact = retained.base
                        .and_then(|(old, exact)| paint_retained(old, exact, 1.0).then_some(exact));
                    if base_exact.is_none() { paint_unloaded_capsule_background(p, shown, cr); }
                    if paint_retained(retained.art, retained.exact, retained.opacity) {
                        resident = true;
                        true
                    } else {
                        base_exact.unwrap_or(false)
                    }
                } else if paint_retained(retained.art, retained.exact, 1.0) {
                    resident = true;
                    retained.exact
                } else {
                    paint_unloaded_capsule_background(p, shown, cr);
                    false
                }
            } else {
                // Cold frame 1 Loading: clean dark matte ONLY — never flash white title text!
                paint_unloaded_capsule_background(p, shown, cr);
                false
            }
        }
        (w::CoverStatus::Missing, _) => {
            let retained=meta.and_then(|m|resident_cover_cache(ui).retain_other_bucket(
                ui.ctx(),m.resident_key(),urls,request_size*ui.pixels_per_point()));
            if let Some(art)=retained && paint_retained(art,true,1.0){
                // The older size is still real, current-source decoded art.
                // Record the actual available cover as Ready, not fake Pending.
                status=w::CoverStatus::Ready;
                resident=true;
                true
            }else{
                if let Some(m)=meta{resident_cover_cache(ui).remove(m.resident_key());}
                paint_unloaded_capsule_background(p,shown,cr);
                placeholder(p,shown);
                false
            }
        }
    };

    if let Some(probe) = probe {
        probe.record(p, status, resident);
    }

    // 4. Match the lighter edge of stable Odin poster art without
    // changing default/animation/placeholder edges on other calls.
    let width = (1.0 * s).max(1.0);
    let quiet_idle_portrait = matches!(treatment,
        CapsuleArtTreatment::OdinHomeIdle | CapsuleArtTreatment::OdinLibraryIdle |
        CapsuleArtTreatment::OdinLibraryMeasuredIdle);
    let quiet_ppp = (quiet_idle_portrait && exact_loaded).then(|| ui.ctx().pixels_per_point())
        .filter(|p| p.is_finite() && *p > 0.0);
    let edge = if let Some(ppp) = quiet_ppp {
        Stroke::new(width.min(1.0 / ppp), Color32::from_rgba_unmultiplied(6, 10, 14, 46))
    } else {
        capsule_default_keyline(width)
    };
    p.rect_stroke(shown, cr, edge, StrokeKind::Inside);

    // 5. Diagonal light sheen on focus entry (suppressed under reduced motion).
    if hit.focused && !reduced_motion && style.sheen_e.is_finite() {
        paint::sheen(p, shown, style.sheen_e);
    }

    // 6. Optional explicit 4-stage `.FocusRing`.
    if let Some(sample) = style.ring_sample {
        sp_focus_frame(p, shown, SpMetrics::RADIUS_SM * s, s, sample);
    }

    shown
}

pub(crate) use super::tab_band_paint::{SpTabAddon, SpTabItem};
use super::tab_band_paint::SpTabStyle;

/// SteamOS centered horizontal tab strip flanked by vector `[LB]` / `[RB]` badges (`mod 62645`):
/// - Renders `[LB]  [Tab 0]  [Tab 1]  ...  [RB]` centered horizontally inside `rect`
///   using `glyphs::paint_glyph(..., GlyphStyle::TabFlank, s)`.
/// - `12px` Bold uppercase (`SpTypography::TAB_LABEL`), `0.5px` tracking, `2px` radius (`SpMetrics::RADIUS_SM`).
/// - Idle: transparent fill + `#8b929a` ink; Selected (unfocused): `SpPalette::SURFACE_TRANSLUCENT_15` fill +
///   `#ffffff` ink; Focused: `#ffffff` fill + `#0e141b` ink + subtle drop shadow, calling `focus.hide_ring()`.
/// - Registers each tab via `focus.item(ui, tab.id, hit_rect, clip, Place::Page)` with `>= 44px` hit target.
/// - Returns `Some(index)` if a tab was activated this frame.
/// Live caller in M2: `steam_ui::home::draw`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sp_tab_bar(
    ui: &Ui,
    focus: &mut Focus,
    rect: Rect,
    clip: Rect,
    tabs: &[SpTabItem<'_>],
    active_idx: usize,
    family: GlyphFamily,
    scale: f32,
) -> Option<usize> {
    sp_tab_bar_with_addon(ui, focus, rect, clip, tabs, active_idx, family, scale, None)
}

/// Library-only presentation from the measured Odin category strip. Keep
/// standard tabs unchanged on Home, Settings and other pages.
#[allow(clippy::too_many_arguments)]
pub(super) fn sp_library_tab_bar(
    ui: &Ui,
    focus: &mut Focus,
    rect: Rect,
    clip: Rect,
    tabs: &[SpTabItem<'_>],
    active_idx: usize,
    family: GlyphFamily,
    scale: f32,
) -> Option<usize> {
    sp_tab_bar_impl(ui, focus, rect, clip, tabs, active_idx, family, scale, None, SpTabStyle::Library)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sp_tab_bar_with_addon(
    ui: &Ui,
    focus: &mut Focus,
    rect: Rect,
    clip: Rect,
    tabs: &[SpTabItem<'_>],
    active_idx: usize,
    family: GlyphFamily,
    scale: f32,
    addon: Option<SpTabAddon>,
) -> Option<usize> {
    sp_tab_bar_impl(ui, focus, rect, clip, tabs, active_idx, family, scale, addon, SpTabStyle::Standard)
}

#[allow(clippy::too_many_arguments)]
fn sp_tab_bar_impl(
    ui: &Ui,
    focus: &mut Focus,
    rect: Rect,
    clip: Rect,
    tabs: &[SpTabItem<'_>],
    active_idx: usize,
    family: GlyphFamily,
    scale: f32,
    addon: Option<SpTabAddon>,
    style: SpTabStyle,
) -> Option<usize> {
    let mut activated = None;
    super::tab_band_paint::paint_tab_bar_in_viewport(
        ui.painter(), rect, clip, tabs, active_idx, family, scale, addon, style,
        is_high_contrast_ctx(ui.ctx()),
        [SteamGlyph::from_press(Press::Lb, family), SteamGlyph::from_press(Press::Rb, family)],
        |idx, hit_rect, clipped| {
            let hit = focus.item(ui, tabs[idx].id, hit_rect, clipped, Place::Page);
            if hit.activated {
                activated = Some(idx);
            }
            if let Some(resp) = hit.response {
                resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            }
            if hit.focused {
                focus.hide_ring();
            }
            super::tab_band_paint::TabState { focused: hit.focused, glow: hit.glow }
        },
    );
    activated
}

/// Unified SteamOS slide-over drawer shell (`mod 18831 .Menu`; reused by M3 Filter Drawer & M4 QAM):
/// - Paints dimmed scrim (`SpPalette::BAR_TRANSLUCENT_BG` scaled by `extent`) across `bounds`.
/// - Slides a `width`-wide panel from the left (`!from_right`) or right (`from_right`) edge of `bounds`.
/// - Fills panel with `bg` + `1px` `SpPalette::GREYNEUTRAL_8` inner edge hairline.
/// - Handles panel & outside-scrim pointer click interactions.
/// - Returns `(panel_rect, dismissed_outside)`.
/// Live caller in M2: `steam_ui::main_menu::draw`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sp_slide_drawer(
    ui: &Ui,
    bounds: Rect,
    from_right: bool,
    width: f32,
    extent: f32,
    bg: Color32,
    key: &str,
    scale: f32,
) -> (Rect, bool) {
    sp_slide_drawer_with_scrim(ui, bounds, from_right, width, extent, bg, key, scale,
        paint_standard_drawer_scrim)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn sp_slide_drawer_with_scrim(
    ui: &Ui,
    bounds: Rect,
    from_right: bool,
    width: f32,
    extent: f32,
    bg: Color32,
    key: &str,
    scale: f32,
    paint_scrim: fn(&Painter, Rect, f32),
) -> (Rect, bool) {
    if !rect_is_finite(bounds) || !width.is_finite() || width <= 0.0 || !extent.is_finite() {
        return (Rect::from_min_size(sanitize_rect(bounds).min, Vec2::ZERO), false);
    }
    let s = sanitize_scale(scale);
    let e = extent.clamp(0.0, 1.0);
    let w = width.min(bounds.width());

    let (panel, outside) = if from_right {
        let panel = Rect::from_min_size(
            pos2(bounds.right() - w * e, bounds.top()),
            vec2(w, bounds.height()),
        );
        let outside = Rect::from_min_max(
            bounds.min,
            pos2(panel.left().min(bounds.right()), bounds.bottom()),
        );
        (panel, outside)
    } else {
        let panel = Rect::from_min_size(
            pos2(bounds.left() - w * (1.0 - e), bounds.top()),
            vec2(w, bounds.height()),
        );
        let outside = Rect::from_min_max(
            pos2(panel.right().max(bounds.left()), bounds.top()),
            bounds.max,
        );
        (panel, outside)
    };

    let p = ui.painter().with_clip_rect(bounds);
    paint_scrim(&p, bounds, e);

    let visible = panel.intersect(bounds);
    if rect_is_finite(panel) && visible.is_positive() {
        p.rect_filled(panel, CornerRadius::ZERO, bg);
        let edge_x = if from_right { panel.left() } else { panel.right() };
        p.vline(
            edge_x,
            panel.y_range(),
            Stroke::new((1.0 * s).max(1.0), SpPalette::GREYNEUTRAL_8),
        );
        ui.interact(visible, Id::unique((key, "sp-drawer-panel")), Sense::click());
    }

    let dismissed_outside = outside.is_positive()
        && ui
            .interact(outside, Id::unique((key, "sp-drawer-outside")), Sense::click())
            .clicked();

    (panel, dismissed_outside)
}

pub(super) fn paint_standard_drawer_scrim(p: &Painter, bounds: Rect, extent: f32) {
    let fill = SpPalette::BAR_TRANSLUCENT_BG;
    let alpha = (f32::from(fill.a()) * extent).round() as u8;
    if alpha > 0 {
        p.rect_filled(
            bounds,
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(fill.r(), fill.g(), fill.b(), alpha),
        );
    }
}

/// Paint smooth top/bottom vertical scroll fades inside `viewport` when `content_h > viewport.height()`.
/// Live callers in M2: `steam_ui::main_menu::draw`, `menu::paint_vertical_scroll_fades`.
pub(crate) fn sp_scroll_fades(
    p: &Painter,
    viewport: Rect,
    scroll_pos: f32,
    content_h: f32,
    bg: Color32,
    scale: f32,
) {
    if !rect_is_finite(viewport)
        || !scroll_pos.is_finite()
        || !content_h.is_finite()
        || bg.a() == 0
    {
        return;
    }
    let s = sanitize_scale(scale);
    let max_scroll = (content_h - viewport.height()).max(0.0);
    if max_scroll <= 1.0 {
        return;
    }
    let fade_h = (20.0 * s).min(viewport.height() * 0.25);
    if !fade_h.is_finite() || fade_h <= 0.0 {
        return;
    }
    if scroll_pos > 1.0 {
        let top_rect = Rect::from_min_max(viewport.min, pos2(viewport.right(), viewport.top() + fade_h));
        w::gradient(p, top_rect, bg, Color32::TRANSPARENT, false);
    }
    if scroll_pos < max_scroll - 1.0 {
        let bottom_rect = Rect::from_min_max(
            pos2(viewport.left(), viewport.bottom() - fade_h),
            viewport.max,
        );
        w::gradient(p, bottom_rect, Color32::TRANSPARENT, bg, false);
    }
}

#[inline]
fn empty_hit() -> Hit {
    Hit {
        focused: false,
        activated: false,
        glow: 0.0,
        response: None,
    }
}

fn layout_single_line(
    p: &Painter,
    text: &str,
    font: FontId,
    color: Color32,
    max_w: f32,
) -> Option<Arc<Galley>> {
    if text.is_empty() {
        return None;
    }
    let width = if max_w.is_finite() { max_w.max(1.0) } else { 1.0 };
    let mut job = LayoutJob::simple(text.to_owned(), font, color, width);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    Some(p.layout_job(job))
}

fn layout_dropdown_option(
    p: &Painter,
    text: &str,
    font: FontId,
    color: Color32,
    max_w: f32,
    max_rows: usize,
) -> Option<Arc<Galley>> {
    if text.is_empty() {
        return None;
    }
    let width = if max_w.is_finite() { max_w.max(1.0) } else { 1.0 };
    let rows = max_rows.max(1);
    let mut job = LayoutJob::simple(text.to_owned(), font, color, width);
    job.wrap.max_rows = rows;
    job.wrap.break_anywhere = rows == 1;
    job.wrap.overflow_character = Some('…');
    Some(p.layout_job(job))
}

fn paint_row_titles(
    p: &Painter,
    bounds: Rect,
    title: &str,
    subtitle: Option<&str>,
    colors: (Color32, Color32),
    s: f32,
) {
    paint::qa_record_control(p, bounds, title);
    let (title_color, sub_color) = colors;
    let avail_w = bounds.width().max(1.0);
    let title_galley = layout_single_line(
        p,
        title,
        w::font_medium(SpTypography::FIELD_LABEL * s),
        title_color,
        avail_w,
    );
    let sub_galley = subtitle
        .filter(|sub| !sub.is_empty())
        .and_then(|sub| {
            layout_single_line(p, sub, w::font(SpTypography::FIELD_DESC * s), sub_color, avail_w)
        });
    // Classic toggle and picker-opening action rows already reserve the control's
    // column. Prefer the entire label when it fits the existing row height; never
    // take space from a subtitle or enlarge what the user can activate.
    let title_galley = title_galley.map(|one| {
        let reserved = sub_galley.as_ref().map_or(0.0, |sub| sub.size().y + 2.0 * s);
        let room = bounds.height() - reserved;
        if one.elided && one.size().y * 2.0 <= room
            && let Some(two) = layout_dropdown_option(
                p, title, w::font_medium(SpTypography::FIELD_LABEL * s), title_color, avail_w, 2,
            )
            && two.rows.len() == 2 && two.size().y <= room && two.size().x <= avail_w
        {
            return two;
        }
        one
    });
    match (title_galley, sub_galley) {
        (Some(tg), Some(sg)) => {
            let gap = 2.0 * s;
            let title_h = tg.size().y;
            let total_h = title_h + gap + sg.size().y;
            let top_y = bounds.center().y - total_h * 0.5;
            p.galley(pos2(bounds.left(), top_y), tg, title_color);
            p.galley(pos2(bounds.left(), top_y + title_h + gap), sg, sub_color);
        }
        (Some(tg), None) => {
            let g_pos = Align2::LEFT_CENTER
                .anchor_size(pos2(bounds.left(), bounds.center().y), tg.size())
                .min;
            p.galley(g_pos, tg, title_color);
        }
        (None, Some(sg)) => {
            let g_pos = Align2::LEFT_CENTER
                .anchor_size(pos2(bounds.left(), bounds.center().y), sg.size())
                .min;
            p.galley(g_pos, sg, sub_color);
        }
        (None, None) => {}
    }
}

/// Paint a smooth 2-stop radial viewport backdrop (`center_color` at normalized `center_uv`
/// fading to `edge_color`), collapsing to flat `center_color` when `high_contrast` is true.
/// Live callers: `steam_ui::library::draw` (`#060a0e -> #0e141b` at `(0.0, 0.0)`),
/// `screens::downloads` (`GLASS_RADIAL_CENTER -> GLASS_RADIAL_EDGE` at `(0.45, 0.35)`).
pub(crate) fn sp_radial_backdrop(
    p: &Painter,
    rect: Rect,
    center_color: Color32,
    edge_color: Color32,
    center_uv: (f32, f32),
    high_contrast: bool,
) {
    if !rect_is_finite(rect) {
        return;
    }
    if high_contrast {
        p.rect_filled(rect, CornerRadius::ZERO, center_color);
        return;
    }

    p.rect_filled(rect, CornerRadius::ZERO, edge_color);

    let u = if center_uv.0.is_finite() {
        center_uv.0.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let v = if center_uv.1.is_finite() {
        center_uv.1.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let center = pos2(rect.left() + rect.width() * u, rect.top() + rect.height() * v);
    let max_dx = (center.x - rect.left()).max(rect.right() - center.x);
    let max_dy = (center.y - rect.top()).max(rect.bottom() - center.y);
    let radius_px = max_dx.hypot(max_dy);
    if !radius_px.is_finite() || radius_px <= 0.0 {
        return;
    }

    const SEGMENTS: usize = 48;
    let mut mesh = egui::Mesh::default();
    mesh.vertices.reserve(SEGMENTS + 1);
    mesh.indices.reserve(SEGMENTS * 3);
    mesh.colored_vertex(center, center_color);
    let step = std::f32::consts::TAU / SEGMENTS as f32;
    for i in 0..SEGMENTS {
        let (sin, cos) = (i as f32 * step).sin_cos();
        mesh.colored_vertex(center + vec2(cos, sin) * radius_px, edge_color);
    }
    for i in 1..SEGMENTS as u32 {
        mesh.add_triangle(0, i, i + 1);
    }
    mesh.add_triangle(0, SEGMENTS as u32, 1);

    let clipped = p.with_clip_rect(rect.intersect(p.clip_rect()));
    clipped.add(mesh);
}

/// Paint a smooth 2-stop horizontal linear gradient clipped to `rect` with `rounding`.
/// Live callers: `sp_button` (`PlayGreen`, `InstallBlue`), `steam_ui::game_menus::draw_properties`
/// (left-rail `.Active` / `:focus` blue fade).
pub(crate) fn sp_horizontal_gradient(
    p: &Painter,
    rect: Rect,
    rounding: CornerRadius,
    left_color: Color32,
    right_color: Color32,
) {
    if !rect_is_finite(rect) || (left_color.a() == 0 && right_color.a() == 0) {
        return;
    }
    let clipped = p.with_clip_rect(rect.intersect(p.clip_rect()));
    if rounding == CornerRadius::ZERO {
        let mut mesh = egui::Mesh::default();
        mesh.vertices.reserve(4);
        mesh.indices.reserve(6);
        mesh.colored_vertex(rect.left_top(), left_color);
        mesh.colored_vertex(rect.right_top(), right_color);
        mesh.colored_vertex(rect.right_bottom(), right_color);
        mesh.colored_vertex(rect.left_bottom(), left_color);
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        clipped.add(mesh);
        return;
    }

    fn push_arc(pts: &mut Vec<Pos2>, center: Pos2, radius: f32, start_angle: f32, end_angle: f32) {
        const ARC_STEPS: usize = 4;
        if radius <= 0.0 {
            pts.push(center);
            return;
        }
        for i in 0..=ARC_STEPS {
            let frac = i as f32 / ARC_STEPS as f32;
            let angle = start_angle + (end_angle - start_angle) * frac;
            let (sin, cos) = angle.sin_cos();
            pts.push(center + vec2(cos, sin) * radius);
        }
    }

    let max_r = (rect.width() * 0.5).min(rect.height() * 0.5);
    let r_nw = f32::from(rounding.nw).min(max_r);
    let r_ne = f32::from(rounding.ne).min(max_r);
    let r_se = f32::from(rounding.se).min(max_r);
    let r_sw = f32::from(rounding.sw).min(max_r);

    let mut ring: Vec<Pos2> = Vec::with_capacity(20);
    let pi = std::f32::consts::PI;
    let half_pi = std::f32::consts::FRAC_PI_2;
    push_arc(&mut ring, pos2(rect.left() + r_nw, rect.top() + r_nw), r_nw, pi, 1.5 * pi);
    push_arc(&mut ring, pos2(rect.right() - r_ne, rect.top() + r_ne), r_ne, -half_pi, 0.0);
    push_arc(&mut ring, pos2(rect.right() - r_se, rect.bottom() - r_se), r_se, 0.0, half_pi);
    push_arc(&mut ring, pos2(rect.left() + r_sw, rect.bottom() - r_sw), r_sw, half_pi, pi);

    let width = rect.width();
    let color_at_x = |x: f32| -> Color32 {
        let t = ((x - rect.left()) / width).clamp(0.0, 1.0);
        w::mix(left_color, right_color, if t.is_finite() { t } else { 0.0 })
    };

    let center = rect.center();
    let mut mesh = egui::Mesh::default();
    mesh.vertices.reserve(ring.len() + 1);
    mesh.indices.reserve(ring.len() * 3);
    mesh.colored_vertex(center, color_at_x(center.x));
    for &pt in &ring {
        mesh.colored_vertex(pt, color_at_x(pt.x));
    }
    let count = ring.len() as u32;
    for i in 1..count {
        mesh.add_triangle(0, i, i + 1);
    }
    if count >= 2 {
        mesh.add_triangle(0, count, 1);
    }
    clipped.add(mesh);
}

/// Visual variant for [`sp_button`] (`mod 44658` / `mod 96821`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpButtonKind {
    /// Installed Play / Resume CTA (`#70d61d -> #01a75b` horizontal gradient).
    PlayGreen,
    /// Install / Update CTA (`#47bfff -> #1a44c2` horizontal gradient).
    InstallBlue,
    /// Standard SteamOS flat neutral button (`#2d323d` idle, `#ffffff/#0e141b` focused).
    Neutral,
    /// Destructive action button (`Uninstall` / running-game `Stop`, `#de3618` white ink on focus).
    Danger,
    /// `48×48px` icon-only square (`rgba(172,178,201,0.141)` idle, `#ffffff/#0e141b` focused, `2px` radius).
    IconSquare,
}

const DIALOG_PRESS_SECS: f64 = 0.04;

#[derive(Clone, Copy, Default)]
struct DialogPressMotion {
    held: bool,
    from: f32,
    since: f64,
    pulse_at: Option<f64>,
}

fn control_window_progress(since: f64, now: f64, duration: f64) -> Option<f32> {
    if !now.is_finite() || !since.is_finite() || now < since {
        return None;
    }
    // Test the same f32 sample consumed by the painter. At a decimal deadline
    // such as 1.10s + 40ms, f64 addition can otherwise arm one idle frame
    // even though the visual amount has already rounded to its endpoint.
    let progress = ((now - since) / duration) as f32;
    (0.0..1.0).contains(&progress).then_some(progress)
}

impl DialogPressMotion {
    fn held_strength(self, now: f64) -> f32 {
        let target = f32::from(u8::from(self.held));
        control_window_progress(self.since, now, DIALOG_PRESS_SECS)
            .filter(|_| self.from != target)
            .map_or(target, |t| ui_motion::lerp(self.from, target, ui_motion::css_ease_out(t)))
    }

    fn advance(&mut self, held: bool, activated: bool, now: f64) -> (f32, bool) {
        if !now.is_finite() || now < self.since {
            *self = Self::default();
            return (f32::from(u8::from(held || activated)), false);
        }
        // An A/keyboard edge (or a quick pointer tap between frames) has no
        // held frame. Show it immediately and decay in the same finite window.
        if activated && !held && !self.held {
            self.pulse_at = Some(now);
        }
        if held != self.held {
            self.from = self.held_strength(now);
            self.since = now;
            self.held = held;
        }
        let pulse = self.pulse_at.and_then(|at| control_window_progress(at, now, DIALOG_PRESS_SECS));
        if pulse.is_none() {
            self.pulse_at = None;
        }
        let transitioning = self.from != f32::from(u8::from(self.held))
            && control_window_progress(self.since, now, DIALOG_PRESS_SECS).is_some();
        let strength = self.held_strength(now).max(pulse.map_or(0.0, |t| 1.0 - ui_motion::css_ease_out(t)));
        (strength, transitioning || pulse.is_some())
    }
}

fn dialog_press_strength(ui: &Ui, id: Id, hit: &Hit, rect: Rect, clip: Rect) -> f32 {
    let ctx = ui.ctx();
    let key = id.with("sp-dialog-press");
    let visible = ui.is_enabled() && ui.opacity() >= 0.99
        && rect.intersect(clip).intersect(ui.clip_rect()).is_positive()
        && super::super::handoff::focused(ctx);
    let held = hit.response.as_ref().is_some_and(|r| r.is_pointer_button_down_on())
        && ui.input(|i| i.pointer.primary_down());
    if !visible || paint::is_reduced_motion_ctx(ctx) {
        ctx.data_mut(|data| { data.remove::<DialogPressMotion>(key); });
        // A reduced-motion pointer may show the held color state, but no
        // synthetic one-frame pulse needs a timer to clear it.
        return f32::from(u8::from(visible && held));
    }
    let now = ui.input(|i| i.time);
    let (strength, animating) = ctx.data_mut(|data| {
        let Some(mut motion) = data.get_temp::<DialogPressMotion>(key).or_else(|| {
            (held || hit.activated).then_some(DialogPressMotion::default())
        }) else { return (0.0, false); };
        let sample = motion.advance(held, hit.activated, now);
        if held || sample.1 {
            data.insert_temp(key, motion);
        } else {
            data.remove::<DialogPressMotion>(key);
        }
        sample
    });
    if animating {
        ctx.request_repaint_after(std::time::Duration::from_millis(12));
    }
    strength
}

fn dialog_color_mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let channel = |a: u8, b: u8| ui_motion::lerp(f32::from(a), f32::from(b), t).round() as u8;
    Color32::from_rgba_premultiplied(channel(a.r(), b.r()), channel(a.g(), b.g()), channel(a.b(), b.b()), channel(a.a(), b.a()))
}

/// SteamOS gamepad-native button (`2px` radius, focus inversion/glow, optional `0.0..=1.0` progress fill).
/// Registers `focus.item(ui, id, rect, clip, Place::Page)` and calls `focus.hide_ring()` when focused.
/// Live callers: `steam_ui::detail::draw`, `steam_ui::library::draw`, `steam_ui::game_menus`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sp_button(
    ui: &Ui,
    focus: &mut Focus,
    id: Id,
    rect: Rect,
    clip: Rect,
    icon: Option<&str>,
    label: &str,
    kind: SpButtonKind,
    progress: Option<f32>,
    scale: f32,
) -> Hit {
    sp_button_with_hit_floor(ui, focus, id, rect, clip, icon, label, kind, progress,
        scale, paint::MIN_HIT_TARGET_PX)
}

/// Same button painter and Focus registration; only the calibrated Detail
/// action row provides its physical hit floor already converted to points.
/// The ordinary public entry above retains precisely its old logical floor.
#[allow(clippy::too_many_arguments)]
pub(super) fn sp_button_with_hit_floor(
    ui: &Ui,
    focus: &mut Focus,
    id: Id,
    rect: Rect,
    clip: Rect,
    icon: Option<&str>,
    label: &str,
    kind: SpButtonKind,
    progress: Option<f32>,
    scale: f32,
    min_hit_points: f32,
) -> Hit {
    sp_button_paint(ui, focus, id, rect, clip, icon, label, kind, progress, scale,
        ButtonTarget::Floor(min_hit_points), 1.0)
}

/// Keep the existing native button and action icon geometry with independent
/// text sizing for surfaces whose text percentage does not change UI scale.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sp_button_with_text_scale(
    ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect,
    icon: Option<&str>, label: &str, kind: SpButtonKind, scale: f32, text_factor: f32,
) -> Hit {
    sp_button_paint(ui, focus, id, rect, clip, icon, label, kind, None, scale,
        ButtonTarget::Floor(paint::MIN_HIT_TARGET_PX), text_factor)
}

// Ordinary buttons keep their existing hit floor. Only the Standard modal's
// Cancel opts into exact current geometry and primary-release ownership.
enum ButtonTarget {
    Floor(f32),
    TerminalUp(Rect),
}

#[allow(clippy::too_many_arguments)]
pub(super) fn sp_modal_cancel(
    ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, target: Rect, clip: Rect,
    label: &str, scale: f32,
) -> Hit {
    sp_button_paint(ui, focus, id, rect, clip, None, label, SpButtonKind::Neutral, None,
        scale, ButtonTarget::TerminalUp(target), 1.0)
}

#[allow(clippy::too_many_arguments)]
fn sp_button_paint(
    ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect, icon: Option<&str>,
    label: &str, kind: SpButtonKind, progress: Option<f32>, scale: f32,
    target: ButtonTarget, text_factor: f32,
) -> Hit {
    if !rect_is_finite(rect) {
        return empty_hit();
    }
    let s = sanitize_scale(scale);
    let mut hit = match target {
        ButtonTarget::TerminalUp(target) => focus.item_with_terminal_up(ui, id, target, clip, Place::Page),
        ButtonTarget::Floor(points) => {
            let min = if points.is_finite() && points > 0.0 { points } else { paint::MIN_HIT_TARGET_PX };
            let hit_rect = Rect::from_center_size(rect.center(), vec2(rect.width().max(min), rect.height().max(min)));
            focus.item(ui, id, hit_rect, clip, Place::Page)
        }
    };
    if let Some(resp) = hit.response.take() {
        hit.response = Some(resp.on_hover_cursor(egui::CursorIcon::PointingHand));
    }

    let p = ui.painter();
    paint::qa_record_control(p, rect.intersect(clip), label);
    let high_contrast = is_high_contrast_ctx(ui.ctx());
    let active = dialog_press_strength(ui, id, &hit, rect, clip);
    let visual_scale = if high_contrast && !paint::is_reduced_motion_ctx(ui.ctx()) {
        ui_motion::lerp(1.0, 0.9, active)
    } else { 1.0 };
    // Only the painting shrinks: input, navigation and QA keep the original bounds.
    let rect = Rect::from_center_size(rect.center(), rect.size() * visual_scale);
    let s = s * visual_scale;
    let cr = corner_radius(SpMetrics::RADIUS_SM * s);
    let pressed_bg = if high_contrast { Color32::WHITE } else { Color32::from_rgb(0x39, 0x3f, 0x49) };
    let bg = |color| dialog_color_mix(color, pressed_bg, active);

    if hit.focused {
        focus.hide_ring();
    }
    if hit.focused || active > 0.0 {
        let drop = Shadow {
            offset: [0, (ui_motion::lerp(3.0, 1.0, active) * s).clamp(0.0, 127.0) as i8],
            blur: (ui_motion::lerp(12.0, 4.0, active) * s).clamp(1.0, 255.0) as u8,
            spread: 0,
            color: dialog_color_mix(
                if hit.focused { SpPalette::SHADOW_SUBTLE } else { Color32::TRANSPARENT },
                Color32::from_black_alpha(153),
                active,
            ),
        };
        p.add(drop.as_shape(rect, cr));
    }

    let has_progress = progress.is_some();
    let ink = if let Some(raw_frac) = progress {
        let frac = if raw_frac.is_finite() {
            raw_frac.clamp(0.0, 1.0)
        } else {
            0.0
        };
        p.rect_filled(rect, cr, bg(SpPalette::GREYNEUTRAL_6));
        if frac > 0.001 {
            let done = Rect::from_min_size(rect.min, vec2(rect.width() * frac, rect.height()));
            let fill_col = match kind {
                SpButtonKind::PlayGreen => SpPalette::PLAY_GREEN,
                SpButtonKind::Danger => SpPalette::DESTRUCTIVE_RED,
                _ => SpPalette::BLUE_8,
            };
            let prog_p = p.with_clip_rect(done.intersect(p.clip_rect()));
            prog_p.rect_filled(rect, cr, fill_col);
        }
        SpPalette::HIGH_EMPHASIS
    } else {
        match kind {
            SpButtonKind::PlayGreen => {
                sp_horizontal_gradient(
                    p,
                    rect,
                    cr,
                    dialog_color_mix(SpPalette::PLAY_GRADIENT_START, if high_contrast { pressed_bg } else { Color32::from_rgb(138, 195, 41) }, active),
                    dialog_color_mix(SpPalette::PLAY_GRADIENT_END, if high_contrast { pressed_bg } else { Color32::from_rgb(74, 122, 22) }, active),
                );
                if hit.focused && active < 1.0 {
                    p.rect_filled(rect, cr, Color32::from_white_alpha((28.0 * (1.0 - active)).round() as u8));
                }
                SpPalette::HIGH_EMPHASIS
            }
            SpButtonKind::InstallBlue => {
                sp_horizontal_gradient(
                    p,
                    rect,
                    cr,
                    dialog_color_mix(SpPalette::INSTALL_GRADIENT_START, if high_contrast { pressed_bg } else { SpPalette::INSTALL_GRADIENT_END }, active),
                    dialog_color_mix(SpPalette::INSTALL_GRADIENT_END, pressed_bg, active * if high_contrast { 1.0 } else { 0.25 }),
                );
                if hit.focused && active < 1.0 {
                    p.rect_filled(rect, cr, Color32::from_white_alpha((28.0 * (1.0 - active)).round() as u8));
                }
                SpPalette::HIGH_EMPHASIS
            }
            SpButtonKind::Neutral => {
                if hit.focused {
                    p.rect_filled(rect, cr, bg(SpPalette::FOCUS_BG));
                    dialog_color_mix(SpPalette::FOCUS_INK, SpPalette::HIGH_EMPHASIS, active)
                } else {
                    p.rect_filled(rect, cr, bg(SpPalette::GREYNEUTRAL_7));
                    SpPalette::HIGH_EMPHASIS
                }
            }
            SpButtonKind::Danger => {
                let danger_bg = |color| dialog_color_mix(color, if high_contrast { pressed_bg } else { Color32::from_rgb(162, 40, 20) }, active);
                if hit.focused {
                    p.rect_filled(rect, cr, danger_bg(SpPalette::DESTRUCTIVE_RED));
                    SpPalette::HIGH_EMPHASIS
                } else {
                    p.rect_filled(rect, cr, danger_bg(SpPalette::GREYNEUTRAL_7));
                    p.rect_stroke(
                        rect,
                        cr,
                        Stroke::new((1.0 * s).max(1.0), SpPalette::DESTRUCTIVE_RED.gamma_multiply(0.55)),
                        StrokeKind::Inside,
                    );
                    SpPalette::HIGH_EMPHASIS
                }
            }
            SpButtonKind::IconSquare => {
                if hit.focused {
                    p.rect_filled(rect, cr, bg(SpPalette::FOCUS_BG));
                    dialog_color_mix(SpPalette::FOCUS_INK, SpPalette::HIGH_EMPHASIS, active)
                } else {
                    p.rect_filled(rect, cr, bg(SpPalette::ICON_BTN_BG));
                    SpPalette::FIELD_LABEL
                }
            }
        }
    };
    let ink = if high_contrast { dialog_color_mix(ink, Color32::BLACK, active) } else { ink };

    if hit.focused {
        let needs_white_outline = has_progress
            || matches!(
                kind,
                SpButtonKind::PlayGreen | SpButtonKind::InstallBlue | SpButtonKind::Danger
            );
        if needs_white_outline {
            p.rect_stroke(
                rect.expand(1.5 * s),
                cr,
                Stroke::new((2.0 * s).max(1.5), SpPalette::FOCUS_BG),
                StrokeKind::Outside,
            );
        } else if high_contrast {
            p.rect_stroke(
                rect.expand(1.5 * s),
                cr,
                Stroke::new((2.0 * s).max(1.5), SpPalette::BLUE_8),
                StrokeKind::Outside,
            );
        }
    }

    let btn_p = p.with_clip_rect(rect.intersect(p.clip_rect()));
    let icon_str = icon.filter(|i| !i.is_empty());

    if kind == SpButtonKind::IconSquare {
        if let Some(ic) = icon_str {
            let g = p.layout_no_wrap(ic.to_owned(), w::font(20.0 * s), ink);
            let pos = Align2::CENTER_CENTER.anchor_size(rect.center(), g.size()).min;
            btn_p.galley(pos, g, ink);
        } else if let Some(lg) = layout_single_line(
            p,
            label,
            w::font_bold(SpTypography::FIELD_LABEL * s * text_factor),
            ink,
            (rect.width() - 8.0 * s).max(1.0),
        ) {
            let pos = Align2::CENTER_CENTER.anchor_size(rect.center(), lg.size()).min;
            btn_p.galley(pos, lg, ink);
        }
        return hit;
    }

    let is_cta = matches!(kind, SpButtonKind::PlayGreen | SpButtonKind::InstallBlue);
    let pad_x = 14.0 * s;
    let gap = 8.0 * s;
    let icon_size = if is_cta {
        18.0 * s
    } else if label.is_empty() {
        20.0 * s
    } else {
        16.0 * s
    };
    let icon_galley = icon_str.map(|ic| p.layout_no_wrap(ic.to_owned(), w::font(icon_size), ink));
    let icon_w = icon_galley.as_ref().map_or(0.0, |g| g.size().x);
    let max_label_w = (rect.width() - pad_x * 2.0 - icon_w - if icon_w > 0.0 { gap } else { 0.0 }).max(1.0);
    let label_galley = if label.is_empty() {
        None
    } else if is_cta {
        let upper = label.to_uppercase();
        let mut job = LayoutJob::default();
        job.append(
            &upper,
            0.0,
            TextFormat {
                font_id: w::font_bold(SpTypography::PLAY_BUTTON * s * text_factor),
                extra_letter_spacing: 1.0 * s,
                color: ink,
                ..Default::default()
            },
        );
        job.wrap.max_width = max_label_w;
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        Some(p.layout_job(job))
    } else {
        layout_single_line(
            p,
            label,
            w::font_bold(SpTypography::FIELD_LABEL * s * text_factor),
            ink,
            max_label_w,
        )
    };
    let label_w = label_galley.as_ref().map_or(0.0, |g| g.size().x);
    let total_w = icon_w + label_w + if icon_w > 0.0 && label_w > 0.0 { gap } else { 0.0 };
    let mut cx = (rect.center().x - total_w * 0.5).max(rect.left() + pad_x);
    let cy = rect.center().y;
    if let Some(ig) = icon_galley {
        let pos = Align2::LEFT_CENTER.anchor_size(pos2(cx, cy), ig.size()).min;
        btn_p.galley(pos, ig, ink);
        cx += icon_w + if label_w > 0.0 { gap } else { 0.0 };
    }
    if let Some(lg) = label_galley {
        let pos = Align2::LEFT_CENTER.anchor_size(pos2(cx, cy), lg.size()).min;
        btn_p.galley(pos, lg, ink);
    }

    hit
}

/// Uppercase `12px` bold section heading (`SpPalette::LABEL_SUBTEXT`, `0.5px` tracking).
/// Live callers: `steam_ui::library::draw_filter_drawer`, `steam_ui::game_menus::draw_properties`.
pub(crate) fn sp_section_header(p: &Painter, rect: Rect, title: &str, scale: f32) {
    if !rect_is_finite(rect) || title.is_empty() {
        return;
    }
    let s = sanitize_scale(scale);
    let upper = title.to_uppercase();
    let mut job = LayoutJob::default();
    job.append(
        &upper,
        0.0,
        TextFormat {
            font_id: w::font_bold(SpTypography::FIELD_DESC * s),
            extra_letter_spacing: 0.5 * s,
            color: SpPalette::LABEL_SUBTEXT,
            ..Default::default()
        },
    );
    job.wrap.max_width = rect.width().max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    let galley = p.layout_job(job);
    let pos = Align2::LEFT_CENTER
        .anchor_size(pos2(rect.left(), rect.center().y), galley.size())
        .min;
    let clipped = p.with_clip_rect(rect.intersect(p.clip_rect()));
    clipped.galley(pos, galley, SpPalette::LABEL_SUBTEXT);
}

/// Flat `Field.Classic` action / navigation / value row (`1px` `FIELD_SEPARATOR` bottom hairline,
/// `#3d4450` focused highlight or `#de3618` when `danger && focused`, `focus.hide_ring()` when focused).
/// Live callers: `steam_ui::library::draw_filter_drawer`, `steam_ui::game_menus::draw_properties`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sp_row_action(
    ui: &Ui,
    focus: &mut Focus,
    id: Id,
    rect: Rect,
    clip: Rect,
    title: &str,
    subtitle: Option<&str>,
    value_label: Option<&str>,
    danger: bool,
    scale: f32,
) -> Hit {
    if !rect_is_finite(rect) {
        return empty_hit();
    }
    let s = sanitize_scale(scale);
    let hit_rect = Rect::from_center_size(
        rect.center(),
        vec2(
            rect.width().max(paint::MIN_HIT_TARGET_PX),
            rect.height().max(paint::MIN_HIT_TARGET_PX),
        ),
    );
    let mut hit = focus.item(ui, id, hit_rect, clip, Place::Page);
    if let Some(resp) = hit.response.take() {
        hit.response = Some(resp.on_hover_cursor(egui::CursorIcon::PointingHand));
    }

    let p = ui.painter();
    let cr = corner_radius(SpMetrics::RADIUS_SM * s);
    let high_contrast = is_high_contrast_ctx(ui.ctx());
    if hit.focused {
        focus.hide_ring();
        let bg = if danger {
            SpPalette::DESTRUCTIVE_RED
        } else {
            SpPalette::GREYNEUTRAL_8
        };
        p.rect_filled(rect, cr, bg);
        if high_contrast {
            p.rect_stroke(
                rect,
                cr,
                Stroke::new((2.0 * s).max(1.5), SpPalette::FOCUS_BG),
                StrokeKind::Inside,
            );
        }
    } else if hit.glow.is_finite() && hit.glow > 0.01 {
        p.rect_filled(
            rect,
            cr,
            SpPalette::GREYNEUTRAL_8.gamma_multiply(hit.glow.clamp(0.0, 1.0) * 0.45),
        );
    }

    p.line_segment(
        [pos2(rect.left(), rect.bottom()), pos2(rect.right(), rect.bottom())],
        Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_SEPARATOR),
    );

    let pad_x = 14.0 * s;
    let row_p = p.with_clip_rect(rect.intersect(p.clip_rect()));
    let mut right_reserved = 0.0_f32;
    if let Some(val) = value_label.filter(|v| !v.is_empty()) {
        let val_color = if hit.focused {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::GREYNEUTRAL_11
        };
        let max_val_w = ((rect.width() - pad_x * 2.0) * 0.45).max(1.0);
        if let Some(vg) = layout_single_line(
            p,
            val,
            w::font(SpTypography::ACTIVITY_META * s),
            val_color,
            max_val_w,
        ) {
            right_reserved = vg.size().x + 12.0 * s;
            let v_pos = Align2::RIGHT_CENTER
                .anchor_size(pos2(rect.right() - pad_x, rect.center().y), vg.size())
                .min;
            row_p.galley(v_pos, vg, val_color);
        }
    }

    let title_color = if hit.focused {
        SpPalette::HIGH_EMPHASIS
    } else if danger {
        SpPalette::DESTRUCTIVE_RED
    } else {
        SpPalette::FIELD_LABEL
    };
    let sub_color = if hit.focused {
        SpPalette::HIGH_EMPHASIS.gamma_multiply(0.85)
    } else {
        SpPalette::GREYNEUTRAL_11
    };
    let left_x = rect.left() + pad_x;
    let title_w = (rect.right() - pad_x - right_reserved - left_x).max(1.0);
    let title_bounds = Rect::from_min_size(pos2(left_x, rect.top()), vec2(title_w, rect.height()));
    paint_row_titles(&row_p, title_bounds, title, subtitle, (title_color, sub_color), s);

    hit
}

#[derive(Clone, Copy)]
struct ToggleMotion {
    enabled: bool,
    from: TogglePosition,
    started: f64,
}

impl ToggleMotion {
    fn settled(enabled: bool, now: f64) -> Self {
        Self { enabled, from: TogglePosition::endpoint(enabled), started: now }
    }

    fn sample(self, now: f64) -> (TogglePosition, bool) {
        let target = TogglePosition::endpoint(self.enabled);
        let elapsed = now - self.started;
        let duration = f64::from(SpMotion::TOGGLE_SECS);
        if self.from == target || !elapsed.is_finite() || elapsed < 0.0 || now >= self.started + duration {
            return (target, false);
        }
        let t = (elapsed / duration) as f32;
        let thumb = self.from.thumb + (target.thumb - self.from.thumb) * ui_motion::cubic_bezier_steam_toggle(t);
        let rail = ui_motion::lerp(self.from.rail, target.rail, ui_motion::css_ease_out(t));
        (TogglePosition { thumb: thumb.clamp(-0.25, 1.25), rail }, true)
    }

    fn advance(&mut self, enabled: bool, now: f64, moving: bool) -> (TogglePosition, bool) {
        if !moving || !now.is_finite() || now < self.started {
            *self = Self::settled(enabled, now);
        } else if self.enabled != enabled {
            let (from, _) = self.sample(now);
            *self = Self { enabled, from, started: now };
        }
        self.sample(now)
    }
}

/// Sample the one existing motion state without creating another focus or hit target.
/// A hidden/reopened owner must begin at its actual endpoint, not resume retired motion.
pub(crate) fn toggle_motion_sample(ctx: &egui::Context, id: Id, enabled: bool, moving: bool) -> (f32, f32) {
    let now = ctx.input(|i| i.time);
    let frame = ctx.cumulative_frame_nr();
    let moving = moving && !paint::is_reduced_motion_ctx(ctx) && super::super::handoff::focused(ctx);
    let (position, animating) = ctx.data_mut(|data| {
        let key = id.with("sp-toggle-css-owned");
        let mut motion = data.get_temp::<(u64, ToggleMotion)>(key)
            .filter(|(last, _)| frame >= *last && frame.saturating_sub(*last) <= 1)
            .map(|(_, state)| state).unwrap_or_else(|| ToggleMotion::settled(enabled, now));
        let sample = motion.advance(enabled, now, moving);
        data.insert_temp(key, (frame, motion));
        sample
    });
    if animating { ctx.request_repaint_after(std::time::Duration::from_millis(16)); }
    (position.thumb, position.rail)
}

// The painted row already supplies exact endpoints. Reconstructing a sufficient
// axis through center/size can shift it by an ULP and split a native press from
// its fill, logical focus, or strict QAM contact receipt.
fn toggle_hit_rect(rect: Rect) -> Rect {
    let floor = paint::MIN_HIT_TARGET_PX;
    let narrow = rect.width() < floor;
    let short = rect.height() < floor;
    if !narrow && !short {
        return rect;
    }
    let minimum = Rect::from_center_size(rect.center(), vec2(floor, floor));
    let mut hit = rect;
    if narrow {
        hit.min.x = minimum.min.x;
        hit.max.x = minimum.max.x;
    }
    if short {
        hit.min.y = minimum.min.y;
        hit.max.y = minimum.max.y;
    }
    hit
}

/// Flat `Field.Classic` toggle row pairing left `title`/`subtitle` with right `38×22px` [`sp_toggle`].
/// Live callers: `steam_ui::library::draw_filter_drawer`, `steam_ui::game_menus::draw_properties`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sp_row_toggle(
    ui: &Ui,
    focus: &mut Focus,
    id: Id,
    rect: Rect,
    clip: Rect,
    title: &str,
    subtitle: Option<&str>,
    enabled: bool,
    scale: f32,
) -> Hit {
    if !rect_is_finite(rect) {
        return empty_hit();
    }
    let s = sanitize_scale(scale);
    let hit_rect = toggle_hit_rect(rect);
    let mut hit = focus.item(ui, id, hit_rect, clip, Place::Page);
    if let Some(resp) = hit.response.take() {
        hit.response = Some(resp.on_hover_cursor(egui::CursorIcon::PointingHand));
    }

    let p = ui.painter();
    let cr = corner_radius(SpMetrics::RADIUS_SM * s);
    let high_contrast = is_high_contrast_ctx(ui.ctx());
    if hit.focused {
        focus.hide_ring();
        p.rect_filled(rect, cr, SpPalette::GREYNEUTRAL_8);
        if high_contrast {
            p.rect_stroke(
                rect,
                cr,
                Stroke::new((2.0 * s).max(1.5), SpPalette::FOCUS_BG),
                StrokeKind::Inside,
            );
        }
    } else if hit.glow.is_finite() && hit.glow > 0.01 {
        p.rect_filled(
            rect,
            cr,
            SpPalette::GREYNEUTRAL_8.gamma_multiply(hit.glow.clamp(0.0, 1.0) * 0.45),
        );
    }

    p.line_segment(
        [pos2(rect.left(), rect.bottom()), pos2(rect.right(), rect.bottom())],
        Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_SEPARATOR),
    );

    let pad_x = 14.0 * s;
    let inner = Rect::from_min_max(
        pos2(rect.left() + pad_x, rect.top()),
        pos2((rect.right() - pad_x).max(rect.left() + pad_x), rect.bottom()),
    );
    let toggle_rect = toggle_track_rect(inner, s);
    let moving = ui.is_enabled() && ui.opacity() >= 0.99
        && toggle_rect.intersect(clip).intersect(ui.clip_rect()).is_positive();
    let (thumb, rail) = toggle_motion_sample(ui.ctx(), id, enabled, moving);
    paint_toggle_at_fraction(p, toggle_rect, enabled, hit.focused, TogglePosition { thumb, rail }, s);

    let title_color = if hit.focused {
        SpPalette::HIGH_EMPHASIS
    } else {
        SpPalette::FIELD_LABEL
    };
    let sub_color = if hit.focused {
        SpPalette::HIGH_EMPHASIS.gamma_multiply(0.85)
    } else {
        SpPalette::GREYNEUTRAL_11
    };
    let title_w = (toggle_rect.left() - inner.left() - 12.0 * s).max(1.0);
    let title_bounds = Rect::from_min_size(pos2(inner.left(), rect.top()), vec2(title_w, rect.height()));
    let row_p = p.with_clip_rect(rect.intersect(p.clip_rect()));
    paint_row_titles(&row_p, title_bounds, title, subtitle, (title_color, sub_color), s);

    hit
}

/// Non-interactive `Field.Classic` key/value info row (`#b8bcbf` label, `#ffffff` value, `1px` hairline).
/// Live callers: `steam_ui::game_menus::draw_properties`, `steam_ui::detail::draw`.
pub(crate) fn sp_row_info(p: &Painter, rect: Rect, title: &str, value: &str, scale: f32) {
    if !rect_is_finite(rect) {
        return;
    }
    let s = sanitize_scale(scale);
    p.line_segment(
        [pos2(rect.left(), rect.bottom()), pos2(rect.right(), rect.bottom())],
        Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_SEPARATOR),
    );

    let pad_x = 14.0 * s;
    let row_p = p.with_clip_rect(rect.intersect(p.clip_rect()));
    let inner_w = (rect.width() - pad_x * 2.0).max(1.0);
    let mut right_reserved = 0.0_f32;
    if let Some(vg) = layout_single_line(
        p,
        value,
        w::font(SpTypography::ACTIVITY_META * s),
        SpPalette::HIGH_EMPHASIS,
        (inner_w * 0.55).max(1.0),
    ) {
        right_reserved = vg.size().x + 12.0 * s;
        let v_pos = Align2::RIGHT_CENTER
            .anchor_size(pos2(rect.right() - pad_x, rect.center().y), vg.size())
            .min;
        row_p.galley(v_pos, vg, SpPalette::HIGH_EMPHASIS);
    }

    let title_w = (inner_w - right_reserved).max(1.0);
    if let Some(tg) = layout_single_line(
        p,
        title,
        w::font(SpTypography::FIELD_LABEL * s),
        SpPalette::GREYNEUTRAL_12,
        title_w,
    ) {
        let t_pos = Align2::LEFT_CENTER
            .anchor_size(pos2(rect.left() + pad_x, rect.center().y), tg.size())
            .min;
        row_p.galley(t_pos, tg, SpPalette::GREYNEUTRAL_12);
    }
}

/// Verbatim `mod 2053 .ModalPosition > .GamepadDialogContent` modal shell:
/// `MODAL_SCRIM_40` dimmed scrim (`× extent`), `#0e141b` (`GREYNEUTRAL_2`) surface,
/// `2px solid #23262e` (`GREYNEUTRAL_6`) border, `2px` sharp radius (`RADIUS_SM`),
/// and outside-click dismissal detection. Non-finite/`Rect::ZERO` input paints nothing
/// and returns a zero-size content rect with `dismissed_outside == false`.
/// Live caller: `steam_ui::modals`.
pub(crate) fn sp_modal_dialog_shell(
    ui: &Ui,
    screen: Rect,
    card_rect: Rect,
    extent: f32,
    scale: f32,
) -> SpModalChrome {
    if !rect_is_finite(screen) || !rect_is_finite(card_rect) {
        return SpModalChrome {
            content_rect: Rect::from_min_size(sanitize_rect(card_rect).min, Vec2::ZERO),
            dismissed_outside: false,
        };
    }
    let s = sanitize_scale(scale);
    let e = if extent.is_finite() {
        extent.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let p = ui.painter().with_clip_rect(screen);

    if e > 0.001 {
        let scrim_a = (f32::from(SpPalette::MODAL_SCRIM_40.a()) * e)
            .round()
            .clamp(0.0, 255.0) as u8;
        if scrim_a > 0 {
            p.rect_filled(
                screen,
                CornerRadius::ZERO,
                Color32::from_rgba_unmultiplied(
                    SpPalette::MODAL_SCRIM_40.r(),
                    SpPalette::MODAL_SCRIM_40.g(),
                    SpPalette::MODAL_SCRIM_40.b(),
                    scrim_a,
                ),
            );
        }
    }

    let clamped_card = card_rect.intersect(screen);
    let outside_strips = [
        Rect::from_min_max(screen.min, pos2(screen.right(), clamped_card.top())),
        Rect::from_min_max(pos2(screen.left(), clamped_card.bottom()), screen.max),
        Rect::from_min_max(
            pos2(screen.left(), clamped_card.top()),
            pos2(clamped_card.left(), clamped_card.bottom()),
        ),
        Rect::from_min_max(
            pos2(clamped_card.right(), clamped_card.top()),
            pos2(screen.right(), clamped_card.bottom()),
        ),
    ];
    let mut dismissed_outside = false;
    for (idx, strip) in outside_strips.into_iter().enumerate() {
        if strip.is_positive()
            && ui
                .interact(
                    strip,
                    Id::unique((
                        "sp-modal-dialog-outside",
                        card_rect.min.x.to_bits(),
                        card_rect.min.y.to_bits(),
                        card_rect.max.x.to_bits(),
                        card_rect.max.y.to_bits(),
                        idx,
                    )),
                    Sense::click(),
                )
                .clicked()
        {
            dismissed_outside = true;
        }
    }

    let cr = corner_radius(SpMetrics::RADIUS_SM * s);
    let drop = Shadow {
        offset: [0, (6.0 * s).clamp(0.0, 127.0) as i8],
        blur: (24.0 * s).clamp(1.0, 255.0) as u8,
        spread: 0,
        color: Color32::from_rgba_unmultiplied(0, 0, 0, 140),
    };
    p.add(drop.as_shape(card_rect, cr));
    p.rect_filled(card_rect, cr, SpPalette::GREYNEUTRAL_2);
    p.rect_stroke(
        card_rect,
        cr,
        Stroke::new((2.0 * s).max(1.0), SpPalette::GREYNEUTRAL_6),
        StrokeKind::Inside,
    );

    SpModalChrome {
        content_rect: card_rect,
        dismissed_outside,
    }
}

/// Returned layout & outside-click dismissal flag from [`sp_modal_shell`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SpModalChrome {
    pub content_rect: Rect,
    pub dismissed_outside: bool,
}

/// SteamOS centered modal / context menu shell (`mod 6276` / `mod 2053`):
/// `MODAL_SCRIM_40` dimmed scrim (`× extent`), `#23262e` card, `1px #3d4450` stroke, optional title header.
/// Live callers: `steam_ui::game_menus::{draw_gear_menu, draw_properties}`.
pub(crate) fn sp_modal_shell(
    ui: &Ui,
    screen: Rect,
    card_rect: Rect,
    extent: f32,
    title: Option<&str>,
    scale: f32,
) -> SpModalChrome {
    let e = if extent.is_finite() { extent.clamp(0.0, 1.0) } else { 1.0 };
    sp_modal_shell_chrome(ui, screen, card_rect, e, title, scale)
}

/// The caller owns the one backdrop; card, title, layout and dismissal
/// still belong to the standard shell. Other callers retain their own veil.
pub(super) fn sp_modal_shell_without_scrim(
    ui: &Ui, screen: Rect, card_rect: Rect, title: Option<&str>, scale: f32,
) -> SpModalChrome {
    sp_modal_shell_chrome(ui, screen, card_rect, 0.0, title, scale)
}

fn sp_modal_shell_chrome(
    ui: &Ui, screen: Rect, card_rect: Rect, scrim: f32, title: Option<&str>, scale: f32,
) -> SpModalChrome {
    if !rect_is_finite(screen) || !rect_is_finite(card_rect) {
        return SpModalChrome {
            content_rect: Rect::from_min_size(sanitize_rect(card_rect).min, Vec2::ZERO),
            dismissed_outside: false,
        };
    }
    let s = sanitize_scale(scale);
    let modal_key = title.unwrap_or("modal");
    let dismissed_outside = sp_modal_outside_clicked(ui, screen, card_rect, |idx| {
        Id::unique(("sp-modal-outside", modal_key, idx))
    });
    let content_rect = paint_sp_modal_shell(ui.painter(), screen, card_rect, scrim, title, s, 1.0, None);
    SpModalChrome {
        content_rect,
        dismissed_outside,
    }
}

fn sp_modal_outside_clicked(
    ui: &Ui,
    screen: Rect,
    card_rect: Rect,
    id: impl Fn(usize) -> Id,
) -> bool {
    let clamped_card = card_rect.intersect(screen);
    let outside_strips = [
        Rect::from_min_max(screen.min, pos2(screen.right(), clamped_card.top())),
        Rect::from_min_max(pos2(screen.left(), clamped_card.bottom()), screen.max),
        Rect::from_min_max(
            pos2(screen.left(), clamped_card.top()),
            pos2(clamped_card.left(), clamped_card.bottom()),
        ),
        Rect::from_min_max(
            pos2(clamped_card.right(), clamped_card.top()),
            pos2(screen.right(), clamped_card.bottom()),
        ),
    ];
    let mut clicked = false;
    for (idx, strip) in outside_strips.into_iter().enumerate() {
        if strip.is_positive() {
            clicked |= ui.interact(strip, id(idx), Sense::click()).clicked();
        }
    }
    clicked
}

fn sp_modal_header_metrics(
    p: &Painter,
    title: &str,
    s: f32,
    text_scale: f32,
    max_title_w: f32,
) -> (f32, f32) {
    if title.is_empty() {
        return (0.0, 0.0);
    }
    let title_size = SpTypography::PAGE_TITLE * s * text_scale;
    if text_scale <= 1.0 {
        return (48.0 * s, title_size);
    }
    let measured_h = layout_single_line(
        p,
        title,
        w::font_bold(title_size),
        Color32::WHITE,
        max_title_w,
    )
    .map_or(0.0, |g| g.size().y);
    let header_h = (48.0 * s * text_scale).max((measured_h + 16.0 * s).ceil());
    (header_h, title_size)
}

#[allow(clippy::too_many_arguments)]
fn paint_sp_modal_shell(
    painter: &Painter,
    screen: Rect,
    card_rect: Rect,
    scrim_extent: f32,
    title: Option<&str>,
    s: f32,
    opacity: f32,
    header_height_override: Option<f32>,
) -> Rect {
    let p = painter.with_clip_rect(screen);
    let scrim = SpPalette::MODAL_SCRIM_40.gamma_multiply(scrim_extent);
    if scrim.a() > 0 {
        p.rect_filled(screen, CornerRadius::ZERO, scrim);
    }
    let cr = corner_radius(SpMetrics::RADIUS_SM * s);
    let drop = Shadow {
        offset: [0, (6.0 * s).clamp(0.0, 127.0) as i8],
        blur: (24.0 * s).clamp(1.0, 255.0) as u8,
        spread: 0,
        color: Color32::from_rgba_unmultiplied(0, 0, 0, 140).gamma_multiply(opacity),
    };
    p.add(drop.as_shape(card_rect, cr));
    p.rect_filled(
        card_rect,
        cr,
        SpPalette::GREYNEUTRAL_6.gamma_multiply(opacity),
    );
    p.rect_stroke(
        card_rect,
        cr,
        Stroke::new(
            (1.0 * s).max(1.0),
            SpPalette::GREYNEUTRAL_8.gamma_multiply(opacity),
        ),
        StrokeKind::Inside,
    );

    if let Some(t) = title.filter(|t| !t.is_empty()) {
        let pad_x = 16.0 * s;
        let avail_title_w = (card_rect.width() - pad_x * 2.0).max(1.0);
        let text_scale = super::settings_paint::text_scale_factor(
            super::settings_paint::native_text_scale_pct(p.ctx()),
        );
        let (measured_header_h, scaled_title_size) =
            sp_modal_header_metrics(&p, t, s, text_scale, avail_title_w);
        let header_h = header_height_override
            .filter(|h| h.is_finite() && *h >= 0.0)
            .unwrap_or(measured_header_h)
            .min(card_rect.height());
        let title_size = scaled_title_size.min((header_h * 0.55).max(12.0));
        if let Some(tg) = layout_single_line(
            &p,
            t,
            w::font_bold(title_size),
            SpPalette::HIGH_EMPHASIS.gamma_multiply(opacity),
            avail_title_w,
        ) {
            let header_rect = Rect::from_min_size(card_rect.min, vec2(card_rect.width(), header_h));
            let hp = p.with_clip_rect(header_rect.intersect(p.clip_rect()));
            let t_pos = Align2::LEFT_CENTER
                .anchor_size(
                    pos2(header_rect.left() + pad_x, header_rect.center().y),
                    tg.size(),
                )
                .min;
            hp.galley(t_pos, tg, SpPalette::HIGH_EMPHASIS.gamma_multiply(opacity));
        }
        let sep_y = (card_rect.top() + header_h).min(card_rect.bottom());
        p.line_segment(
            [
                pos2(card_rect.left(), sep_y),
                pos2(card_rect.right(), sep_y),
            ],
            Stroke::new(
                (1.0 * s).max(1.0),
                SpPalette::FIELD_SEPARATOR.gamma_multiply(opacity),
            ),
        );
        Rect::from_min_max(pos2(card_rect.left(), sep_y), card_rect.max)
    } else {
        card_rect
    }
}

/// Inline SteamOS warning / destructive confirmation callout banner (`#ffc53d` amber or `#de3618` red).
/// Live caller: `steam_ui::game_menus::draw_properties` (Uninstall & Beta switch confirmations).
pub(crate) fn sp_warning_callout(
    p: &Painter,
    rect: Rect,
    text: &str,
    destructive: bool,
    scale: f32,
) {
    if !rect_is_finite(rect) {
        return;
    }
    let s = sanitize_scale(scale);
    let accent = if destructive {
        SpPalette::DESTRUCTIVE_RED
    } else {
        SpPalette::AMBER
    };
    let cr = corner_radius(SpMetrics::RADIUS_SM * s);

    p.rect_filled(rect, cr, SpPalette::GREYNEUTRAL_5);
    p.rect_stroke(
        rect,
        cr,
        Stroke::new((1.0 * s).max(1.0), accent.gamma_multiply(0.65)),
        StrokeKind::Inside,
    );
    let bar = Rect::from_min_max(
        rect.min,
        pos2((rect.left() + 3.0 * s).min(rect.right()), rect.bottom()),
    );
    p.rect_filled(bar, cr, accent);

    let clipped = p.with_clip_rect(rect.intersect(p.clip_rect()));
    let icon_x = rect.left() + 14.0 * s;
    let icon_galley = p.layout_no_wrap(icons::WARNING.to_owned(), w::font(16.0 * s), accent);
    let icon_w = icon_galley.size().x;
    let icon_pos = Align2::LEFT_CENTER
        .anchor_size(pos2(icon_x, rect.center().y), icon_galley.size())
        .min;
    clipped.galley(icon_pos, icon_galley, accent);

    if !text.is_empty() {
        let text_left = icon_x + icon_w + 10.0 * s;
        let max_w = (rect.right() - text_left - 12.0 * s).max(1.0);
        let mut job = LayoutJob::simple(
            text.to_owned(),
            w::font(SpTypography::ACTIVITY_META * s),
            SpPalette::HIGH_EMPHASIS,
            max_w,
        );
        job.wrap.max_rows = 3;
        job.wrap.overflow_character = Some('…');
        let galley = p.layout_job(job);
        let t_pos = Align2::LEFT_CENTER
            .anchor_size(pos2(text_left, rect.center().y), galley.size())
            .min;
        clipped.galley(t_pos, galley, SpPalette::HIGH_EMPHASIS);
    }
}

/// Result returned by [`sp_dropdown_overlay`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpDropdownOutcome {
    Open,
    Selected(usize),
    Cancelled,
}

const SP_DROPDOWN_ENTER_SECS: f64 = 0.16;
const SP_DROPDOWN_EXIT_SECS: f64 = 0.13;
const SP_DROPDOWN_FOCUS_SECS: f64 = 0.12;

/// Permit the complete selectable row, or the maximum visible slice of a
/// genuinely taller row in a short viewport. Never treat a sliver as a selection.
pub(crate) fn selection_row_visible(rect: Rect, clip: Rect) -> bool {
    if !rect_is_finite(rect) || !rect_is_finite(clip) || !rect.is_positive() || !clip.is_positive() {
        return false;
    }
    let visible = rect.intersect(clip);
    let tall = rect.height() > clip.height() + 0.5;
    visible.is_positive() && visible.width() + 0.5 >= rect.width()
        && (visible.height() + 0.5 >= rect.height()
            || (tall && visible.height() + 0.5 >= clip.height() && clip.contains(rect.center())))
}

#[derive(Clone, Copy)]
struct VisibleSelectionPress { frame: u64, rect: Rect }

/// One press/release on the same fully visible, unchanged row. Moving away,
/// changing the row's geometry/owner, clipping, or disappearing revokes it.
pub(crate) fn visible_selection_pointer(
    ui: &Ui, owner: Id, rect: Rect, clip: Rect, active: bool, clicked: bool, down_on: bool,
) -> (bool, bool) {
    use egui::{Event, PointerButton};
    let key = owner.with("visible-selection-press");
    let frame = ui.ctx().cumulative_frame_nr();
    let (pressed, released, down, pos, origin, bad, mixed) = ui.input(|i| {
        let mut origin = i.pointer.press_origin();
        let mut saw_down = false;
        let mut saw_up = false;
        let mut release_pos = None;
        let mut mixed = false;
        let mut bad = false;
        for event in &i.raw.events {
            match *event {
                Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, .. } => {
                    mixed |= saw_up || saw_down;
                    saw_down = true;
                    origin = Some(pos);
                }
                Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, .. } => {
                    mixed |= saw_up;
                    saw_up = true;
                    release_pos = Some(pos);
                }
                Event::PointerMoved(pos) if !saw_up && (!i.pointer.primary_pressed() || saw_down)
                    && !rect.contains(pos) => bad = true,
                Event::PointerGone if !saw_up => bad = true,
                Event::WindowFocused(false) => bad = true,
                _ => {}
            }
        }
        (i.pointer.primary_pressed(), i.pointer.primary_released(), i.pointer.primary_down(),
            release_pos.or_else(|| i.pointer.interact_pos()), origin, bad, mixed)
    });
    let visible = active && selection_row_visible(rect, clip);
    ui.ctx().data_mut(|data| {
        let mut capture = data.get_temp::<VisibleSelectionPress>(key)
            .filter(|old| frame >= old.frame && frame.saturating_sub(old.frame) <= 1 && old.rect == rect);
        data.remove::<VisibleSelectionPress>(key);
        if !visible || bad || mixed { return (false, false); }
        if pressed {
            capture = origin.filter(|p| rect.contains(*p) && clip.contains(*p))
                .filter(|_| clicked || down_on).map(|_| VisibleSelectionPress { frame, rect });
        }
        let inside = pos.is_some_and(|p| rect.contains(p) && clip.contains(p));
        if released {
            return (capture.is_some() && clicked && inside, false);
        }
        if capture.is_some() && down && down_on && inside {
            data.insert_temp(key, VisibleSelectionPress { frame, rect });
            return (false, true);
        }
        (false, false)
    })
}

#[derive(Clone, Copy)]
struct SpDropdownPress {
    origin: Pos2,
    scroll_origin: f32,
    dragged: bool,
    option: Option<usize>,
    in_list: bool,
    outside: bool,
    rest_list: Rect,
    viewport: Rect,
    text_pct: u8,
}

/// The same transformed list, cumulative row bands and clip feed the painter and the picker.
#[derive(Clone, Copy)]
struct SpDropdownGeometry<'a> {
    list: Rect,
    clip: Rect,
    row_offsets: &'a [f32],
    scroll: f32,
}

impl SpDropdownGeometry<'_> {
    fn row(self, index: usize) -> Rect {
        let top = self.row_offsets.get(index).copied().unwrap_or(0.0);
        let bottom = self
            .row_offsets
            .get(index + 1)
            .copied()
            .unwrap_or(top)
            .max(top);
        Rect::from_min_max(
            pos2(self.list.left(), self.list.top() + top - self.scroll),
            pos2(self.list.right(), self.list.top() + bottom - self.scroll),
        )
    }

    fn selectable(self, index: usize) -> bool {
        selection_row_visible(self.row(index), self.clip)
    }

    fn hits(self, index: usize, point: Pos2) -> bool {
        let row = self.row(index);
        // Adjacent rows must not both claim their shared horizontal edge.
        self.clip.contains(point) && row.contains(point) && point.y < row.bottom()
    }
}

/// Check the delivered trajectory too, not just the latest position: a move
/// out and back in one pass cannot turn an interrupted press into a click.
fn dropdown_pointer_stayed(ui: &Ui, pressed: bool, inside: impl Fn(Pos2) -> bool) -> bool {
    ui.input(|input| {
        let mut armed = !pressed;
        for event in &input.raw.events {
            match *event {
                egui::Event::PointerButton { button: egui::PointerButton::Primary, pos, pressed: true, .. } => {
                    armed = true;
                    if !inside(pos) { return false; }
                }
                egui::Event::PointerButton { button: egui::PointerButton::Primary, pos, pressed: false, .. }
                    if armed => return inside(pos),
                egui::Event::PointerMoved(pos) | egui::Event::Touch { pos, .. }
                    if armed && !inside(pos) => return false,
                _ => {}
            }
        }
        true
    })
}

/// Resting geometry of an owned picker, independent of its entrance animation.
#[derive(Clone, PartialEq)]
struct SpDropdownRestGeometry {
    list: Rect,
    viewport: Rect,
    scale: f32,
    pixels_per_point: f32,
    text_pct: u8,
    row_offsets: Vec<f32>,
}

#[derive(Clone)]
struct SpDropdownSession {
    frame: u64,
    generation: u64,
    signature: Id,
    opened: f64,
    exit: Option<(f64, f32)>,
    finished: bool,
    scroll: f32,
    pointer: Option<SpDropdownPress>,
    contacts: Vec<(egui::TouchDeviceId, egui::TouchId)>,
    owned_rest: Option<SpDropdownRestGeometry>,
    reveal_after_refit: bool,
    focused: Option<Id>,
    focus_changed: f64,
}

impl SpDropdownSession {
    fn new(frame: u64, generation: u64, signature: Id, now: f64) -> Self {
        Self {
            frame,
            generation,
            signature,
            opened: now,
            exit: None,
            finished: false,
            scroll: 0.0,
            pointer: None,
            contacts: Vec::new(),
            owned_rest: None,
            reveal_after_refit: false,
            focused: None,
            focus_changed: now,
        }
    }

    fn pose(&self, now: f64, reduced_motion: bool) -> f32 {
        if let Some((start, from)) = self.exit {
            if reduced_motion {
                0.0
            } else {
                from * (1.0 - dropdown_ease(now - start, SP_DROPDOWN_EXIT_SECS))
            }
        } else if reduced_motion {
            1.0
        } else {
            0.35 + 0.65 * dropdown_ease(now - self.opened, SP_DROPDOWN_ENTER_SECS)
        }
    }
}

fn dropdown_ease(elapsed: f64, duration: f64) -> f32 {
    let t = if elapsed.is_finite() {
        (elapsed / duration).clamp(0.0, 1.0) as f32
    } else {
        1.0
    };
    t * t * (3.0 - 2.0 * t)
}

#[derive(Clone, Copy)]
struct SpDropdownOwner {
    id: Id,
    return_to: Id,
    back: bool,
    block_choice: bool,
}

/// Read the actual focused row of this exact owned dropdown after its real
/// paint. This is an observation, not a confirmation or a new focus target.
pub(crate) fn sp_dropdown_owned_visible_focus(ui:&Ui,focus:&Focus,owner:Id,
    title:&str,options:&[&str],selected:usize)->Option<usize> {
    let ctx=ui.ctx();
    if ctx.current_pass_index()!=0 || ctx.will_discard() || !ui.is_enabled() || !ui.is_visible(){return None;}
    let frame=ctx.cumulative_frame_nr();
    let key=ui.id().with(("sp-dropdown-owned",owner));
    let state=ctx.data(|data|data.get_temp::<SpDropdownSession>(key))?;
    if state.frame!=frame || state.finished || state.exit.is_some() || state.reveal_after_refit
        || state.signature!=Id::new((title,options,selected)) || state.focused!=focus.current {return None;}
    let current=focus.current?;
    let instance=key.with(state.generation);
    let index=(0..options.len()).find(|&i|instance.with(("option",i))==current)?;
    let rest=state.owned_rest.as_ref()?;
    let opacity=state.pose(ui.input(|i|i.time),paint::is_reduced_motion_ctx(ctx));
    if opacity<=0.0 || rest.row_offsets.len()!=options.len()+1 {return None;}
    let list=rest.list.translate(vec2(0.0,(opacity-1.0)*8.0*rest.scale));
    let geometry=SpDropdownGeometry{list,clip:list.intersect(rest.viewport),
        row_offsets:&rest.row_offsets,scroll:state.scroll};
    geometry.selectable(index).then_some(index)
}

/// Gamepad-native SteamOS dropdown picker. The compatibility wrapper preserves
/// the legacy option IDs read by the Properties and Settings input guards.
/// Its scroll, transition, and pointer presses still have a separate session.
#[allow(clippy::too_many_arguments)]
#[track_caller]
pub(crate) fn sp_dropdown_overlay(
    ui: &Ui,
    focus: &mut Focus,
    screen: Rect,
    title: &str,
    options: &[&str],
    selected: usize,
    scale: f32,
) -> SpDropdownOutcome {
    dropdown_overlay(ui, focus, screen, title, options, selected, scale, None, false, None, None)
}

/// Same picker and ownership as the legacy entry. A caller that has actually
/// submitted its own backdrop suppresses only our generic scrim, not the card.
#[allow(clippy::too_many_arguments)]
#[track_caller]
pub(crate) fn sp_dropdown_overlay_with_backdrop(
    ui: &Ui, focus: &mut Focus, screen: Rect, title: &str, options: &[&str],
    selected: usize, scale: f32, backdrop_painted: bool,
) -> SpDropdownOutcome {
    dropdown_overlay(ui, focus, screen, title, options, selected, scale, None, backdrop_painted, None, None)
}

/// Owner-scoped picker. Route Back here and keep drawing while Open, then
/// remove the overlay on a terminal outcome. Use the launcher's stable logical
/// ID, not a translated title. The exit pose owns no option interaction.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sp_dropdown_overlay_owned(
    ui: &Ui,
    focus: &mut Focus,
    screen: Rect,
    title: &str,
    options: &[&str],
    selected: usize,
    scale: f32,
    owner: Id,
    return_to: Id,
    back: bool,
) -> SpDropdownOutcome {
    sp_dropdown_overlay_owned_with_choice_gate(
        ui, focus, screen, title, options, selected, scale, owner, return_to, back, false,
    )
}

/// Browsing-only owned dropdown variant. Reject selection before the
/// renderer terminates its session, so an in-flight read never resets focus
/// or scrolling. Input geometry, scrolling and Back use the same owner.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sp_dropdown_overlay_owned_with_choice_gate(
    ui: &Ui, focus: &mut Focus, screen: Rect, title: &str, options: &[&str], selected: usize,
    scale: f32, owner: Id, return_to: Id, back: bool, block_choice: bool,
) -> SpDropdownOutcome {
    dropdown_overlay(
        ui,
        focus,
        screen,
        title,
        options,
        selected,
        scale,
        Some(SpDropdownOwner {
            id: owner,
            return_to,
            back,
            block_choice,
        }),
        false,
        None,
        None,
    )
}

/// Owner-scoped picker with per-row admission. Preserve labels and indices
/// for unavailable options, including an unavailable saved value. The mask
/// participates in the session signature; it is never a runtime capability.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sp_dropdown_overlay_owned_with_enabled_rows(
    ui: &Ui, focus: &mut Focus, screen: Rect, title: &str, options: &[&str],
    enabled: &[bool], selected: usize, scale: f32, owner: Id, return_to: Id, back: bool,
) -> SpDropdownOutcome {
    dropdown_overlay(ui, focus, screen, title, options, selected, scale,
        Some(SpDropdownOwner { id:owner, return_to, back, block_choice:false }),
        false, None, Some(enabled))
}

/// Keyboard Settings only: report the actual painted, clipped animated card
/// without making any additional focus/response or changing legacy ownership.
#[allow(clippy::too_many_arguments)]
#[track_caller]
pub(crate) fn sp_dropdown_overlay_with_painted_rect(
    ui: &Ui, focus: &mut Focus, screen: Rect, title: &str, options: &[&str],
    selected: usize, scale: f32, painted: &mut Option<Rect>,
) -> SpDropdownOutcome {
    *painted = None;
    dropdown_overlay(ui, focus, screen, title, options, selected, scale, None, false, Some(painted), None)
}

#[allow(clippy::too_many_arguments)]
#[track_caller]
fn dropdown_overlay(
    ui: &Ui,
    focus: &mut Focus,
    screen: Rect,
    title: &str,
    options: &[&str],
    selected: usize,
    scale: f32,
    owner: Option<SpDropdownOwner>,
    backdrop_painted: bool,
    painted: Option<&mut Option<Rect>>,
    enabled_rows: Option<&[bool]>,
) -> SpDropdownOutcome {
    let row_enabled = |idx: usize| enabled_rows.is_none_or(|flags|
        flags.len() == options.len() && flags.get(idx).copied() == Some(true));
    let ctx = ui.ctx();
    let frame = ctx.cumulative_frame_nr();
    let now = ui.input(|i| i.time);
    let caller_file = std::panic::Location::caller().file();
    let key = owner.map_or_else(
        || ui.id().with(("sp-dropdown-legacy", caller_file, title)),
        |scope| ui.id().with(("sp-dropdown-owned", scope.id)),
    );
    let previous = ctx.data(|data| data.get_temp::<SpDropdownSession>(key));
    let signature = enabled_rows.map_or_else(|| Id::new((title, options, selected)),
        |flags| Id::new((title, options, selected, flags)));
    if previous
        .as_ref()
        .is_some_and(|state| state.finished && state.frame == frame)
    {
        focus.take_press();
        return SpDropdownOutcome::Open;
    }
    let stale = previous
        .as_ref()
        .is_some_and(|state| state.exit.is_none() && state.signature != signature);
    let fresh = previous
        .as_ref()
        .is_none_or(|state| state.finished || stale || frame.saturating_sub(state.frame) > 1);
    let mut state = if fresh {
        let generation = previous
            .as_ref()
            .map_or(0, |state| state.generation.wrapping_add(1));
        SpDropdownSession::new(frame, generation, signature, now)
    } else {
        previous.expect("a retained session has prior state")
    };
    let process_input = fresh || state.frame != frame;
    state.frame = frame;
    let instance = key.with(state.generation);
    let opt_id = |index: usize| {
        owner.map_or_else(
            || Id::unique(("sp-dropdown-opt", title, index)),
            |_| instance.with(("option", index)),
        )
    };
    let finish = |mut state: SpDropdownSession, focus: &mut Focus, outcome| {
        state.finished = true;
        state.pointer = None;
        focus.take_press();
        focus.hide_ring();
        if let Some(scope) = owner {
            focus.current = Some(scope.return_to);
            focus.by_pointer = false;
        }
        ctx.data_mut(|data| data.insert_temp(key, state));
        outcome
    };
    if !rect_is_finite(screen) || !screen.is_positive() || options.is_empty() || !ui.is_enabled() {
        return finish(state, focus, SpDropdownOutcome::Cancelled);
    }
    let s = sanitize_scale(scale);
    let text_pct = super::settings_paint::native_text_scale_pct(ctx);
    let text_scale = super::settings_paint::text_scale_factor(text_pct);
    let base_row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s);
    let pad_y = 8.0 * s;
    let pad_x = 8.0 * s;
    let item_pad_x = 14.0 * s;
    let max_card_w = (420.0 * s).min(screen.width() * 0.90);
    let min_card_w = (SpMetrics::CONTEXT_MENU_MIN_WIDTH * s).min(max_card_w);

    let p = ui.painter();
    let title_font_size = SpTypography::PAGE_TITLE * s * text_scale;
    let label_font = w::font_medium(SpTypography::FIELD_LABEL * s * text_scale);
    let check_font_size = 16.0 * s * text_scale;
    let extra_option_w = if text_scale <= 1.0 {
        72.0 * s
    } else {
        46.0 * s + 26.0 * s * text_scale
    };
    let mut max_text_w = if title.is_empty() {
        0.0
    } else {
        paint::text_width(p, title, w::font_bold(title_font_size)) + 32.0 * s
    };
    for opt in options {
        let w_px = paint::text_width(p, opt, label_font.clone()) + extra_option_w;
        if w_px > max_text_w {
            max_text_w = w_px;
        }
    }
    let card_w = max_text_w.clamp(min_card_w, max_card_w.max(min_card_w));
    let max_card_h = screen.height() * 0.85;
    let header_h = if title.is_empty() {
        0.0
    } else {
        let title_avail_w = (card_w - 32.0 * s).max(1.0);
        let (desired_header_h, _) =
            sp_modal_header_metrics(p, title, s, text_scale, title_avail_w);
        if text_scale <= 1.0 {
            desired_header_h
        } else {
            let max_header_h = (max_card_h - pad_y * 2.0 - base_row_h).max(48.0 * s);
            desired_header_h.min(max_header_h)
        }
    };
    let list_w = card_w - pad_x * 2.0;
    let max_list_h = max_card_h - header_h - pad_y * 2.0;
    if !list_w.is_finite() || list_w <= 0.0 || !max_list_h.is_finite() || max_list_h <= 0.0 {
        return finish(state, focus, SpDropdownOutcome::Cancelled);
    }
    let row_cap = max_list_h.max(base_row_h);
    let line_h = p
        .layout_no_wrap("Mg".to_owned(), label_font.clone(), Color32::WHITE)
        .size()
        .y
        .max(1.0);
    let row_pad_y = (8.0 * s).min(((row_cap - line_h) * 0.5).max(0.0));
    let max_option_rows = (((row_cap - row_pad_y * 2.0) / line_h).floor() as usize).max(1);
    let check_reserved_px = if text_scale <= 1.0 {
        26.0 * s
    } else {
        (26.0 * s * text_scale).min(((list_w - item_pad_x * 2.0) * 0.35).max(0.0))
    };

    let mut row_offsets = Vec::with_capacity(options.len() + 1);
    let mut row_max_rows = Vec::with_capacity(options.len());
    row_offsets.push(0.0);
    for (idx, opt) in options.iter().enumerate() {
        let check_reserved = if idx == selected { check_reserved_px } else { 0.0 };
        let text_max_w = (list_w - item_pad_x * 2.0 - check_reserved).max(1.0);
        let mut allowed_rows = max_option_rows;
        let mut galley = layout_dropdown_option(
            p,
            opt,
            label_font.clone(),
            Color32::WHITE,
            text_max_w,
            allowed_rows,
        );
        while allowed_rows > 1
            && galley
                .as_ref()
                .is_some_and(|g| g.size().y > row_cap - 2.0)
        {
            allowed_rows -= 1;
            galley = layout_dropdown_option(
                p,
                opt,
                label_font.clone(),
                Color32::WHITE,
                text_max_w,
                allowed_rows,
            );
        }
        let row_h_i = match galley {
            Some(ref g) if text_scale > 1.0 || g.rows.len() > 1 => base_row_h
                .max((g.size().y + row_pad_y * 2.0).ceil())
                .clamp(base_row_h, row_cap),
            _ => base_row_h,
        };
        let next_y = row_offsets[idx] + row_h_i;
        row_offsets.push(next_y);
        row_max_rows.push(allowed_rows);
    }
    let total_list_h = *row_offsets.last().unwrap_or(&0.0);
    let ideal_h = header_h + pad_y * 2.0 + total_list_h;
    let card_h = ideal_h.min(max_card_h);
    let card_rect = Rect::from_center_size(screen.center(), vec2(card_w, card_h));
    let list_rect = Rect::from_min_max(
        pos2(card_rect.left() + pad_x, card_rect.top() + header_h + pad_y),
        pos2(card_rect.right() - pad_x, card_rect.bottom() - pad_y),
    );
    if !list_rect.is_positive() {
        return finish(state, focus, SpDropdownOutcome::Cancelled);
    }

    let reduced_motion = paint::is_reduced_motion_ctx(ctx);
    let back = owner.is_some_and(|scope| scope.back)
        || (process_input && ui.input(|input| input.key_pressed(egui::Key::Escape)));
    if state.exit.is_none() && back {
        if owner.is_none() || reduced_motion {
            return finish(state, focus, SpDropdownOutcome::Cancelled);
        }
        state.exit = Some((now, state.pose(now, false)));
        state.pointer = None;
    }
    let wanted = selected.min(options.len() - 1);
    let default = if row_enabled(wanted) { Some(wanted) } else { (0..options.len()).find(|&i| row_enabled(i)) };
    let clamped_sel = default.unwrap_or(wanted);
    let had_valid_focus = focus
        .current
        .is_some_and(|cur| (0..options.len()).any(|i| row_enabled(i) && opt_id(i) == cur));
    if state.exit.is_none() && (stale || !had_valid_focus || (fresh && owner.is_some())) {
        focus.current = default.map(|idx| opt_id(idx));
        focus.by_pointer = false;
    }
    if stale || (owner.is_some() && (fresh || !had_valid_focus)) {
        focus.take_press(); // opening A or A aimed at a removed option cannot select
    }
    let focused_idx = (0..options.len())
        .find(|&i| row_enabled(i) && Some(opt_id(i)) == focus.current)
        .unwrap_or(clamped_sel);
    let focused_top = row_offsets[focused_idx];
    let focused_bottom = row_offsets[focused_idx + 1];
    let focused_center = (focused_top + focused_bottom) * 0.5;
    let max_scroll = (total_list_h - list_rect.height()).max(0.0);
    if state.exit.is_none() && (fresh || !had_valid_focus) {
        state.scroll = (focused_center - list_rect.height() * 0.5).clamp(0.0, max_scroll);
    } else if state.exit.is_none() && process_input && focus.moved {
        state.scroll = if focused_bottom - focused_top > list_rect.height() {
            (focused_center - list_rect.height() * 0.5).clamp(0.0, max_scroll)
        } else if focused_top < state.scroll {
            focused_top
        } else if focused_bottom > state.scroll + list_rect.height() {
            focused_bottom - list_rect.height()
        } else {
            state.scroll
        };
    }
    state.scroll = state.scroll.clamp(0.0, max_scroll);

    let viewport = screen.intersect(ui.clip_rect()).intersect(p.clip_rect());
    let refitted = if owner.is_some() {
        let rest = SpDropdownRestGeometry {
            list: list_rect,
            viewport,
            scale: s,
            pixels_per_point: ctx.pixels_per_point(),
            text_pct,
            row_offsets: row_offsets.clone(),
        };
        let changed = state.owned_rest.as_ref().is_some_and(|old| old != &rest);
        state.owned_rest = Some(rest);
        changed
    } else {
        false
    };
    if refitted {
        // A new layout is not a new logical selection or modal generation.
        // Keep deliberate scrolling, but never carry its old press into the new geometry.
        state.reveal_after_refit = !state.pointer.is_some_and(|press| press.dragged);
        state.pointer = None;
    }
    let entered_opacity = state.pose(now, reduced_motion);
    let entry_offset = vec2(0.0, (entered_opacity - 1.0) * 8.0 * s);
    let entry_card = card_rect.translate(entry_offset);
    let entry_list = list_rect.translate(entry_offset);
    let entry_clip = entry_list.intersect(viewport);
    let block_choice = owner.is_some_and(|scope| scope.block_choice);
    let confirm = focus.take_press() && !block_choice;

    // Own pointer traffic at the modal level. egui's response can be based on
    // last pass's rect, so it is never the authority for an animated row click.
    if state.exit.is_none() && viewport.is_positive() {
        let _ = ui.interact(viewport, instance.with("pointer-owner"), Sense::click());
    }
    let (pressed, released, down, pointer, origin, mixed, wheel_event) =
        ui.input(|input| {
            let pointer = input.pointer.interact_pos();
            if !process_input || state.exit.is_some() {
                return (false, false, false, pointer, None, false, false);
            }
            let mut origin = input.pointer.press_origin();
            let mut release = None;
            let mut saw_down = false;
            let mut mixed = state.contacts.len() > 1;
            let mut touch = None;
            let mut touch_start = None;
            let mut touch_end = None;
            let mut pointer_event = false;
            let mut wheel_event = false;
            let started_with_touch = !state.contacts.is_empty();
            for event in &input.raw.events {
                match *event {
                    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, .. } => {
                        mixed |= saw_down || release.is_some() || state.pointer.is_some();
                        saw_down = true;
                        pointer_event = true;
                        origin = Some(pos);
                    }
                    egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, .. } => {
                        mixed |= release.is_some();
                        pointer_event = true;
                        release = Some(pos);
                    }
                    egui::Event::PointerMoved(_) => pointer_event = true,
                    egui::Event::Touch { device_id, id, phase, pos, .. } => {
                        let token = (device_id, id);
                        mixed |= touch.is_some_and(|first| first != token)
                            || state.contacts.iter().any(|active| *active != token);
                        touch = Some(token);
                        match phase {
                            egui::TouchPhase::Start | egui::TouchPhase::Move => {
                                if phase == egui::TouchPhase::Start {
                                    touch_start = Some(pos);
                                }
                                if !state.contacts.contains(&token) {
                                    // A move without a start cannot acquire a press.
                                    mixed |= phase == egui::TouchPhase::Move;
                                    state.contacts.push(token);
                                }
                            }
                            egui::TouchPhase::End | egui::TouchPhase::Cancel => {
                                touch_end = Some(pos);
                                mixed |= phase == egui::TouchPhase::Cancel;
                                state.contacts.retain(|active| *active != token);
                            }
                        }
                    }
                    egui::Event::MouseWheel { delta, phase: egui::TouchPhase::Move, modifiers, .. } => {
                        wheel_event |= !modifiers.command && delta.y.is_finite() && delta.y != 0.0;
                    }
                    egui::Event::WindowFocused(false) => {
                        state.contacts.clear();
                        mixed = true;
                    }
                    egui::Event::PointerGone if release.is_none() => mixed = true,
                    _ => {}
                }
            }
            mixed |= (started_with_touch && touch.is_none() && pointer_event)
                || (saw_down && touch.is_some() && touch_start.is_none())
                || (saw_down && touch_start.zip(origin).is_some_and(|(a, b)| (a - b).length() > 1.0))
                || touch_end.zip(release).is_some_and(|(a, b)| (a - b).length() > 1.0);
            (
                input.pointer.primary_pressed(),
                input.pointer.primary_released(),
                input.pointer.primary_down(),
                release.or(pointer),
                origin,
                mixed,
                wheel_event,
            )
        });
    let pointer_flow = pressed || released || down || mixed;
    if process_input && state.exit.is_none() {
        if mixed || wheel_event || focus.last_dir.is_some()
            || (!down && !pressed && !released)
            || state.pointer.is_some_and(|press| {
                press.rest_list != list_rect || press.viewport != viewport
                    || press.text_pct != text_pct
                    || (!press.dragged && press.scroll_origin != state.scroll)
            })
        {
            state.pointer = None;
        }
        if pressed && !refitted && !mixed && !wheel_event && focus.last_dir.is_none()
            && !(enabled_rows.is_some() && stale)
            && let Some(origin) = origin.filter(|point| viewport.contains(*point))
        {
            let geometry = SpDropdownGeometry {
                list: entry_list, clip: entry_clip, row_offsets: &row_offsets, scroll: state.scroll,
            };
            state.pointer = Some(SpDropdownPress {
                origin,
                scroll_origin: state.scroll,
                dragged: false,
                option: (0..options.len()).find(|&idx| {
                    row_enabled(idx) && geometry.selectable(idx) && geometry.hits(idx, origin)
                }),
                in_list: entry_clip.contains(origin),
                outside: !entry_card.contains(origin),
                rest_list: list_rect,
                viewport,
                text_pct,
            });
        }
        if let Some(press) = state.pointer.as_mut()
            && let Some(point) = pointer
        {
            let dy = point.y - press.origin.y;
            let dx = point.x - press.origin.x;
            if press.dragged || dy.abs().max(dx.abs()) > 6.0 * s {
                press.dragged = true;
                press.option = None;
                press.outside = false;
                if press.in_list {
                    state.scroll = (press.scroll_origin - dy).clamp(0.0, max_scroll);
                }
            }
        }
        if wheel_event && pointer.is_some_and(|point| entry_clip.contains(point)) {
            let wheel = ctx.input_mut(|input| {
                // Do not reuse egui's easing from a prior owner or pass.
                let mut wheel = 0.0;
                input.events.retain(|event| {
                    if let egui::Event::MouseWheel { unit, delta, phase: egui::TouchPhase::Move, modifiers, .. } = event
                        && !modifiers.command
                    {
                        let points = match unit {
                            egui::MouseWheelUnit::Point => delta.y,
                            egui::MouseWheelUnit::Line => delta.y * (24.0 * s),
                            egui::MouseWheelUnit::Page => delta.y * entry_list.height(),
                        };
                        if points.is_finite() { wheel += points; }
                        false
                    } else {
                        true
                    }
                });
                input.smooth_scroll_delta.y = 0.0;
                wheel
            });
            if wheel.is_finite() {
                state.scroll = (state.scroll - wheel).clamp(0.0, max_scroll);
                if wheel != 0.0 {
                    state.reveal_after_refit = false;
                }
            }
        }
        let geometry = SpDropdownGeometry {
            list: entry_list, clip: entry_clip, row_offsets: &row_offsets, scroll: state.scroll,
        };
        if let Some(press) = state.pointer.as_mut() {
            if let Some(idx) = press.option {
                let inside = |pos| geometry.hits(idx, pos);
                if !row_enabled(idx) || !geometry.selectable(idx) || !pointer.is_some_and(inside)
                    || !dropdown_pointer_stayed(ui, pressed, inside)
                {
                    press.option = None;
                }
            }
            if press.outside {
                let outside = |pos| viewport.contains(pos) && !entry_card.contains(pos);
                press.outside = pointer.is_some_and(outside)
                    && dropdown_pointer_stayed(ui, pressed, outside);
            }
        }
    }
    let outside_release = released && state.pointer.is_some_and(|press| press.outside);
    if state.exit.is_none() && outside_release {
        if owner.is_none() || reduced_motion {
            return finish(state, focus, SpDropdownOutcome::Cancelled);
        }
        state.exit = Some((now, entered_opacity));
        state.pointer = None;
    }
    let opacity = state.pose(now, reduced_motion);
    if state.exit.is_some() && opacity <= 0.0 {
        return finish(state, focus, SpDropdownOutcome::Cancelled);
    }
    if !reduced_motion && (state.exit.is_some() || opacity < 1.0) {
        ctx.request_repaint();
    }
    let offset = vec2(0.0, (opacity - 1.0) * 8.0 * s);
    let visual_list = list_rect.translate(offset);
    let mut geometry = SpDropdownGeometry {
        list: visual_list, clip: visual_list.intersect(viewport),
        row_offsets: &row_offsets, scroll: state.scroll,
    };
    let mut picked = None;
    if state.exit.is_none() {
        let awaiting_refit_paint = state.reveal_after_refit;
        // A drained old release can reveal now, but still cannot activate.
        if awaiting_refit_paint && !down && !pressed && !mixed && !wheel_event
            && state.contacts.is_empty() && ui.is_visible() && !ctx.will_discard()
            && geometry.clip.is_positive()
        {
            if !geometry.selectable(focused_idx) {
                let row = geometry.row(focused_idx);
                state.scroll = (state.scroll + row.center().y - geometry.clip.center().y)
                    .clamp(0.0, max_scroll);
                geometry.scroll = state.scroll;
            }
            state.reveal_after_refit = false;
        }
        // A fresh controller press can select a visible row. Navigation+A,
        // wheel+A, a pointer gesture, a refit, or a repeat pass cannot do so.
        if process_input && confirm && !refitted && !awaiting_refit_paint
            && !wheel_event && !pointer_flow && row_enabled(focused_idx)
        {
            if focus.last_dir.is_some() || !geometry.selectable(focused_idx) {
                state.scroll =
                    (focused_center - list_rect.height() * 0.5).clamp(0.0, max_scroll);
                geometry.scroll = state.scroll;
                state.pointer = None;
            } else {
                picked = Some(focused_idx);
            }
        }
        if released && !mixed && !wheel_event && !block_choice {
            if let Some(idx) = state.pointer.and_then(|press| press.option).filter(|&idx| row_enabled(idx)) {
                picked = Some(idx);
                focus.current = Some(opt_id(idx));
                focus.by_pointer = false;
                if let Some(policy) = ctx.data(|data| {
                    data.get_temp::<super::super::nav_sound::PlaybackPolicy>(
                        Id::unique("aurora_nav_sound_policy"),
                    )
                }) {
                    super::super::nav_sound::play_with_policy(
                        super::super::nav_sound::Cue::Confirm,
                        policy,
                    );
                }
            }
        }
        for idx in 0..options.len() {
            // Keep unavailable rows in the painted/scrollable list but never
            // register an interactive hit, focus item or confirm sound.
            if !row_enabled(idx) { continue; }
            let row = geometry.row(idx);
            // Keep geometry registered for keyboard travel, but on the pointer
            // pass only the modal owner above may arbitrate a release.
            let hit_clip = if !process_input || pointer_flow || refitted || awaiting_refit_paint {
                Rect::NOTHING
            } else {
                geometry.clip
            };
            if let Some(response) = focus.item(ui, opt_id(idx), row, hit_clip, Place::Page).response {
                response.on_hover_cursor(egui::CursorIcon::PointingHand);
            }
        }
    }
    focus.hide_ring();
    if released {
        state.pointer = None;
    }
    if state.exit.is_none() && state.focused != focus.current {
        state.focused = focus.current;
        state.focus_changed = now;
    }
    let focus_t = if reduced_motion {
        1.0
    } else {
        dropdown_ease(now - state.focus_changed, SP_DROPDOWN_FOCUS_SECS)
    };
    if focus_t < 1.0 && state.exit.is_none() {
        ctx.request_repaint();
    }
    paint_sp_modal_shell(
        p,
        screen,
        card_rect.translate(offset),
        if backdrop_painted { 0.0 } else { opacity },
        (!title.is_empty()).then_some(title),
        s,
        opacity,
        (!title.is_empty()).then_some(header_h),
    );

    let cr = corner_radius(SpMetrics::RADIUS_SM * s);
    let high_contrast = is_high_contrast_ctx(ctx);
    let row_p = p.with_clip_rect(geometry.clip);
    let tint = |color: Color32| color.gamma_multiply(opacity);

    for (idx, opt) in options.iter().enumerate() {
        let row_rect = geometry.row(idx);
        let visible_row = row_rect.intersect(geometry.clip);
        if !visible_row.is_positive() {
            continue;
        }
        let is_selected = idx == selected;
        let enabled = row_enabled(idx);
        let is_focused = enabled && state.focused == Some(opt_id(idx));
        if is_focused {
            // A slight inward settle never moves the registered option rect.
            let pill = row_rect.shrink2(vec2(
                (4.0 * s * (1.0 - focus_t)).min(row_rect.width() * 0.25),
                0.0,
            ));
            row_p.rect_filled(pill, cr, tint(SpPalette::FOCUS_BG));
            if high_contrast {
                row_p.rect_stroke(
                    pill,
                    cr,
                    Stroke::new((2.0 * s).max(1.5), tint(SpPalette::BLUE_8)),
                    StrokeKind::Inside,
                );
            }
        } else if is_selected {
            row_p.rect_filled(row_rect, cr, tint(SpPalette::SURFACE_TRANSLUCENT_15));
        }

        let ink = tint(if !enabled {
            SpPalette::GREYNEUTRAL_11
        } else if is_focused {
            SpPalette::FOCUS_INK
        } else if is_selected {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::FIELD_LABEL
        });
        let check_reserved = if is_selected { check_reserved_px } else { 0.0 };
        let max_w = (list_w - item_pad_x * 2.0 - check_reserved).max(1.0);
        let item_p = row_p.with_clip_rect(visible_row);
        if let Some(lg) = layout_dropdown_option(
            &item_p,
            opt,
            label_font.clone(),
            ink,
            max_w,
            row_max_rows[idx],
        ) {
            let l_pos = Align2::LEFT_CENTER
                .anchor_size(
                    pos2(row_rect.left() + item_pad_x, row_rect.center().y),
                    lg.size(),
                )
                .min;
            item_p.galley(l_pos, lg, ink);
        }
        if is_selected {
            let check_color = tint(if !enabled {
                SpPalette::GREYNEUTRAL_11
            } else if is_focused {
                SpPalette::FOCUS_INK
            } else {
                SpPalette::BLUE_8
            });
            let cg = item_p.layout_no_wrap(
                icons::CHECK.to_owned(),
                w::font(check_font_size),
                check_color,
            );
            let c_pos = Align2::RIGHT_CENTER
                .anchor_size(
                    pos2(row_rect.right() - item_pad_x, row_rect.center().y),
                    cg.size(),
                )
                .min;
            item_p.galley(c_pos, cg, check_color);
        }
    }

    if max_scroll > 0.0 {
        sp_scroll_fades(
            &row_p,
            visual_list,
            geometry.scroll,
            total_list_h,
            tint(SpPalette::GREYNEUTRAL_6),
            s,
        );
    }
    if let Some(receipt) = painted {
        let clipped = card_rect.translate(offset).intersect(viewport);
        if opacity > 0.0 && ui.is_visible() && !ctx.will_discard()
            && clipped.is_finite() && clipped.is_positive() {
            *receipt = Some(clipped);
        }
    }
    if let Some(idx) = picked.filter(|&idx| row_enabled(idx)) {
        finish(state, focus, SpDropdownOutcome::Selected(idx))
    } else {
        ctx.data_mut(|data| data.insert_temp(key, state));
        SpDropdownOutcome::Open
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;


    #[test]
    fn m49x_paired_rail_rejects_lost_hit_and_stays_editable_afterwards() {
        use crate::bigpicture::steam_ui::qam::performance::{
            paint_performance_slider, paired_performance_row_height,
        };
        let title = "Limite de fréquence d’images";
        let caption = "120 FPS (120 Hz)";
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(360.0, 420.0));
        for (s, width) in [(1.0_f32, 240.0), (1.42, 142.0), (1.5, 116.0)] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let mut textures = FrameTextures::default();
            let button = |pos, pressed| egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            let mut frame = |events, active: bool, clipped: bool| {
                let mut bar = Rect::NOTHING;
                let mut grab = Rect::NOTHING;
                let mut result = (false, false);
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), events, ..Default::default()
                }, |ui| {
                    let h = paired_performance_row_height(ui.painter(), width, s, title, caption);
                    let row = Rect::from_min_size(pos2(screen.right() - width, 8.0), vec2(width, h * s));
                    let painter = ui.painter().with_clip_rect(row.intersect(screen));
                    bar = paint_performance_slider(&painter, row, title, caption,
                        Some(0.5), &[], true, s, None);
                    let visible = row.intersect(screen);
                    grab = bar.expand2(vec2(12.0 * s, 15.0 * s)).intersect(visible);
                    let hit_clip = if clipped {
                        Rect::from_min_max(grab.center_top(), visible.right_bottom())
                    } else {
                        visible
                    };
                    let (down, up) = ui.input(|i| (i.pointer.primary_down(), i.pointer.primary_released()));
                    result = visible_selection_pointer(ui, Id::unique("m49x-paired-fps"),
                        grab, hit_clip, active, up, down && ui.rect_contains_pointer(grab));
                });
                textures.finish(&mut out);
                (bar, grab, result)
            };
            let (travel, grab, idle) = frame(vec![], true, false);
            assert!(travel.is_positive() && grab.contains(travel.center()), "s={s} width={width} travel={travel:?} grab={grab:?}");
            assert_eq!(idle, (false, false));
            let center = travel.center();
            let outside = pos2(screen.right() + 1.0, center.y);

            // A release outside the painted grab cannot be rescued by a
            // later hover over the thumb in the same raw frame.
            assert_eq!(frame(vec![egui::Event::PointerMoved(center), button(center, true)], true, false).2,
                (false, true));
            assert_eq!(frame(vec![button(outside, false), egui::Event::PointerMoved(center)], true, false).2,
                (false, false));

            // An entirely clipped side or temporarily inactive caller must
            // revoke a held hit, even if the rail later becomes visible.
            for (active, clipped) in [(true, true), (false, false)] {
                assert_eq!(frame(vec![button(center, true)], true, false).2, (false, true));
                assert_eq!(frame(vec![], active, clipped).2, (false, false));
                assert_eq!(frame(vec![button(center, false)], true, false).2, (false, false));
            }

            // A release-position witness cannot be replaced by post-Up
            // hover outside the screen. Accept this one fresh hit once.
            assert_eq!(frame(vec![button(center, true)], true, false).2, (false, true));
            assert_eq!(frame(vec![button(center, false), egui::Event::PointerMoved(outside)], true, false).2,
                (true, false));
            assert_eq!(frame(vec![], true, false).2, (false, false));
        }
    }

    #[test]
    fn m49g_qam_full_rail_paints_max_even_when_thumb_travel_is_subpoint() {
        use crate::bigpicture::steam_ui::qam::performance::{
            paint_performance_slider, paired_performance_row_height,
        };
        let title = "Limite de fréquence";
        let caption = "120 FPS";
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(540.0, 640.0));
        for s in [1.0_f32, 1.5] {
            for width in [(24.0 * s + 0.25) / 0.68, 220.0] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                let mut textures = FrameTextures::default();
                let mut travel = Rect::NOTHING;
                let mut hit = Rect::NOTHING;
                let mut release = None;
                let mut frame = |value, events| {
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen), events, ..Default::default()
                    }, |ui| {
                        let height = paired_performance_row_height(ui.painter(), width, s, title, caption);
                        let row = Rect::from_min_size(pos2(20.0, 20.0), vec2(width, height * s));
                        travel = paint_performance_slider(ui.painter(), row, title, caption,
                            Some(value), &[], true, s, None);
                        assert!(travel.is_positive(), "missing travel: s={s}, width={width}, value={value}, height={height}, clip={:?}, row={row:?}", ui.clip_rect());
                        let radius = SpMetrics::SLIDER_HANDLE_DIAMETER * s * 0.5;
                        hit = Rect::from_min_max(travel.left_center(), travel.right_center()).expand(radius);
                        let reply = ui.interact(hit, Id::unique("m49g-qam-rail"), Sense::click_and_drag());
                        assert_eq!(reply.rect, hit);
                        release = (reply.drag_stopped() || reply.clicked()).then(|| {
                            let x = reply.interact_pointer_pos().unwrap().x;
                            ((x - travel.left()) / travel.width()).clamp(0.0, 1.0)
                        });
                    });
                    textures.finish(&mut out);
                    (out.shapes, travel, hit, release)
                };
                let button = |pos, pressed| egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                };
                let (zeros, travel, hit, _) = frame(0.0, vec![]);
                assert!(!zeros.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Rect(ink) if ink.fill == SpPalette::BLUE_8)));
                for (from, to, value, expected) in [
                    (hit.left_center() + vec2(1.0, 0.0), hit.right_center() - vec2(1.0, 0.0), 0.0, 1.0),
                    (hit.right_center() - vec2(1.0, 0.0), hit.left_center() + vec2(1.0, 0.0), 1.0, 0.0),
                ] {
                    frame(value, vec![egui::Event::PointerMoved(from), button(from, true)]);
                    frame(value, vec![egui::Event::PointerMoved(to)]);
                    let (_, actual_travel, actual_hit, picked) = frame(value,
                        vec![egui::Event::PointerMoved(to), button(to, false)]);
                    assert_eq!(actual_travel, travel);
                    assert_eq!(actual_hit, hit);
                    assert_eq!(picked, Some(expected));
                }
                let (max, actual_travel, actual_hit, _) = frame(1.0, vec![]);
                assert_eq!((actual_travel, actual_hit), (travel, hit));
                let full = max.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Rect(ink) if ink.fill == SpPalette::SLIDER_TRACK_UNFILLED => Some(ink.rect),
                    _ => None,
                }).expect("full unfilled rail face at every usable width");
                let blue = max.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Rect(ink) if ink.fill == SpPalette::BLUE_8 => Some(ink.rect),
                    _ => None,
                }).expect("full usable rail must have blue ink at maximum, even with subpoint thumb travel");
                assert_eq!(blue, full, "maximum fills both visual caps, not just thumb travel");
                let thumb = max.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Circle(c) if c.fill == SpPalette::FOCUS_BG => Some(*c),
                    _ => None,
                }).expect("maximum thumb");
                assert_eq!(thumb.center, travel.right_center());
                assert!(hit.contains_rect(Rect::from_center_size(thumb.center, Vec2::splat(thumb.radius * 2.0))));
                let halo = max.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Circle(c) if c.stroke.color == SpPalette::SURFACE_TRANSLUCENT_15 => Some((c, shape.clip_rect)),
                    _ => None,
                }).expect("focused maximum halo");
                assert_eq!(halo.0.center, thumb.center);
                let label = max.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == caption => Some((text, shape.clip_rect)),
                    _ => None,
                }).expect("neighboring value laid out with the actual paired header");
                assert!(!label.0.galley.elided);
                let caption_bounds = label.0.galley.rect.translate(label.0.pos.to_vec2());
                assert!(label.1.expand(1.0).contains_rect(caption_bounds));
                assert!(caption_bounds.bottom() < halo.1.top(),
                    "focus ink is clipped below the complete, separate value");
            }
        }
    }


    #[test]
    fn m46u_classic_field_titles_use_spare_line_without_covering_the_control() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 600.0));
        for s in [1.0_f32, 1.42, 1.50] {
            for (title, note, wide, tall, expected_rows, elided) in [
                ("兼容工具 Steam Play / Proton Alpha", None, false, true, 2, false),
                ("兼容工具 Steam Play / Proton Bravo", None, false, true, 2, false),
                ("兼容工具 Steam Play / Proton Alpha", None, false, false, 1, true),
                ("兼容工具 Steam Play / Proton Alpha", Some("已选 / selected"), false, false, 1, true),
                ("兼容工具 Steam Play / Proton Alpha", None, true, true, 1, false),
                ("Steam Play", None, false, true, 1, false),
            ] {
                let bounds = Rect::from_min_size(pos2(32.0, 24.0), vec2(
                    if wide { 580.0 * s } else { 165.0 * s },
                    if tall { 56.0 * s } else if note.is_some() { 46.0 * s } else { 27.0 * s },
                ));
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| paint_row_titles(ui.painter(), bounds, title, note,
                        (Color32::WHITE, Color32::GRAY), s));
                crate::test_textures::finish_frame(&ctx, &mut out);
                let text = out.shapes.iter().find_map(|x| match &x.shape {
                    egui::Shape::Text(t) if t.galley.job.text == title => Some(t),
                    _ => None,
                }).expect("painted field title");
                assert_eq!((text.galley.rows.len(), text.galley.elided), (expected_rows, elided),
                    "title={title} s={s} wide={wide} tall={tall} note={note:?}");
                let ink = Rect::from_min_size(text.pos, text.galley.size());
                assert!(bounds.expand(1.0).contains_rect(ink), "title stayed within the allocated column");
                if !elided {
                    assert_eq!(text.galley.rows.last().unwrap().glyphs.last().unwrap().chr, title.chars().last().unwrap());
                }
                if let Some(note) = note {
                    let desc = out.shapes.iter().find_map(|x| match &x.shape {
                        egui::Shape::Text(t) if t.galley.job.text == note => Some(t),
                        _ => None,
                    }).expect("retained subtitle");
                    assert!(ink.bottom() < desc.pos.y, "unchanged subtitle must not be covered");
                }
            }
        }
    }

    #[test]
    fn m46u_wrapped_classic_picker_opener_keeps_one_hit_and_return_focus() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 700.0));
        let id = Id::unique("m46u-classic-picker-opener");
        let mut now = 0.0;
        for s in [1.0_f32, 1.42, 1.50] {
            let rect = Rect::from_min_size(pos2(32.0, 24.0), vec2(290.0 * s, 56.0 * s));
            let mut focus = Focus::default();
            focus.current = Some(id);
            let neighbor = id.with("neighbor");
            let next_rect = rect.translate(vec2(0.0, rect.height()));
            let label = "兼容工具 Steam Play / Proton Alpha";
            let point = pos2(rect.left() + 45.0 * s, rect.center().y + 6.0 * s);
            let edge = |pos, pressed| egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            let mut frame = |pause: bool, confirm: bool, live: bool, events: Vec<egui::Event>| {
                now += 0.08;
                let mut activated = (false, false);
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(now), focused: true, events,
                    ..Default::default()
                }, |ui| {
                    if pause { focus.pause_frame(); return; }
                    if !live { ui.disable(); }
                    focus.begin(ui, None, confirm);
                    let hit = sp_row_action(ui, &mut focus, id, rect, screen, label, None,
                        Some("Proton"), false, s);
                    if let Some(response) = hit.response {
                        assert_eq!(response.id, id);
                        assert!((response.rect.min - rect.min).length() < 0.001
                            && (response.rect.max - rect.max).length() < 0.001);
                    }
                    activated.0 |= hit.activated;
                    let next = sp_row_action(ui, &mut focus, neighbor, next_rect, screen, "Next", None,
                        None, false, s);
                    activated.1 |= next.activated;
                    assert!(!(activated.0 && activated.1), "one gesture cannot claim both rows");
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                (activated, focus.current)
            };
            let idle = ((false, false), Some(id));
            assert_eq!(frame(false, false, true, vec![]), idle);
            assert_eq!(frame(false, false, true, vec![egui::Event::PointerMoved(point), edge(point, true)]), idle);
            assert_eq!(frame(false, false, true, vec![edge(point, false)]), ((true, false), Some(id)), "one fresh row tap");
            assert_eq!(frame(false, false, true, vec![]), idle);
            assert_eq!(frame(true, false, true, vec![]), idle);
            assert_eq!(frame(false, true, true, vec![]), idle, "return paints before accepting held A");
            assert_eq!(frame(false, true, true, vec![]), ((true, false), Some(id)), "fresh A reopens the same row");
            assert_eq!(frame(false, true, false, vec![]), idle, "unavailable cannot activate");
            assert_eq!(frame(false, false, true, vec![]), idle);
            // In an empty gap egui can pick a nearby control by its own pointer
            // proximity. Give this point a real neighboring row, as in the list.
            let outside = pos2(point.x, rect.bottom() + 4.0);
            assert_eq!(frame(false, false, true, vec![egui::Event::PointerMoved(outside), edge(outside, true)]).0,
                (false, false));
            assert_eq!(frame(false, false, true, vec![edge(outside, false)]), ((false, true), Some(neighbor)),
                "the expanded label cannot claim the next row's contact or focus");
        }
    }

    #[test]
    fn m42c_toggle_only_enlarges_the_undersized_axis() {
        let (left, right, top, bottom) = (1265.7084, 1582.25, 230.2, 287.0);
        let r = |l, t, r, b| Rect::from_min_max(pos2(l, t), pos2(r, b));
        assert_eq!(toggle_hit_rect(r(left, top, right, bottom)), r(left, top, right, bottom));
        // The wide axis has fractional endpoints that drift through center/size.
        assert_eq!(toggle_hit_rect(r(left, 230.25, right, 250.25)), r(left, 218.25, right, 262.25));
        // The tall axis independently exposes the same drift.
        assert_eq!(toggle_hit_rect(r(1250.5, top, 1266.5, bottom)), r(1236.5, top, 1280.5, bottom));
        assert_eq!(toggle_hit_rect(r(1250.5, 230.25, 1266.5, 250.25)), r(1236.5, 218.25, 1280.5, 262.25));
        let at_floor = r(1250.5, 230.25, 1294.5, 274.25);
        assert_eq!(toggle_hit_rect(at_floor), at_floor);
    }

    #[derive(Default)]
    struct W07PickerInput {
        dir: Option<super::super::super::focus::Dir>,
        confirm: bool,
        back: bool,
        events: Vec<egui::Event>,
        elapsed: Option<f64>,
    }

    struct W07Picker {
        ctx: egui::Context,
        textures: FrameTextures,
        focus: Focus,
        screen: Rect,
        now: f64,
        return_to: Id,
        // egui recycles the two widget maps at end_pass. A read_response
        // after run_ui may prefer the *previous* frame's recycled this_pass.
        // Record the actual live registration before leaving the render pass.
        focused_response: Option<(Id, Rect)>,
        shapes: Vec<egui::epaint::ClippedShape>,
        row_ids: Vec<Id>,
        row_rects: Vec<Rect>,
    }

    impl W07Picker {
        fn new(reduced_motion: bool) -> Self {
            let ctx = egui::Context::default();
            paint::set_reduced_motion_ctx(&ctx, reduced_motion);
            Self {
                ctx,
                textures: FrameTextures::default(),
                focus: Focus::default(),
                screen: Rect::from_min_size(Pos2::ZERO, vec2(900., 500.)),
                now: 1.0,
                return_to: Id::new("w07-return"),
                focused_response: None,
                shapes: Vec::new(),
                row_ids: Vec::new(),
                row_rects: Vec::new(),
            }
        }

        fn frame(
            &mut self,
            owner: u8,
            title: &str,
            options: &[&str],
            selected: usize,
            scale: f32,
            input: W07PickerInput,
        ) -> (SpDropdownOutcome, SpDropdownSession) {
            self.frame_mask(owner,title,options,None,selected,scale,input)
        }

        fn frame_mask(
            &mut self, owner:u8, title:&str, options:&[&str], enabled:Option<&[bool]>,
            selected:usize, scale:f32, input:W07PickerInput,
        )->(SpDropdownOutcome,SpDropdownSession) {
            let mut observed = None;
            let mut focused_response = None;
            let mut row_ids = Vec::new();
            let mut row_rects = Vec::new();
            let owner = Id::new(owner);
            self.now += input.elapsed.unwrap_or(0.05);
            let focus = &mut self.focus;
            let screen = self.screen;
            let return_to = self.return_to;
            let mut output = self.ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        time: Some(self.now),
                        events: input.events,
                        ..Default::default()
                    },
                    |ui| {
                        focus.begin(ui, input.dir, input.confirm);
                        let draw = |focus: &mut Focus| if let Some(enabled) = enabled {
                            sp_dropdown_overlay_owned_with_enabled_rows(ui,focus,screen,title,options,
                                enabled,selected,scale,owner,return_to,input.back)
                        } else {
                            sp_dropdown_overlay_owned(ui,focus,screen,title,options,selected,scale,
                                owner,return_to,input.back)
                        };
                        let outcome = draw(focus);
                        let state = ui
                            .ctx()
                            .data(|data| {
                                data.get_temp::<SpDropdownSession>(
                                    ui.id().with(("sp-dropdown-owned", owner)),
                                )
                            })
                            .expect("the owned picker saves its session");
                        let instance = ui.id().with(("sp-dropdown-owned",owner)).with(state.generation);
                        row_ids = (0..options.len()).map(|idx|instance.with(("option",idx))).collect();
                        if let Some(rest)=state.owned_rest.as_ref() {
                            let pose=state.pose(ui.input(|i| i.time),paint::is_reduced_motion_ctx(ui.ctx()));
                            let list=rest.list.translate(vec2(0.0,(pose-1.0)*8.0*rest.scale));
                            let geometry=SpDropdownGeometry {list,clip:list.intersect(rest.viewport),
                                row_offsets:&rest.row_offsets,scroll:state.scroll};
                            row_rects=(0..options.len()).map(|idx|geometry.row(idx).intersect(geometry.clip)).collect();
                        }
                        // Read while this_pass contains the actual newly
                        // registered row. Only non-pointer Open passes
                        // provide the ordinary per-row response; pointer
                        // gestures are arbitrated by the real modal owner.
                        let ordinary_row_pass = ui.input(|i| !i.pointer.primary_pressed()
                            && !i.pointer.primary_released() && !i.pointer.primary_down()
                            && !i.raw.events.iter().any(|event| matches!(event, egui::Event::Touch { .. })));
                        focused_response = if ordinary_row_pass && outcome == SpDropdownOutcome::Open
                            && state.exit.is_none() && focus.current.is_some_and(|id| focus.exists(id))
                            && let Some(id) = focus.current
                        {
                            ui.ctx().read_response(id).map(|response| (id, response.interact_rect))
                        } else { None };
                        if outcome != SpDropdownOutcome::Open {
                            // The same input drawn again in the same frame cannot emit a second terminal event.
                            focus.begin(ui, None, true);
                            assert_eq!(
                                draw(focus),
                                SpDropdownOutcome::Open
                            );
                        }
                        observed = Some((outcome, state));
                    },
                );
            self.textures.finish(&mut output);
            self.focused_response = focused_response;
            self.shapes = output.shapes;
            self.row_ids = row_ids;
            self.row_rects = row_rects;
            observed.expect("picker rendered")
        }

        fn focused_hit(&self) -> Rect {
            let (id, response) = self.focused_response.expect("current render-pass option response");
            assert_eq!(Some(id), self.focus.current);
            let (registered, place) = self.focus.focused().expect("current focus row");
            assert_eq!(place, Place::Page);
            // These fixtures query completely visible rows. This also rejects
            // an accidentally fallen-back previous response during motion.
            assert!((registered.min - response.min).length() < 0.01
                && (registered.max - response.max).length() < 0.01);
            response
        }

        fn focus_pill(&self, opacity: f32) -> Rect {
            let fill = SpPalette::FOCUS_BG.gamma_multiply(opacity);
            let mut rects = flatten_clipped_shapes(&self.shapes).into_iter().filter_map(|shape| {
                if let egui::Shape::Rect(r) = shape && r.fill == fill { Some(r.rect) } else { None }
            });
            let pill = rects.next().expect("real painted focus fill");
            assert!(rects.next().is_none(), "only one focused option gets the animated fill");
            pill
        }
    }

    #[test]
    fn m34k_disabled_owned_picker_keeps_saved_label_and_never_selects_disabled_row() {
        let confirm = ||W07PickerInput { confirm:true, ..Default::default() };
        let disabled=[true,false,true];
        for (scale,pct) in [(1.0,100u8),(1.42,125),(1.5,150)] {
            for options in [["As Mouse","As Right Stick · Unavailable","Cancel"],
                ["作为鼠标","作为右摇杆 · 不可用","取消"]] {
                let mut picker=W07Picker::new(true);
                picker.screen=Rect::from_min_size(Pos2::ZERO,vec2(780.,750.));
                super::super::settings_paint::publish_native_text_scale(&picker.ctx,pct);
                // Saved mode is now unavailable. Keep its label/selection
                // mark but never grant default focus or an interactive hit.
                let (open,_)=picker.frame_mask(3,"Gyro",&options,Some(&disabled),1,scale,confirm());
                assert_eq!(open,SpDropdownOutcome::Open);
                assert_eq!(picker.focus.current,Some(picker.row_ids[0]));
                assert!(!picker.focus.exists(picker.row_ids[1]));
                assert!(flatten_clipped_shapes(&picker.shapes).into_iter().any(|shape|
                    matches!(shape,egui::Shape::Text(text) if text.galley.job.text==options[1] && !text.galley.elided)));
                // Navigation crosses the unavailable row without making
                // its logical focus or hit target eligible.
                assert_eq!(picker.frame_mask(3,"Gyro",&options,Some(&disabled),1,scale,
                    W07PickerInput {dir:Some(super::super::super::focus::Dir::Down),..Default::default()}).0,
                    SpDropdownOutcome::Open);
                assert_eq!(picker.focus.current,Some(picker.row_ids[2]));
                // A stale controller target or Enter on the disabled item
                // can neither close the picker nor confirm a replacement.
                picker.focus.current=Some(picker.row_ids[1]);
                assert_eq!(picker.frame_mask(3,"Gyro",&options,Some(&disabled),1,scale,confirm()).0,
                    SpDropdownOutcome::Open);
                picker.focus.current=Some(picker.row_ids[1]);
                let enter=W07PickerInput {confirm:true,events:vec![egui::Event::Key {
                    key:egui::Key::Enter,physical_key:Some(egui::Key::Enter),pressed:true,
                    repeat:false,modifiers:egui::Modifiers::NONE
                }],..Default::default()};
                assert_eq!(picker.frame_mask(3,"Gyro",&options,Some(&disabled),1,scale,enter).0,
                    SpDropdownOutcome::Open);
                let _=picker.frame_mask(3,"Gyro",&options,Some(&disabled),1,scale,
                    W07PickerInput {events:vec![egui::Event::Key {key:egui::Key::Enter,
                        physical_key:Some(egui::Key::Enter),pressed:false,repeat:false,
                        modifiers:egui::Modifiers::NONE}],..Default::default()});
                assert!(picker.row_rects[1].is_positive());
                let at=picker.row_rects[1].center();
                let (open,press)=picker.frame_mask(3,"Gyro",&options,Some(&disabled),1,scale,w19_pointer(at,true,0.02));
                assert_eq!(open,SpDropdownOutcome::Open);
                assert!(press.pointer.is_some_and(|p|p.option.is_none()),
                    "disabled pointer press must not own a selection/confirmation cue");
                assert_eq!(picker.frame_mask(3,"Gyro",&options,Some(&disabled),1,scale,w19_pointer(at,false,0.02)).0,
                    SpDropdownOutcome::Open);
                assert_eq!(picker.frame_mask(3,"Gyro",&options,Some(&disabled),1,scale,confirm()).0,
                    SpDropdownOutcome::Selected(0));
                picker.frame_mask(3,"Gyro",&options,Some(&disabled),1,scale,Default::default());
                assert_eq!(picker.frame_mask(3,"Gyro",&options,Some(&disabled),1,scale,
                    W07PickerInput {back:true,..Default::default()}).0,SpDropdownOutcome::Cancelled);
            }
        }
    }

    #[test]
    fn m34k_picker_capability_change_retires_pending_pointer_and_controller_input() {
        let mut picker=W07Picker::new(true);
        let options=["As Mouse","As Right Stick","Cancel"];
        let available=[true,true,true];
        let unavailable=[true,false,true];
        let (_,first)=picker.frame_mask(5,"Gyro",&options,Some(&available),1,1.0,Default::default());
        let at=picker.row_rects[1].center();
        let (_,held)=picker.frame_mask(5,"Gyro",&options,Some(&available),1,1.0,w19_pointer(at,true,0.02));
        assert!(held.pointer.is_some_and(|press|press.option==Some(1)));
        let (open,changed)=picker.frame_mask(5,"Gyro",&options,Some(&unavailable),1,1.0,w19_pointer(at,false,0.02));
        assert_eq!(open,SpDropdownOutcome::Open);
        assert_ne!(first.generation,changed.generation);
        assert_eq!(picker.focus.current,Some(picker.row_ids[0]));
        let at=picker.row_rects[1].center();
        picker.frame_mask(5,"Gyro",&options,Some(&unavailable),1,1.0,w19_pointer(at,true,0.02));
        assert_eq!(picker.frame_mask(5,"Gyro",&options,Some(&available),1,1.0,w19_pointer(at,false,0.02)).0,
            SpDropdownOutcome::Open,"restored capability cannot inherit old disabled pointer press");
        assert_eq!(picker.frame_mask(5,"Gyro",&options,Some(&unavailable),1,1.0,
            W07PickerInput {confirm:true,..Default::default()}).0,SpDropdownOutcome::Open);
        assert_eq!(picker.frame_mask(5,"Gyro",&options,Some(&available),1,1.0,
            W07PickerInput {confirm:true,..Default::default()}).0,SpDropdownOutcome::Open);
        assert_eq!(picker.frame_mask(5,"Gyro",&options,Some(&available),1,1.0,
            W07PickerInput {confirm:true,..Default::default()}).0,SpDropdownOutcome::Selected(1));
    }

    #[test]
    fn w07_dropdown_owner_generation_and_single_commit() {
        for title in ["Same title", ""] {
            let mut picker = W07Picker::new(true);
            let options = ["A", "B", "C"];
            let confirm = || W07PickerInput {
                confirm: true,
                ..Default::default()
            };
            let first = picker.frame(1, title, &options, 1, 1.0, confirm());
            assert_eq!(first.0, SpDropdownOutcome::Open, "opening A");
            let first_id = picker.focus.current;
            let second = picker.frame(2, title, &options, 2, 1.0, confirm());
            assert_eq!(second.0, SpDropdownOutcome::Open, "no cross-owner A");
            let second_id = picker.focus.current;
            assert_ne!(first_id, second_id);
            assert_eq!(second.1.pose(picker.now, true), 1.0);
            let removed = picker.frame(2, title, &["A", "B"], 2, 1.0, confirm());
            assert_eq!(
                removed.0,
                SpDropdownOutcome::Open,
                "stale A after deleting C"
            );
            assert_ne!(second_id, picker.focus.current);
            assert_ne!(removed.1.generation, second.1.generation);
            assert_eq!(
                picker.frame(2, title, &["A", "B"], 2, 1.0, confirm()).0,
                SpDropdownOutcome::Selected(1)
            );
            assert_eq!(picker.focus.current, Some(picker.return_to));
            let reopen = picker.frame(2, title, &["A", "B"], 2, 1.0, confirm());
            assert_eq!(reopen.0, SpDropdownOutcome::Open);
            assert_ne!(removed.1.generation, reopen.1.generation);
        }
    }

    #[test]
    fn w19_dropdown_motion_tracks_actual_rows_and_back_wins() {
        use super::super::super::focus::Dir;
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let options = ["A", "B", "C"];
            let mut picker = W07Picker::new(false);
            let entry = picker
                .frame(1, "Picker", &options, 0, scale, Default::default())
                .1;
            let first_id = picker.focus.current.unwrap();
            let hit = picker.focused_hit();
            let first_pill = picker.focus_pill(entry.pose(picker.now, false));
            assert!(entry.pose(picker.now, false) < 1.0);
            // First-frame fill is vertically aligned with its actual hit;
            // focus settle changes only the horizontal inset.
            assert!((first_pill.top() - hit.top()).abs() < 0.01);
            assert!((first_pill.bottom() - hit.bottom()).abs() < 0.01);
            assert!(first_pill.width() < hit.width());
            let next = picker.frame(1, "Picker", &options, 0, scale, Default::default());
            assert_eq!(picker.focus.current, Some(first_id));
            let moved = picker.focused_hit();
            let moved_pill = picker.focus_pill(next.1.pose(picker.now, false));
            let offset = (next.1.pose(picker.now, false) - entry.pose(entry.opened, false))
                * 8.0 * scale;
            assert!(offset > 0.0);
            assert!((moved.top() - hit.top() - offset).abs() < 0.01);
            assert!((moved_pill.top() - moved.top()).abs() < 0.01);
            assert!((moved_pill.bottom() - moved.bottom()).abs() < 0.01);
            assert!((moved_pill.top() - first_pill.top() - offset).abs() < 0.01);
            assert!(moved_pill.width() > first_pill.width() && moved_pill.width() <= moved.width());
            let moved_focus = picker.frame(
                1,
                "Picker",
                &options,
                0,
                scale,
                W07PickerInput {
                    dir: Some(Dir::Down),
                    ..Default::default()
                },
            );
            assert_ne!(picker.focus.current, Some(first_id));
            let new_hit = picker.focused_hit();
            let new_pill = picker.focus_pill(moved_focus.1.pose(picker.now, false));
            assert_eq!(moved_focus.1.focused, picker.focus.current);
            assert!(new_hit.top() > moved.bottom() - 0.01);
            assert!((new_pill.top() - new_hit.top()).abs() < 0.01);
            assert!((new_pill.bottom() - new_hit.bottom()).abs() < 0.01);
            let dismiss = picker.frame(
                1,
                "Picker",
                &options,
                0,
                scale,
                W07PickerInput {
                    confirm: true,
                    back: true,
                    ..Default::default()
                },
            );
            assert_eq!(dismiss.0, SpDropdownOutcome::Open);
            assert!(dismiss.1.exit.is_some());
            assert!(picker.focus.focused().is_none() && picker.focused_response.is_none());
            let during = picker.frame(
                1,
                "Picker",
                &options,
                0,
                scale,
                W07PickerInput {
                    confirm: true,
                    ..Default::default()
                },
            );
            assert_eq!(during.0, SpDropdownOutcome::Open);
            assert!(during.1.pose(picker.now, false) < dismiss.1.pose(picker.now - 0.05, false));
            assert!(picker.focus.focused().is_none() && picker.focused_response.is_none());
            paint::set_reduced_motion_ctx(&picker.ctx, true);
            assert_eq!(
                picker
                    .frame(1, "Picker", &options, 0, scale, Default::default())
                    .0,
                SpDropdownOutcome::Cancelled
            );
            assert_eq!(picker.focus.current, Some(picker.return_to));
        }
    }

    fn w07_pointer_button(pos: Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn w19_pointer(pos: Pos2, pressed: bool, elapsed: f64) -> W07PickerInput {
        W07PickerInput {
            elapsed: Some(elapsed),
            events: if pressed {
                vec![egui::Event::PointerMoved(pos), w07_pointer_button(pos, true)]
            } else {
                vec![w07_pointer_button(pos, false)]
            },
            ..Default::default()
        }
    }

    #[test]
    fn w19_dropdown_visible_row_centres_and_edges_at_fake_clock_and_scale() {
        let options = ["A", "B", "C"];
        for scale in [1.0, 1.25, 1.5, 1.42] {
            for ms in [0, 16, 40, 80, 159, 160] {
                for at_edge in [false, true] {
                    let mut picker = W07Picker::new(false);
                    let (_, first) = picker.frame(
                        1, "Picker", &options, 0, scale,
                        W07PickerInput { elapsed: Some(0.0), ..Default::default() },
                    );
                    let first_row = picker.focused_hit();
                    let t = f64::from(ms) / 1000.0;
                    let shift = (first.pose(first.opened + t, false)
                        - first.pose(first.opened, false)) * 8.0 * scale;
                    let point = pos2(first_row.center().x, if at_edge {
                        // Just inside the actually drawn second row.
                        first_row.bottom() + shift + 0.25 * scale
                    } else {
                        first_row.center().y + shift
                    });
                    let pressed = picker.frame(1, "Picker", &options, 0, scale, w19_pointer(point, true, t));
                    assert_eq!(pressed.0, SpDropdownOutcome::Open);
                    let released = picker.frame(1, "Picker", &options, 0, scale, w19_pointer(point, false, 0.0));
                    assert_eq!(
                        released.0, SpDropdownOutcome::Selected(if at_edge { 1 } else { 0 }),
                        "scale={scale} enter={ms}ms edge={at_edge}"
                    );
                }
            }
        }
    }

    #[test]
    fn w19_dropdown_motion_can_hold_same_row_but_never_cross_boundary() {
        let options = ["A", "B", "C"];
        for (end, expected) in [(0.080, SpDropdownOutcome::Selected(1)), (0.160, SpDropdownOutcome::Open)] {
            let mut picker = W07Picker::new(false);
            let first = picker.frame(1, "Picker", &options, 0, 1.5, Default::default()).1;
            let hit = picker.focused_hit();
            // The static (rest) #1/#2 boundary lies below the 0ms row edge.
            // At 40 and 80ms, this point is in #2, but at rest it is inside #1.
            let rest_boundary = hit.bottom() + (1.0 - first.pose(first.opened, false)) * 8.0 * 1.5;
            let point = pos2(hit.center().x, rest_boundary - 1.5 * 1.5);
            picker.frame(1, "Picker", &options, 0, 1.5, w19_pointer(point, true, 0.040));
            assert_eq!(
                picker.frame(1, "Picker", &options, 0, 1.5, w19_pointer(point, false, end - 0.040)).0,
                expected,
            );
        }
    }

    fn w19_wheel() -> egui::Event {
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, -65.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn w19_dropdown_scroll_and_mixed_trajectories_revoke_pointer_and_a() {
        let mut picker = W07Picker::new(true);
        let options = ["Choice"; 24];
        picker.frame(1, "", &options, 0, 1.42, Default::default());
        let row = picker.focused_hit();
        let point = row.center();
        picker.frame(1, "", &options, 0, 1.42, w19_pointer(point, true, 0.02));
        let wheel = picker.frame(1, "", &options, 0, 1.42, W07PickerInput {
            confirm: true,
            events: vec![w19_wheel(), w07_pointer_button(point, false)],
            ..Default::default()
        });
        assert_eq!(wheel.0, SpDropdownOutcome::Open, "wheel+A+release cannot select");
        assert!(wheel.1.pointer.is_none() && wheel.1.scroll > 0.0);

        let options = ["A", "B", "C"];
        picker.frame(2, "Picker", &options, 0, 1.0, Default::default());
        let row = picker.focused_hit();
        let point = row.center();
        picker.frame(2, "Picker", &options, 0, 1.0, w19_pointer(point, true, 0.02));
        let bounced = picker.frame(2, "Picker", &options, 0, 1.0, W07PickerInput {
            events: vec![
                egui::Event::PointerMoved(pos2(point.x, row.bottom() + 2.0)),
                egui::Event::PointerMoved(point),
                w07_pointer_button(point, false),
            ],
            ..Default::default()
        });
        assert_eq!(bounced.0, SpDropdownOutcome::Open, "out and back in one pass revokes");
        picker.frame(2, "Picker", &options, 0, 1.0, w19_pointer(point, true, 0.02));
        assert_eq!(
            picker.frame(2, "Picker", &options, 0, 1.0, w19_pointer(point, false, 0.02)).0,
            SpDropdownOutcome::Selected(0),
        );
    }

    #[test]
    fn m30h_owned_binding_picker_refit_reveals_same_focused_row() {
        use super::super::super::focus::Dir;
        let english = [
            "A", "B", "X", "Y", "Left bumper", "Right bumper", "View", "Menu", "Guide",
            "Left stick", "Right stick", "D-pad up", "D-pad down", "D-pad left",
            "D-pad right", "Left trigger", "Right trigger",
        ];
        let chinese = [
            "A 键", "B 键", "X 键", "Y 键", "左缓冲键", "右缓冲键", "视图", "菜单", "主页",
            "左摇杆", "右摇杆", "十字键上", "十字键下", "十字键左",
            "十字键右", "左扳机", "右扳机",
        ];
        let confirm = || W07PickerInput { confirm: true, ..Default::default() };
        let large = Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 760.0));
        let narrow = Rect::from_min_size(Pos2::ZERO, vec2(540.0, 420.0));
        for (title, options) in [("Select binding", &english), ("选择绑定", &chinese)] {
            for old_touch in [false, true] {
                let mut picker = W07Picker::new(true);
                picker.screen = large;
                picker.frame(1, title, options, 11, 1.42, Default::default());
                let (_, before) = picker.frame(1, title, options, 11, 1.42, W07PickerInput {
                    dir: Some(Dir::Down), ..Default::default()
                });
                let target = picker.focus.current;
                let point = picker.focused_hit().center();
                let touch = |phase| egui::Event::Touch {
                    device_id: egui::TouchDeviceId(1), id: egui::TouchId(1),
                    phase, pos: point, force: None,
                };
                if old_touch {
                    let (_, pressed) = picker.frame(1, title, options, 11, 1.42, W07PickerInput {
                        events: vec![touch(egui::TouchPhase::Start), w07_pointer_button(point, true)],
                        ..Default::default()
                    });
                    assert!(pressed.pointer.is_some(), "original touch is actually owned");
                }

                picker.screen = narrow;
                let refit_input = if old_touch {
                    W07PickerInput {
                        confirm: true,
                        events: vec![touch(egui::TouchPhase::End), w07_pointer_button(point, false)],
                        ..Default::default()
                    }
                } else {
                    Default::default() // reveal on reflow, without requiring navigation or A
                };
                let (outcome, refit) = picker.frame(1, title, options, 11, 1.5, refit_input);
                assert_eq!(outcome, SpDropdownOutcome::Open);
                assert_eq!(refit.generation, before.generation);
                assert_eq!(picker.focus.current, target, "typed focus, not the selected neighbor");
                assert!(refit.pointer.is_none(), "old geometry cannot own the release");
                let rest = refit.owned_rest.as_ref().expect("owned rest geometry");
                let geometry_with_old_scroll = SpDropdownGeometry {
                    list: rest.list, clip: rest.list.intersect(rest.viewport),
                    row_offsets: &rest.row_offsets,
                    scroll: before.scroll,
                };
                assert!(!geometry_with_old_scroll.selectable(12), "old pixel offset conceals row");
                let pill = picker.focus_pill(1.0);
                assert!(geometry_with_old_scroll.clip.contains_rect(pill), "actual focus is painted and clipped");
                assert!((pill.center().y - SpDropdownGeometry {
                    scroll: refit.scroll, ..geometry_with_old_scroll
                }.row(12).center().y).abs() < 0.01, "paint is on the retained typed row");

                // A in a subsequent refit must not activate even when the row would be visible.
                picker.screen = Rect::from_min_size(Pos2::ZERO, vec2(540.0, 430.0));
                assert_eq!(picker.frame(1, title, options, 11, 1.5, confirm()).0, SpDropdownOutcome::Open);
                assert_eq!(picker.focus.current, target);
                assert_eq!(picker.frame(1, title, options, 11, 1.5, confirm()).0, SpDropdownOutcome::Selected(12));
                assert_eq!(picker.focus.current, Some(picker.return_to));
            }
        }

        let mut picker = W07Picker::new(true);
        picker.screen = large;
        let (_, before) = picker.frame(1, "Select binding", &english, 12, 1.42, Default::default());
        picker.screen = narrow;
        let (_, scrolled) = picker.frame(1, "Select binding", &english, 12, 1.5, W07PickerInput {
            events: vec![egui::Event::PointerMoved(narrow.center()), w19_wheel()],
            ..Default::default()
        });
        assert!((scrolled.scroll - before.scroll - 65.0).abs() < 0.01, "wheel takes precedence over refit reveal");
        let (_, idle) = picker.frame(1, "Select binding", &english, 12, 1.5, Default::default());
        assert_eq!(idle.scroll, scrolled.scroll, "do not snap back after an active scroll");
    }

    #[test]
    fn w19_dropdown_second_finger_disarms_until_fresh_press() {
        let mut picker = W07Picker::new(true);
        let options = ["A", "B", "C"];
        picker.frame(1, "Picker", &options, 0, 1.0, Default::default());
        let point = picker.focused_hit().center();
        let touch = |id, phase| egui::Event::Touch {
            device_id: egui::TouchDeviceId(1),
            id: egui::TouchId(id),
            phase,
            pos: point,
            force: None,
        };
        picker.frame(1, "Picker", &options, 0, 1.0, W07PickerInput {
            events: vec![touch(1, egui::TouchPhase::Start), w07_pointer_button(point, true)],
            ..Default::default()
        });
        let mixed = picker.frame(1, "Picker", &options, 0, 1.0, W07PickerInput {
            events: vec![touch(2, egui::TouchPhase::Start)],
            ..Default::default()
        });
        assert!(mixed.1.pointer.is_none());
        let release = picker.frame(1, "Picker", &options, 0, 1.0, W07PickerInput {
            events: vec![
                touch(1, egui::TouchPhase::End),
                touch(2, egui::TouchPhase::End),
                w07_pointer_button(point, false),
            ],
            ..Default::default()
        });
        assert_eq!(release.0, SpDropdownOutcome::Open);
        picker.frame(1, "Picker", &options, 0, 1.0, w19_pointer(point, true, 0.02));
        assert_eq!(
            picker.frame(1, "Picker", &options, 0, 1.0, w19_pointer(point, false, 0.02)).0,
            SpDropdownOutcome::Selected(0),
        );
    }

    #[test]
    fn w19_dropdown_back_disarms_entire_exit_and_reopen_rejects_old_release() {
        let mut picker = W07Picker::new(false);
        let options = ["A", "B", "C"];
        picker.frame(1, "Picker", &options, 0, 1.42, Default::default());
        let point = picker.focused_hit().center();
        picker.frame(1, "Picker", &options, 0, 1.42, w19_pointer(point, true, 0.04));
        let closed = picker.frame(1, "Picker", &options, 0, 1.42, W07PickerInput {
            back: true, confirm: true, elapsed: Some(0.04), ..Default::default()
        });
        assert_eq!(closed.0, SpDropdownOutcome::Open);
        assert!(closed.1.exit.is_some() && closed.1.pointer.is_none());
        assert!(closed.1.pose(picker.now + 0.129, false) > 0.0);
        assert_eq!(
            picker.frame(1, "Picker", &options, 0, 1.42, W07PickerInput {
                confirm: true, elapsed: Some(0.129), ..Default::default()
            }).0,
            SpDropdownOutcome::Open,
        );
        assert_eq!(
            picker.frame(1, "Picker", &options, 0, 1.42, W07PickerInput {
                elapsed: Some(0.0011), ..Default::default()
            }).0,
            SpDropdownOutcome::Cancelled,
        );
        let reopened = picker.frame(1, "Picker", &options, 0, 1.42, w19_pointer(point, false, 0.01));
        assert_eq!(reopened.0, SpDropdownOutcome::Open);
        assert_ne!(reopened.1.generation, closed.1.generation);
    }

    #[test]
    fn w19_dropdown_real_clip_rejects_partial_and_accepts_short_tall_row() {
        let list = Rect::from_min_size(pos2(5.0, 10.0), vec2(80.0, 80.0));
        let clip = list.intersect(Rect::from_min_max(pos2(0.0, 24.0), pos2(100.0, 90.0)));
        let offsets = [0.0, 40.0, 80.0];
        let geometry = SpDropdownGeometry { list, clip, row_offsets: &offsets, scroll: 0.0 };
        assert!(geometry.hits(0, pos2(10.0, 30.0)));
        assert!(!geometry.selectable(0), "partly clipped row cannot commit");
        assert!(!geometry.hits(0, pos2(10.0, 50.0)));
        assert!(geometry.hits(1, pos2(10.0, 50.0)) && geometry.selectable(1));
        let clip = Rect::from_min_max(pos2(5.0, 18.0), pos2(85.0, 45.0));
        let short = SpDropdownGeometry { clip, ..geometry };
        assert!(short.selectable(0), "viewport wholly inside taller row allows the maximal slice");
    }

    #[test]
    fn w07_dropdown_touch_drag_scroll_and_fresh_tap() {
        let options = ["Scrollable choice"; 24];
        let mut picker = W07Picker::new(true);
        let start = pos2(450.0, 315.0);
        let end = pos2(450.0, 240.0);
        picker.frame(1, "", &options, 0, 1.42, Default::default());
        picker.frame(
            1,
            "",
            &options,
            0,
            1.42,
            W07PickerInput {
                events: vec![
                    egui::Event::PointerMoved(start),
                    w07_pointer_button(start, true),
                ],
                ..Default::default()
            },
        );
        let dragging = picker.frame(
            1,
            "",
            &options,
            0,
            1.42,
            W07PickerInput {
                events: vec![egui::Event::PointerMoved(end)],
                ..Default::default()
            },
        );
        assert!(dragging.1.scroll > 0.0);
        let release = picker.frame(
            1,
            "",
            &options,
            0,
            1.42,
            W07PickerInput {
                events: vec![w07_pointer_button(end, false)],
                ..Default::default()
            },
        );
        assert_eq!(
            release.0,
            SpDropdownOutcome::Open,
            "drag release never activates"
        );
        assert_eq!(release.1.scroll, dragging.1.scroll);
        let wheel = picker.frame(
            1,
            "",
            &options,
            0,
            1.42,
            W07PickerInput {
                events: vec![egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(0.0, -65.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
        );
        assert!(wheel.1.scroll > release.1.scroll);
        let next_owner = picker.frame(2, "", &options, 0, 1.42, Default::default());
        assert_eq!(
            next_owner.1.scroll, 0.0,
            "scroll belongs to the current owner"
        );
        let tap = picker.focused_hit().center();
        picker.frame(
            2,
            "",
            &options,
            0,
            1.42,
            W07PickerInput {
                events: vec![
                    egui::Event::PointerMoved(tap),
                    w07_pointer_button(tap, true),
                ],
                ..Default::default()
            },
        );
        let picked = picker.frame(
            2,
            "",
            &options,
            0,
            1.42,
            W07PickerInput {
                events: vec![w07_pointer_button(tap, false)],
                ..Default::default()
            },
        );
        assert_eq!(picked.0, SpDropdownOutcome::Selected(0));
        assert_eq!(picker.focus.current, Some(picker.return_to));
    }

    #[test]
    fn w07_dropdown_outside_release_belongs_to_its_owner() {
        let mut picker = W07Picker::new(true);
        let options = ["A", "B", "C"];
        let outside = pos2(15.0, 15.0);
        let press = || W07PickerInput {
            events: vec![
                egui::Event::PointerMoved(outside),
                w07_pointer_button(outside, true),
            ],
            ..Default::default()
        };
        let release = || W07PickerInput {
            confirm: true,
            events: vec![w07_pointer_button(outside, false)],
            ..Default::default()
        };
        picker.frame(1, "Shared", &options, 0, 1.0, Default::default());
        picker.frame(1, "Shared", &options, 0, 1.0, press());
        assert_eq!(
            picker.frame(2, "Shared", &options, 0, 1.0, release()).0,
            SpDropdownOutcome::Open
        );
        picker.frame(2, "Shared", &options, 0, 1.0, press());
        assert_eq!(
            picker.frame(2, "Shared", &options, 0, 1.0, release()).0,
            SpDropdownOutcome::Cancelled
        );
        assert_eq!(picker.focus.current, Some(picker.return_to));
    }

    fn assert_shape_finite(shape: &egui::Shape) {
        match shape {
            egui::Shape::Vec(children) => {
                for child in children {
                    assert_shape_finite(child);
                }
            }
            egui::Shape::Rect(r) => {
                assert!(rect_is_finite(r.rect), "non-finite rect shape: {:?}", r.rect);
                assert!(r.stroke.width.is_finite(), "non-finite rect stroke width");
            }
            egui::Shape::Circle(c) => {
                assert!(
                    c.center.x.is_finite()
                        && c.center.y.is_finite()
                        && c.radius.is_finite()
                        && c.radius >= 0.0,
                    "non-finite circle shape: {c:?}"
                );
                assert!(c.stroke.width.is_finite(), "non-finite circle stroke width");
            }
            egui::Shape::LineSegment { points, stroke } => {
                assert!(
                    points[0].x.is_finite()
                        && points[0].y.is_finite()
                        && points[1].x.is_finite()
                        && points[1].y.is_finite()
                        && stroke.width.is_finite(),
                    "non-finite line segment"
                );
            }
            egui::Shape::Path(path) => {
                for pt in &path.points {
                    assert!(pt.x.is_finite() && pt.y.is_finite(), "non-finite path point: {pt:?}");
                }
                assert!(path.stroke.width.is_finite(), "non-finite path stroke width");
            }
            egui::Shape::Text(t) => {
                assert!(t.pos.x.is_finite() && t.pos.y.is_finite(), "non-finite text pos");
            }
            egui::Shape::Mesh(m) => {
                for v in &m.vertices {
                    assert!(
                        v.pos.x.is_finite() && v.pos.y.is_finite(),
                        "non-finite mesh vertex: {:?}",
                        v.pos
                    );
                }
            }
            _ => {}
        }
    }

    fn assert_all_shapes_finite(shapes: &[egui::epaint::ClippedShape]) {
        for clipped in shapes {
            assert_shape_finite(&clipped.shape);
        }
    }

    fn collect_flat_shapes<'a>(shape: &'a egui::Shape, out: &mut Vec<&'a egui::Shape>) {
        if let egui::Shape::Vec(children) = shape {
            for child in children {
                collect_flat_shapes(child, out);
            }
        } else {
            out.push(shape);
        }
    }

    fn flatten_clipped_shapes(shapes: &[egui::epaint::ClippedShape]) -> Vec<&egui::Shape> {
        let mut flat = Vec::new();
        for clipped in shapes {
            collect_flat_shapes(&clipped.shape, &mut flat);
        }
        flat
    }

    #[test]
    fn toggle_motion_is_elastic_in_both_directions_and_interruptible() {
        assert!(toggle_thumb_fraction(true, 0.75, false) > 1.1);
        assert!(toggle_thumb_fraction(false, 0.25, false) < -0.1);
        assert_eq!(toggle_thumb_fraction(true, 0.75, true), 1.0);
        assert_eq!(toggle_thumb_fraction(false, f32::NAN, false), 0.0);
        let mut motion = ToggleMotion::settled(false, 1.0);
        assert_eq!(motion.advance(true, 1.0, true), (TogglePosition::endpoint(false), true));
        let (overshoot, active) = motion.advance(true, 1.15, true);
        assert!(active && overshoot.thumb > 1.1);
        assert!((0.75..1.0).contains(&overshoot.rail));
        assert_eq!(motion.advance(false, 1.15, true), (overshoot, true));
        assert_eq!(motion.advance(false, 1.36, true), (TogglePosition::endpoint(false), false));
        assert_eq!(motion.advance(true, 1.4, false), (TogglePosition::endpoint(true), false));
        assert_eq!(motion.advance(true, 1.5, true), (TogglePosition::endpoint(true), false));
    }

    #[test]
    fn w14_toggle_sample_reverses_at_80ms_and_finishes_200ms_after_retarget() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let a = Id::new("w14-a");
        let b = Id::new("w14-b");
        let mut sample = |time, id, enabled, moving| {
            let mut out = (f32::NAN, f32::NAN);
            let mut frame = ctx.run_ui(egui::RawInput { time: Some(time), focused: true, ..Default::default() }, |ui| {
                out = toggle_motion_sample(ui.ctx(), id, enabled, moving);
            });
            textures.finish(&mut frame);
            out
        };
        assert_eq!(sample(1.0, a, false, true), (0.0, 0.0));
        assert_eq!(sample(1.01, a, true, true), (0.0, 0.0));
        let before = sample(1.09, a, true, true);
        let reversed = sample(1.09, a, false, true);
        assert!((before.0 - reversed.0).abs() < 0.0001 && (before.1 - reversed.1).abs() < 0.0001);
        assert_eq!(sample(1.291, a, false, true), (0.0, 0.0));
        assert_eq!(sample(1.30, b, true, true), (1.0, 1.0));
        assert_eq!(sample(1.31, a, true, true), (1.0, 1.0)); // absence reentry
        assert_eq!(sample(1.32, a, false, false), (0.0, 0.0)); // reduced/inactive
    }

    #[test]
    fn w14_selection_rejects_clipped_row_except_full_short_viewport() {
        let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(140.0, 100.0));
        assert!(selection_row_visible(Rect::from_min_size(pos2(0.0,20.0), vec2(140.0,45.0)),clip));
        assert!(!selection_row_visible(Rect::from_min_size(pos2(0.0,80.0), vec2(140.0,45.0)),clip));
        assert!(!selection_row_visible(Rect::from_min_size(pos2(0.0,-20.0), vec2(140.0,45.0)),clip));
        assert!(selection_row_visible(Rect::from_min_size(pos2(0.0,-20.0), vec2(140.0,140.0)),clip));
    }

    #[test]
    fn toggle_geometry_matches_re_38x22_and_animates_16px() {
        let container = Rect::from_min_size(pos2(10.0, 20.0), vec2(300.0, 48.0));
        let track = toggle_track_rect(container, 1.0);
        assert!((track.width() - SpMetrics::TOGGLE_WIDTH).abs() < 1e-4);
        assert!((track.height() - SpMetrics::TOGGLE_HEIGHT).abs() < 1e-4);
        assert!((track.right() - container.right()).abs() < 1e-4);
        assert!((track.center().y - container.center().y).abs() < 1e-4);

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));

        // OFF idle (`anim_t = 0.0`): translucent track + thumb at left edge.
        let mut out_off = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            sp_toggle(ui.painter(), track, false, false, 0.0, 1.0);
        });
        textures.finish(&mut out_off);
        assert_all_shapes_finite(&out_off.shapes);
        let off_track = out_off
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.fill.a() > 0 => Some(r),
                _ => None,
            })
            .expect("OFF toggle track rect");
        assert_eq!(off_track.fill, SpPalette::SURFACE_TRANSLUCENT_15);
        assert!((off_track.rect.width() - 38.0).abs() < 1e-4);
        assert!((off_track.rect.height() - 22.0).abs() < 1e-4);
        let off_thumb = out_off
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Circle(c) if c.fill == SpPalette::FOCUS_BG => Some(*c),
                _ => None,
            })
            .expect("OFF toggle white thumb");
        assert!((off_thumb.radius * 2.0 - SpMetrics::TOGGLE_THUMB_DIAMETER).abs() < 1e-4);

        // OFF focused (`anim_t = 0.0`): `#23262e` track fill.
        let mut out_off_focus = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            sp_toggle(ui.painter(), track, false, true, 0.0, 1.0);
        });
        textures.finish(&mut out_off_focus);
        let off_focus_fill = out_off_focus
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.fill.a() > 0 => Some(r.fill),
                _ => None,
            })
            .expect("OFF focused toggle track");
        assert_eq!(off_focus_fill, SpPalette::GREYNEUTRAL_6);

        // ON (`anim_t = 1.0`): `#1a9fff` fill + exact `16px` thumb travel.
        let mut out_on = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            sp_toggle(ui.painter(), track, true, false, 1.0, 1.0);
        });
        textures.finish(&mut out_on);
        assert_all_shapes_finite(&out_on.shapes);
        let on_fill = out_on
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.fill.a() > 0 => Some(r.fill),
                _ => None,
            })
            .expect("ON toggle track");
        assert_eq!(on_fill, SpPalette::BLUE_8);
        let on_thumb = out_on
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Circle(c) if c.fill == SpPalette::FOCUS_BG => Some(*c),
                _ => None,
            })
            .expect("ON toggle white thumb");
        assert!((on_thumb.radius * 2.0 - SpMetrics::TOGGLE_THUMB_DIAMETER).abs() < 1e-4);
        assert!(
            ((on_thumb.center.x - off_thumb.center.x) - SpMetrics::TOGGLE_TRAVEL_PX).abs() < 1e-4,
            "expected exact 16px thumb travel, got {}",
            on_thumb.center.x - off_thumb.center.x
        );

        // Both actual painter directions travel beyond their endpoint, within
        // the local expanded clip; the old clamped/linear path fails this.
        for (enabled, anim_t, endpoint, direction) in [
            (true, 0.75, on_thumb.center.x, 1.0),
            (false, 0.25, off_thumb.center.x, -1.0),
        ] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                sp_toggle(ui.painter(), track, enabled, false, anim_t, 1.0);
            });
            textures.finish(&mut out);
            let clipped = out.shapes.iter().find(|shape| {
                matches!(&shape.shape, egui::Shape::Circle(c) if c.fill == SpPalette::FOCUS_BG)
            }).expect("elastic thumb");
            let egui::Shape::Circle(c) = &clipped.shape else { unreachable!() };
            let d = (c.center.x - endpoint) * direction;
            assert!(d > 1.0 && d < 4.0, "{d}");
            assert!(track.expand(5.0).contains_rect(clipped.clip_rect));
        }

        // Reduced motion snaps mid-flight `anim_t = 0.35` straight to ON (`1.0`) endpoint.
        paint::set_reduced_motion_ctx(&ctx, true);
        let mut out_rm = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            sp_toggle(ui.painter(), track, true, false, 0.35, 1.0);
        });
        textures.finish(&mut out_rm);
        let rm_thumb = out_rm
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Circle(c) if c.fill == SpPalette::FOCUS_BG => Some(*c),
                _ => None,
            })
            .expect("reduced-motion toggle thumb");
        assert!((rm_thumb.center.x - on_thumb.center.x).abs() < 1e-4);

        // Non-finite rect emits zero shapes.
        let mut out_nan = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            sp_toggle(
                ui.painter(),
                Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(38.0, 22.0)),
                true,
                true,
                f32::NAN,
                f32::NAN,
            );
        });
        textures.finish(&mut out_nan);
        assert!(out_nan.shapes.is_empty());
    }

    #[test]
    fn w120_toggle_rail_is_distinct_from_elastic_thumb_and_clipped_at_eased_edge() {
        let track = Rect::from_min_size(pos2(40.0, 30.0), vec2(38.0, 22.0));
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            sp_toggle(ui.painter(), track, true, false, 0.5, 1.0);
        });
        textures.finish(&mut out);
        let blue = out.shapes.iter().find(|shape| {
            matches!(&shape.shape, egui::Shape::Rect(r) if r.rect == track && r.fill == SpPalette::BLUE_8)
        }).expect("visible transitioning blue overlay");
        // Standard CSS ease-out(0.5) ~= 0.684643, independent of the thumb.
        let expected = track.left() + 11.0 + 16.0 * 0.684643;
        assert!((blue.clip_rect.right() - expected).abs() < 0.002);
        assert!(track.contains_rect(blue.clip_rect));
        let (off_rail, _) = ToggleMotion::settled(false, 0.0).sample(0.0);
        assert_eq!(off_rail.rail, 0.0);
    }

    #[test]
    fn w120_slider_focus_pop_is_edge_triggered_and_preserves_travel() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let track = Rect::from_min_size(pos2(60.0, 70.0), vec2(220.0, 6.0));
        let id = Id::new("slider-pop-w120");
        let mut draw = |time: f64, focused: bool, animate: bool, shift: f32| {
            let rect = track.translate(vec2(0.0, shift));
            let mut travel = Rect::NOTHING;
            let mut out = ctx.run_ui(egui::RawInput { time: Some(time), ..Default::default() }, |ui| {
                travel = paint_sp_slider_control(ui.painter(), rect, 0.5, None, focused, false, 1.0, true,
                    Some(SpSliderFocus { id, animate }));
            });
            textures.finish(&mut out);
            let geom = compute_sp_slider_geometry(rect, 0.5, 1.0);
            assert_eq!(travel, geom.track);
            let thumb = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Circle(c) if c.fill == SpPalette::FOCUS_BG => Some(*c),
                _ => None,
            }).expect("visible thumb");
            assert_eq!(thumb.center, geom.handle_center);
            thumb.radius
        };
        assert_eq!(draw(1.00, false, true, 0.0), 12.0);
        assert!((draw(1.01, true, true, 0.0) - 16.8).abs() < 0.001);
        let halfway = draw(1.11, true, true, 15.0);
        assert!((12.0..15.0).contains(&halfway), "scrolling must not restart the pop: {halfway}");
        assert_eq!(draw(1.21, true, true, 15.0), 12.0);
        assert_eq!(draw(2.00, true, true, 15.0), 12.0);
        assert_eq!(draw(2.02, false, true, 15.0), 12.0);
        assert!((draw(2.03, true, true, 15.0) - 16.8).abs() < 0.001);
        paint::set_reduced_motion_ctx(&ctx, true);
        assert_eq!(draw(2.04, true, true, 15.0), 12.0);
        paint::set_reduced_motion_ctx(&ctx, false);
        assert_eq!(draw(2.05, true, true, 15.0), 12.0, "disable/enable does not replay retained focus");
        assert_eq!(draw(2.06, false, true, 15.0), 12.0);
        assert_eq!(draw(2.07, true, false, 15.0), 12.0, "non-interactive outgoing content is static");
    }

    #[test]
    fn w120_dialog_button_press_is_40_ms_and_does_not_move_input_bounds() {
        let mut state = DialogPressMotion::default();
        assert_eq!(state.advance(true, false, 1.0), (0.0, true));
        assert!((0.0..1.0).contains(&state.advance(true, false, 1.02).0));
        assert_eq!(state.advance(true, false, 1.04), (1.0, false));
        assert_eq!(state.advance(false, true, 1.1), (1.0, true));
        assert_eq!(state.advance(false, false, 1.14), (0.0, false));

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ctx.data_mut(|data| data.insert_temp(Id::unique("aurora_decky_live_high_contrast"), true));
        let rect = Rect::from_min_size(pos2(60.0, 70.0), vec2(120.0, 48.0));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 360.0));
        let id = Id::new("press-w120");
        let mut focus = Focus::default();
        focus.current = Some(id);
        let mut surface = |time, activate| {
            let mut out = ctx.run_ui(egui::RawInput { time: Some(time), screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, activate);
                let hit = sp_button(ui, &mut focus, id, rect, screen, None, "Button", SpButtonKind::Neutral, None, 1.0);
                assert_eq!(hit.activated, activate);
                assert_eq!(focus.focused().expect("original focus bounds").0, rect);
            });
            textures.finish(&mut out);
            out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Rect(r) if r.fill == Color32::WHITE => Some(r.rect),
                _ => None,
            }).expect("white high-contrast surface")
        };
        let pressed = surface(2.00, true);
        assert!((pressed.width() - 108.0).abs() < 0.001);
        assert_eq!(pressed.center(), rect.center());
        assert!(surface(2.02, false).width() > pressed.width());
        assert_eq!(surface(2.04, false), rect);
        paint::set_reduced_motion_ctx(&ctx, true);
        assert_eq!(surface(2.06, true), rect);
    }

    #[test]
    fn slider_geometry_matches_re_6px_track_and_24px_circle_handle() {
        // Callers such as QAM pass a `6px`-tall rect; `24px` circle handle must stay uncrushed.
        let thin_rect = Rect::from_min_size(pos2(20.0, 50.0), vec2(220.0, SpMetrics::SLIDER_TRACK_HEIGHT));
        let geom = compute_sp_slider_geometry(thin_rect, 0.5, 1.0);
        assert!((geom.track.height() - SpMetrics::SLIDER_TRACK_HEIGHT).abs() < 1e-4);
        assert!((geom.track_radius - SpMetrics::SLIDER_TRACK_RADIUS).abs() < 1e-4);
        assert!((geom.handle_radius * 2.0 - SpMetrics::SLIDER_HANDLE_DIAMETER).abs() < 1e-4);
        assert!((geom.handle_center.y - geom.track.center().y).abs() < 1e-4);
        assert!((geom.active_fill.width() - geom.track.width() * 0.5).abs() < 1e-3);

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));

        // Dark background, focused with 5 notches.
        let mut out_dark = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_sp_slider_track(ui.painter(), thin_rect, 0.5, Some(5), true, false, 1.0);
        });
        textures.finish(&mut out_dark);
        assert_all_shapes_finite(&out_dark.shapes);

        // Zero vertical rectangle handle shapes (every Rect must be a horizontal 6px track/fill).
        let rect_shapes: Vec<_> = out_dark
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) => Some(r),
                _ => None,
            })
            .collect();
        assert_eq!(rect_shapes.len(), 2, "expected only unfilled track and active fill rects");
        assert!(rect_shapes.iter().all(|r| (r.rect.height() - 6.0).abs() < 1e-4));
        assert_eq!(rect_shapes[0].fill, SpPalette::SLIDER_TRACK_UNFILLED);
        assert_eq!(rect_shapes[1].fill, SpPalette::BLUE_8);

        // 5 discrete notch line segments.
        let notch_count = out_dark
            .shapes
            .iter()
            .filter(|s| matches!(s.shape, egui::Shape::LineSegment { .. }))
            .count();
        assert_eq!(notch_count, 5, "expected 5 discrete notch ticks");

        // 24px white circular handle + 3px focus halo.
        let has_white_handle = out_dark.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Circle(c) => {
                c.fill == SpPalette::FOCUS_BG && (c.radius - 12.0).abs() < 1e-4
            }
            _ => false,
        });
        assert!(has_white_handle, "slider must paint a 24px white circular handle");

        let has_3px_halo = out_dark.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Circle(c) => {
                c.fill == Color32::TRANSPARENT
                    && (c.stroke.width - SpMetrics::SLIDER_FOCUS_HALO_PX).abs() < 1e-4
                    && c.stroke.color == SpPalette::SURFACE_TRANSLUCENT_15
            }
            _ => false,
        });
        assert!(has_3px_halo, "focused dark slider must paint 3px translucent focus halo");

        // Light background (`on_light_bg == true`) uses dark slate unfilled track and blue halo.
        let mut out_light = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_sp_slider_track(ui.painter(), thin_rect, 0.4, None, true, true, 1.0);
        });
        textures.finish(&mut out_light);
        assert_all_shapes_finite(&out_light.shapes);
        let has_light_unfilled = out_light.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Rect(r) => r.fill == SpPalette::SLIDER_UNFILLED_ON_LIGHT,
            _ => false,
        });
        assert!(has_light_unfilled, "on_light_bg slider must use SLIDER_UNFILLED_ON_LIGHT");
        let has_blue_halo = out_light.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Circle(c) => {
                c.fill == Color32::TRANSPARENT
                    && (c.stroke.width - SpMetrics::SLIDER_FOCUS_HALO_PX).abs() < 1e-4
                    && c.stroke.color == SpPalette::BLUE_8.gamma_multiply(0.35)
            }
            _ => false,
        });
        assert!(has_blue_halo, "focused on_light_bg slider must paint 3px blue halo");

        // NaN inputs produce finite geometry and zero painted shapes.
        let nan_rect = Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(f32::INFINITY, 24.0));
        let nan_geom = compute_sp_slider_geometry(nan_rect, f32::NAN, f32::NAN);
        assert!(nan_geom.track.width().is_finite() && nan_geom.track.width() >= 0.0);
        assert!(nan_geom.handle_radius.is_finite() && nan_geom.handle_radius >= 0.0);
        let mut out_nan = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_sp_slider_track(ui.painter(), nan_rect, f32::NAN, Some(4), true, false, f32::NAN);
        });
        textures.finish(&mut out_nan);
        assert!(out_nan.shapes.is_empty());
    }

    #[test]
    fn focus_frame_and_gradient_divider_guard_nan() {
        assert_eq!(sanitize_scale(f32::NAN), 1.0);
        assert_eq!(sanitize_scale(-1.0), 1.0);
        assert_eq!(sanitize_scale(0.1), 0.5);
        assert_eq!(sanitize_scale(10.0), 4.0);
        assert_eq!(corner_radius(f32::NAN), CornerRadius::same(0));
        assert_eq!(corner_radius(2.0), CornerRadius::same(2));
        assert!(!rect_is_finite(Rect::NOTHING));

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));
        let card = Rect::from_min_size(pos2(40.0, 40.0), vec2(120.0, 60.0));
        let divider = Rect::from_min_size(pos2(0.0, 120.0), vec2(640.0, 1.0));
        let collapsing = SteamFocusRingSample {
            outline_width_px: 10.0,
            outline_alpha: 0.45,
            flash_alpha: 0.07,
            animating: true,
        };

        // Focus frame emits 1 flash fill + 1 collapsing outer stroke; gradient divider emits 1 mesh.
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            sp_focus_frame(ui.painter(), card, 4.0, 1.0, collapsing);
            sp_gradient_divider(ui.painter(), divider, SpPalette::FOOTER_TOP_HAIRLINE);
        });
        textures.finish(&mut out);
        assert_all_shapes_finite(&out.shapes);

        let fills = out
            .shapes
            .iter()
            .filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill.a() > 0))
            .count();
        let strokes: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.stroke.width > 0.0 => Some((r.rect, r.stroke.width)),
                _ => None,
            })
            .collect();
        assert_eq!(fills, 1, "sp_focus_frame must emit 1 flash wash rect");
        assert_eq!(strokes.len(), 1, "sp_focus_frame must emit 1 outer stroke rect");
        assert_eq!(strokes[0].0, card.expand(SpMetrics::FOCUS_RING_OFFSET));
        assert!((strokes[0].1 - 10.0).abs() < 1e-4);

        let meshes: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Mesh(m) => Some(m),
                _ => None,
            })
            .collect();
        assert_eq!(meshes.len(), 1, "sp_gradient_divider must emit 1 mesh");
        assert_eq!(meshes[0].vertices.len(), 6);
        assert_eq!(meshes[0].vertices[0].color, Color32::TRANSPARENT);
        assert_eq!(meshes[0].vertices[1].color, SpPalette::FOOTER_TOP_HAIRLINE);
        assert_eq!(meshes[0].vertices[2].color, Color32::TRANSPARENT);

        // Reduced motion suppresses flash wash and snaps outline to steady 2px.
        paint::set_reduced_motion_ctx(&ctx, true);
        let mut out_rm = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            sp_focus_frame(ui.painter(), card, 4.0, 1.0, collapsing);
        });
        textures.finish(&mut out_rm);
        assert_eq!(
            out_rm
                .shapes
                .iter()
                .filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill.a() > 0))
                .count(),
            0,
            "reduced motion must suppress focus flash wash"
        );
        let rm_stroke_w = out_rm
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.stroke.width > 0.0 => Some(r.stroke.width),
                _ => None,
            })
            .expect("reduced-motion steady focus outline");
        assert!((rm_stroke_w - 2.0).abs() < 1e-4);

        // High-contrast focused legacy row emits 2px-radius white fill + dual contrast outlines.
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::unique("aurora_decky_live_high_contrast"), true);
        });
        let row = Rect::from_min_size(pos2(20.0, 160.0), vec2(400.0, 52.0));
        let mut out_hc = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_sp_legacy_row_bg(ui.painter(), row, true, 1.0);
        });
        textures.finish(&mut out_hc);
        assert_all_shapes_finite(&out_hc.shapes);
        assert!(out_hc.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Rect(r) => {
                r.fill == SpPalette::FOCUS_BG && r.corner_radius == CornerRadius::same(2)
            }
            _ => false,
        }));
        let hc_outline_count = out_hc
            .shapes
            .iter()
            .filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.stroke.width >= 2.0))
            .count();
        assert!(hc_outline_count >= 2, "high-contrast focused row must paint strong outline");

        // NaN / degenerate inputs emit zero shapes.
        let bad_sample = SteamFocusRingSample {
            outline_width_px: f32::NAN,
            outline_alpha: f32::NAN,
            flash_alpha: f32::INFINITY,
            animating: false,
        };
        let bad_rect = Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(100.0, 40.0));
        let mut out_nan = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            sp_focus_frame(ui.painter(), card, f32::NAN, f32::NAN, bad_sample);
            sp_focus_frame(ui.painter(), bad_rect, 4.0, 1.0, collapsing);
            sp_gradient_divider(ui.painter(), bad_rect, SpPalette::FOOTER_TOP_HAIRLINE);
            sp_gradient_divider(ui.painter(), divider, Color32::TRANSPARENT);
            paint_sp_legacy_row_bg(ui.painter(), bad_rect, true, f32::NAN);
        });
        textures.finish(&mut out_nan);
        assert!(out_nan.shapes.is_empty(), "non-finite inputs must emit zero shapes");
    }

    #[test]
    fn settled_capsule_has_fewer_tessellated_vertices_than_focused() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let card = Rect::from_min_size(pos2(100.0, 80.0), vec2(172.0, 258.0));
        let mut vertices = |focused| {
            let hit = Hit { focused, activated: false, glow: if focused { 1.0 } else { 0.0 }, response: None };
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                sp_capsule_card(ui, card, &[], &hit, SpCapsuleStyle { glow_alpha: 0.5, ..Default::default() }, 1.0);
            });
            textures.finish(&mut out);
            ctx.tessellate(out.shapes, out.pixels_per_point).iter().map(|prim| match &prim.primitive {
                egui::epaint::Primitive::Mesh(mesh) => mesh.vertices.len(),
                _ => 0,
            }).sum::<usize>()
        };
        let idle = vertices(false);
        let raised = vertices(true);
        assert!(idle > 0 && idle < raised, "vertices: idle={idle}, raised={raised}");
    }

    #[test]
    fn capsule_card_zooms_104x_emits_zero_text_and_respects_reduced_motion() {
        let card = Rect::from_min_size(pos2(100.0, 80.0), vec2(172.0, 258.0));

        // 1. Pure focus zoom geometry (`1.0x` idle -> `1.04x` focused via `cubic_bezier_steam_focus`).
        assert_eq!(sp_capsule_card_rect(card, 0.0, false), card);
        let zoomed = sp_capsule_card_rect(card, 1.0, false);
        assert!((zoomed.width() - card.width() * ui_motion::CARD_SCALE_FOCUSED).abs() < 1e-3);
        assert!((zoomed.height() - card.height() * ui_motion::CARD_SCALE_FOCUSED).abs() < 1e-3);
        assert!((zoomed.center().x - card.center().x).abs() < 1e-4);
        assert!((zoomed.center().y - card.center().y).abs() < 1e-4);

        let mid = sp_capsule_card_rect(card, 0.5, false);
        let expected_mid_zoom =
            1.0 + (ui_motion::CARD_SCALE_FOCUSED - 1.0) * ui_motion::cubic_bezier_steam_focus(0.5);
        assert!((mid.width() - card.width() * expected_mid_zoom).abs() < 1e-3);

        // Reduced motion & non-finite glow stay strictly at 1.0x.
        assert_eq!(sp_capsule_card_rect(card, 1.0, true), card);
        assert_eq!(sp_capsule_card_rect(card, f32::NAN, false), card);
        let nan_zoomed = sp_capsule_card_rect(
            Rect::from_min_size(pos2(f32::NAN, 10.0), vec2(100.0, 150.0)),
            1.0,
            false,
        );
        assert!(nan_zoomed.min.x.is_finite() && nan_zoomed.max.x.is_finite());

        // 2. Headless paint: unfocused & focused emit strictly ZERO `Shape::Text` shapes.
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let hit_idle = Hit {
            focused: false,
            activated: false,
            glow: 0.0,
            response: None,
        };
        let mut shown_idle = Rect::NOTHING;
        let mut out_idle = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                shown_idle = sp_capsule_card(ui, card, &[], &hit_idle, SpCapsuleStyle::default(), 1.0);
            },
        );
        textures.finish(&mut out_idle);
        assert_eq!(shown_idle, card);
        assert_all_shapes_finite(&out_idle.shapes);
        let idle_flat = flatten_clipped_shapes(&out_idle.shapes);
        assert!(!idle_flat.is_empty(), "idle capsule must paint placeholder + shadow + keyline");
        assert_eq!(
            idle_flat
                .iter()
                .filter(|s| matches!(s, egui::Shape::Text(_)))
                .count(),
            0,
            "unfocused capsule must emit strictly 0 Shape::Text shapes"
        );

        let hit_focused = Hit {
            focused: true,
            activated: false,
            glow: 1.0,
            response: None,
        };
        let focus_style = SpCapsuleStyle {
            glow_alpha: 0.50,
            sheen_e: 0.45,
            ring_sample: Some(SteamFocusRingSample {
                outline_width_px: 2.0,
                outline_alpha: 0.65,
                flash_alpha: 0.04,
                animating: true,
            }),
        };
        let mut shown_focused = Rect::NOTHING;
        let mut out_focused = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                shown_focused = sp_capsule_card(ui, card, &[], &hit_focused, focus_style, 1.0);
            },
        );
        textures.finish(&mut out_focused);
        assert!((shown_focused.width() - card.width() * 1.04).abs() < 1e-3);
        assert_all_shapes_finite(&out_focused.shapes);
        let focused_flat = flatten_clipped_shapes(&out_focused.shapes);
        assert_eq!(
            focused_flat
                .iter()
                .filter(|s| matches!(s, egui::Shape::Text(_)))
                .count(),
            0,
            "focused capsule must emit strictly 0 Shape::Text shapes"
        );

        // 3. Reduced motion context snaps capsule rect strictly to 1.0x and emits 0 Shape::Text.
        paint::set_reduced_motion_ctx(&ctx, true);
        let mut shown_rm = Rect::NOTHING;
        let mut out_rm = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                shown_rm = sp_capsule_card(ui, card, &[], &hit_focused, focus_style, 1.0);
            },
        );
        textures.finish(&mut out_rm);
        assert_eq!(shown_rm, card);
        assert_all_shapes_finite(&out_rm.shapes);
        assert_eq!(
            flatten_clipped_shapes(&out_rm.shapes)
                .iter()
                .filter(|s| matches!(s, egui::Shape::Text(_)))
                .count(),
            0
        );

        // 4. NaN rect emits 0 shapes.
        let mut out_nan = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                sp_capsule_card(
                    ui,
                    Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(172.0, 258.0)),
                    &[],
                    &hit_focused,
                    focus_style,
                    f32::NAN,
                );
            },
        );
        textures.finish(&mut out_nan);
        assert!(out_nan.shapes.is_empty());
    }

    #[test]
    fn w05_thumbnail_crossfade_painted_ids_and_alpha() {
        use egui::load::{SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};
        struct Loader;
        impl TextureLoader for Loader {
            fn id(&self) -> &str { "w05-offline-cover-fixture" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint) -> TextureLoadResult {
                if uri.contains("pending") {
                    Ok(TexturePoll::Pending { size: None })
                } else {
                    let id = if uri.contains("old.jpg") { 701 } else { 702 };
                    Ok(TexturePoll::Ready { texture: SizedTexture::new(egui::TextureId::User(id), vec2(200.0, 300.0)) })
                }
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ctx.add_texture_loader(Arc::new(Loader));
        let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(100.0, 150.0));
        let source = Id::unique("w05-source");
        let old = "https://fixture.invalid/old.jpg";
        let new = "https://fixture.invalid/new.jpg";
        let wait = "https://fixture.invalid/pending.jpg";
        let mut frame = |time, account, app_id, origin, url| {
            let hit = Hit { focused: false, activated: false, glow: 0.0, response: None };
            let meta = CapsuleCoverMeta { account, app_id, kind: CapsuleCoverKind::Portrait,
                request_size: rect.size(), upstream_pending: CardArtProbe::Checked(origin) };
            let input = egui::RawInput { time: Some(time), screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(480.0, 360.0))), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                sp_capsule_card_with_meta(ui, rect, &[url], meta, &hit, SpCapsuleStyle::default(), 1.0, 0.0,
                    CapsuleArtTreatment::Standard, |_, _| panic!("pending or ready cover must never paint a fallback title"));
            });
            // Apply the real egui uploads; fixture User texture ids are only shape witnesses.
            textures.finish(&mut out);
            flatten_clipped_shapes(&out.shapes).into_iter().filter_map(|shape| {
                let (id, alpha) = match shape {
                    egui::Shape::Mesh(m) => (m.texture_id, m.vertices.first()?.color.a()),
                    egui::Shape::Rect(r) => (r.brush.as_ref()?.fill_texture_id, r.fill.a()),
                    _ => return None,
                };
                match id { egui::TextureId::User(n @ (701 | 702)) => Some((n, alpha)), _ => None }
            }).collect::<Vec<_>>()
        };
        assert_eq!(frame(0.0, 7, 42, source, old), [(701, 255)]);
        assert_eq!(frame(0.010, 7, 42, source, wait), [(701, 255)]);
        // New art becomes available after a deterministic 150 ms loader delay.
        assert_eq!(frame(0.160, 7, 42, source, new), [(701, 255)]);
        let mid = frame(0.235, 7, 42, source, new);
        assert_eq!(mid.len(), 2);
        assert_eq!(mid[0], (701, 255));
        assert!(matches!(mid[1], (702, 126..=129)));
        assert_eq!(frame(0.320, 7, 42, source, new), [(702, 255)]);
        assert_eq!(frame(0.325, 7, 42, source, old), [(702, 255)]);
        assert_eq!(frame(0.328, 7, 42, source, wait), [(702, 255)], "a rapid Pending must retain the dominant visible layer");
        paint::set_reduced_motion_ctx(&ctx, true);
        assert_eq!(frame(0.330, 7, 42, source, old), [(701, 255)]);
        for (account, app_id, origin) in [(8,42,source), (7,43,source), (7,42,Id::unique("other-source")), (0,42,source)] {
            assert!(frame(0.350, account, app_id, origin, wait).is_empty());
        }
    }

    #[test]
    fn w05_thumbnail_crossfade_repeated_same_timestamp_preserves_cold_and_warm_layers() {
        use egui::load::SizedTexture;

        let ctx = egui::Context::default();
        let cache = ResidentCoverCache::default();
        let key = ResidentCoverKey {
            account: 7,
            app_id: 42,
            kind: CapsuleCoverKind::Portrait,
            source: Id::unique("w05-same-timestamp-scope"),
        };
        let art = |n: u64| ResidentArt {
            texture: SizedTexture::new(egui::TextureId::User(n), vec2(100.0, 150.0)),
            uri_hint: format!("cover{n}"),
        };

        // A cold pending cover has no resident and its first Ready sample
        // starts from matte. Repeated paint in one timestamp cannot jump.
        assert!(cache.lookup_live(&ctx, key).is_none());
        for _ in 0..2 {
            let cold = cache.ready(&ctx, key, art(1), 1.0, false);
            assert!(cold.base.is_none());
            assert_eq!(cold.opacity, 0.0);
        }
        for _ in 0..2 {
            let cold_mid = cache.ready(&ctx, key, art(1), 1.075, false);
            assert!(cold_mid.base.is_none());
            assert!((cold_mid.opacity - 0.5).abs() < 0.00001);
        }
        let cold_done = cache.ready(&ctx, key, art(1), 1.151, false);
        assert!(cold_done.base.is_none());
        assert_eq!(cold_done.opacity, 1.0);

        // A warm replacement keeps the exact old texture as base and
        // neither resets the fade clock nor promotes the new art early.
        for _ in 0..2 {
            let warm = cache.ready(&ctx, key, art(2), 2.0, false);
            assert_eq!(warm.base.map(|(art, exact)| (art.texture.id, exact)),
                Some((egui::TextureId::User(1), true)));
            assert_eq!(warm.opacity, 0.0);
        }
        for _ in 0..2 {
            let warm_mid = cache.ready(&ctx, key, art(2), 2.075, false);
            assert_eq!(warm_mid.base.map(|(art, exact)| (art.texture.id, exact)),
                Some((egui::TextureId::User(1), true)));
            assert!((warm_mid.opacity - 0.5).abs() < 0.00001);
        }
        let warm_done = cache.ready(&ctx, key, art(2), 2.151, false);
        assert!(warm_done.base.is_none());
        assert_eq!(warm_done.opacity, 1.0);
    }

    #[test]
    fn w05_thumbnail_crossfade_rapid_switch_forget_and_pressure() {
        use egui::load::{TextureLoader as _, SizedTexture};
        let ctx = egui::Context::default();
        let cache = ResidentCoverCache::default();
        let key = ResidentCoverKey { account: 7, app_id: 42, kind: CapsuleCoverKind::Portrait, source: Id::unique("w05-scope") };
        let art = |n: u64| ResidentArt { texture: SizedTexture::new(egui::TextureId::User(n), vec2(100.0, 150.0)), uri_hint: format!("art{n}") };
        assert_eq!(cache.ready(&ctx, key, art(1), 0.0, false).opacity, 1.0);
        let b = cache.ready(&ctx, key, art(2), 0.100, false);
        assert_eq!(b.base.unwrap().0.texture.id, art(1).texture.id);
        let c = cache.ready(&ctx, key, art(3), 0.110, false);
        assert_eq!(c.base.unwrap().0.texture.id, art(1).texture.id, "unseen intermediate must not replace the visible old layer");
        cache.forget("art1");
        assert_eq!(cache.ready(&ctx, key, art(3), 0.120, false).opacity, 1.0);
        let header = ResidentCoverKey { kind: CapsuleCoverKind::Header, ..key };
        assert_eq!(cache.lookup_live(&ctx, header).unwrap().0.id, art(3).texture.id);
        assert_eq!(cache.ready(&ctx, header, art(3), 0.130, false).opacity, 1.0, "same alternate texture must not restart from matte");
        for app_id in 1000..1000 + ResidentCoverCache::MAX_ENTRIES as u32 + 10 {
            let _ = cache.ready(&ctx, ResidentCoverKey { app_id, ..key }, art(app_id.into()), 1.0, false);
        }
        assert_eq!(cache.entries.lock().len(), ResidentCoverCache::MAX_ENTRIES);
        assert!(cache.lookup_live(&ctx, key).is_none(), "evicted scope must return to neutral");
    }

    #[test]
    fn w53_m28w_visible_cold_cover_reversal_never_promotes_unpainted_or_other_slot_art() {
        use egui::load::{LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};
        use std::sync::atomic::{AtomicUsize, Ordering};
        const A: &str = "https://fixture.invalid/m28w/a.jpg";
        const B: &str = "https://fixture.invalid/m28w/b.jpg";
        const WAIT: &str = "https://fixture.invalid/m28w/pending.jpg";
        struct Loader { calls: AtomicUsize }
        impl TextureLoader for Loader {
            fn id(&self) -> &str { "w53-m28w-visible-cover-fixture" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint) -> TextureLoadResult {
                self.calls.fetch_add(1, Ordering::Relaxed);
                let base = w::parse_sized(uri).map_or(uri, |(base, ..)| base);
                match base {
                    WAIT => Ok(TexturePoll::Pending { size: None }),
                    A | B => Ok(TexturePoll::Ready {
                        texture: SizedTexture::new(
                            egui::TextureId::User(if base == A { 531 } else { 532 }),
                            vec2(200.0, 300.0),
                        ),
                    }),
                    _ => Err(LoadError::NotSupported),
                }
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }
        let ctx = egui::Context::default();
        let loader = Arc::new(Loader { calls: AtomicUsize::new(0) });
        ctx.add_texture_loader(loader.clone());
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(480.0, 400.0));
        let card = Rect::from_min_size(pos2(80.0, 60.0), vec2(100.0, 150.0));
        let shadow_only = Rect::from_min_max(
            pos2(card.left()-8.0, card.bottom()+2.0),
            pos2(card.right()+8.0, card.bottom()+12.0),
        );
        let source = Id::new("m28w-public-synthetic-source");
        let reused = Id::new("m28w-new-synthetic-source");
        let frame = |time, account, app_id, kind, origin, url, clip, opacity| {
            loader.calls.store(0, Ordering::Relaxed);
            let meta = CapsuleCoverMeta { account, app_id, kind, request_size: card.size(),
                upstream_pending: CardArtProbe::Checked(origin) };
            let hit = Hit { focused: false, activated: false, glow: 0.0, response: None };
            let mut out = ctx.run_ui(egui::RawInput {
                time: Some(time), screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(screen));
                child.set_clip_rect(clip);
                child.set_opacity(opacity);
                assert_eq!(sp_capsule_card_with_meta(&child, card, &[url], meta, &hit,
                    SpCapsuleStyle::default(), 1.0, 0.0, CapsuleArtTreatment::Standard,
                    |_, _| panic!("cold/pending/ready never emits missing title")), card);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let layers = flatten_clipped_shapes(&out.shapes).into_iter().filter_map(|shape| {
                let (id, alpha) = match shape {
                    egui::Shape::Rect(r) => (r.brush.as_ref()?.fill_texture_id, r.fill.a()),
                    egui::Shape::Mesh(m) => (m.texture_id, m.vertices.iter().map(|v| v.color.a()).max()?),
                    _ => return None,
                };
                match id {
                    egui::TextureId::User(n @ (531 | 532)) if alpha > 0 => Some((n, alpha)),
                    _ => None,
                }
            }).collect::<Vec<_>>();
            (layers, loader.calls.load(Ordering::Relaxed))
        };
        let portrait = CapsuleCoverKind::Portrait;
        assert!(frame(0.0, 7, 42, portrait, source, WAIT, screen, 1.0).0.is_empty());
        assert!(frame(0.01, 7, 42, portrait, source, A, screen, 1.0).0.is_empty(),
            "first ready must start from the actual matte");
        assert_eq!(frame(0.02, 7, 43, portrait, reused, B, shadow_only, 1.0), (vec![], 0),
            "shadow-only virtualization must not resolve or pre-promote a different card");
        assert_eq!(frame(0.025, 7, 43, portrait, reused, B, screen, 0.0), (vec![], 0),
            "zero-opacity body does not consume cover or wake state");
        assert!(frame(0.03, 7, 42, portrait, source, WAIT, screen, 1.0).0.is_empty(),
            "pending reversal has no dominant incoming A to promote");
        assert!(frame(0.04, 7, 42, portrait, source, B, screen, 1.0).0.is_empty());
        assert!(frame(0.05, 7, 42, portrait, source, A, screen, 1.0).0.is_empty(),
            "another replacement during cold fade starts from matte, not unseen B");
        assert!(frame(0.06, 7, 42, CapsuleCoverKind::Header, source, WAIT, screen, 1.0).0.is_empty(),
            "alternate kind cannot borrow the early cold incoming portrait");
        assert!(frame(0.07, 7, 43, portrait, reused, WAIT, screen, 1.0).0.is_empty());
        assert!(frame(0.08, 7, 43, portrait, reused, B, screen, 1.0).0.is_empty(),
            "hidden probes did not bypass this card's cold fade");
        let now_visible = frame(0.11, 7, 43, portrait, reused, B, screen, 1.0).0;
        assert_eq!(now_visible.len(), 1);
        assert_eq!(now_visible[0].0, 532);
        assert!((1..128).contains(&now_visible[0].1));
        assert_eq!(frame(0.25, 7, 43, portrait, reused, B, screen, 1.0).0, [(532, 255)]);
        assert!(frame(0.26, 8, 43, portrait, reused, WAIT, screen, 1.0).0.is_empty(),
            "different account owns no former card");
    }

    #[test]
    fn w53_home_visible_cold_cover_resize_keeps_painted_opacity() {
        use egui::load::{LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};
        use std::sync::atomic::{AtomicU8, Ordering};

        const SRC: &str = "https://fixture.invalid/m31u/home_recent.jpg";
        const OTHER_SRC: &str = "https://fixture.invalid/m31u/other_recent.jpg";

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let handle_1x = ctx.load_texture(
            "w53-m31u-cover-1x",
            egui::ColorImage::filled([128, 192], Color32::from_rgb(200, 120, 40)),
            egui::TextureOptions::LINEAR,
        );
        let handle_2x = ctx.load_texture(
            "w53-m31u-cover-2x",
            egui::ColorImage::filled([256, 384], Color32::from_rgb(40, 180, 220)),
            egui::TextureOptions::LINEAR,
        );
        let id_1x = handle_1x.id();
        let id_2x = handle_2x.id();
        let size_1x = vec2(120.0, 180.0);
        let size_2x = vec2(180.0, 270.0);
        let uri_1x = w::sized_url(SRC, size_1x, true);
        let uri_2x = w::sized_url(SRC, size_2x, true);
        assert_ne!(uri_1x, uri_2x, "100% -> 150% UI resize must cross #sir-fit bucket");

        struct ResizeLoader {
            phase: AtomicU8,
            uri_1x: String,
            uri_2x: String,
            id_1x: egui::TextureId,
            id_2x: egui::TextureId,
        }
        impl TextureLoader for ResizeLoader {
            fn id(&self) -> &str { "w53-m31u-dpi-fade-loader" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint) -> TextureLoadResult {
                let phase = self.phase.load(Ordering::Relaxed);
                if uri == self.uri_1x {
                    return if phase >= 1 {
                        Ok(TexturePoll::Ready { texture: SizedTexture::new(self.id_1x, vec2(128.0, 192.0)) })
                    } else {
                        Ok(TexturePoll::Pending { size: None })
                    };
                }
                if uri == self.uri_2x {
                    return if phase >= 2 {
                        Ok(TexturePoll::Ready { texture: SizedTexture::new(self.id_2x, vec2(256.0, 384.0)) })
                    } else {
                        Ok(TexturePoll::Pending { size: None })
                    };
                }
                let base = w::parse_sized(uri).map_or(uri, |(b, ..)| b);
                if base == OTHER_SRC {
                    return Ok(TexturePoll::Pending { size: None });
                }
                Err(LoadError::NotSupported)
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }

        let loader = Arc::new(ResizeLoader {
            phase: AtomicU8::new(0),
            uri_1x,
            uri_2x,
            id_1x,
            id_2x,
        });
        ctx.add_texture_loader(loader.clone());

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 480.0));
        let source = Id::new("w53-m31u-home-source");
        let hit = Hit { focused: false, activated: false, glow: 0.0, response: None };
        let expected_tint = |alpha: u8| Color32::from_rgba_unmultiplied(230, 230, 230, alpha);

        let mut run_frame = |time: f64, account: u32, app_id: u32, url: &str, card_size: Vec2, phase: u8| {
            loader.phase.store(phase, Ordering::Relaxed);
            let card = Rect::from_min_size(pos2(40.0, 40.0), card_size);
            let meta = CapsuleCoverMeta {
                account,
                app_id,
                kind: CapsuleCoverKind::Portrait,
                request_size: card_size,
                upstream_pending: CardArtProbe::Checked(source),
            };
            let mut out = ctx.run_ui(egui::RawInput {
                time: Some(time),
                screen_rect: Some(screen),
                ..Default::default()
            }, |ui| {
                let shown = sp_capsule_card_with_meta(
                    ui,
                    card,
                    &[url],
                    meta,
                    &hit,
                    SpCapsuleStyle::default(),
                    1.0,
                    0.0,
                    CapsuleArtTreatment::OdinHomeIdle,
                    |_, _| panic!("pending/ready resize must never emit missing placeholder"),
                );
                assert_eq!(shown, card);
            });
            let mut rect_layers = Vec::new();
            let mut mesh_layers = Vec::new();
            let mut px_1x = None;
            let mut px_2x = None;
            textures.with_frame(&mut out, |frame, output| {
                px_1x = frame.image(id_1x).map(|img| img.pixels[0]);
                px_2x = frame.image(id_2x).map(|img| img.pixels[0]);
                for shape in flatten_clipped_shapes(&output.shapes) {
                    if let egui::Shape::Rect(r) = shape
                        && let Some(brush) = r.brush.as_ref()
                        && (brush.fill_texture_id == id_1x || brush.fill_texture_id == id_2x)
                        && r.fill.a() > 0
                    {
                        rect_layers.push((brush.fill_texture_id, r.fill));
                    }
                }
                let paints = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                for prim in paints {
                    if let egui::epaint::Primitive::Mesh(mesh) = prim.primitive
                        && (mesh.texture_id == id_1x || mesh.texture_id == id_2x)
                    {
                        let mut best: Option<Color32> = None;
                        for v in &mesh.vertices {
                            if v.color.a() > 0 && best.is_none_or(|b| v.color.a() > b.a()) {
                                best = Some(v.color);
                            }
                        }
                        if let Some(color) = best {
                            mesh_layers.push((mesh.texture_id, color));
                        }
                    }
                }
            });
            assert_eq!(rect_layers, mesh_layers, "RectShape brush and tessellated mesh must match");
            (rect_layers, px_1x, px_2x)
        };

        // Main path: cold Pending -> Ready (0ms, alpha=0) -> Ready (60ms, alpha=90) ->
        // cross-bucket Pending (65ms & 80ms, retains alpha=90) -> Ready (90ms, continues at alpha=165) -> 160ms solid.
        assert!(run_frame(0.000, 7, 42, SRC, size_1x, 0).0.is_empty());
        assert!(run_frame(0.000, 7, 42, SRC, size_1x, 1).0.is_empty(),
            "first ready frame must remain alpha=0");

        let (painted_60, px1, px2) = run_frame(0.060, 7, 42, SRC, size_1x, 1);
        assert_eq!(px1, Some(Color32::from_rgb(200, 120, 40)));
        assert_eq!(px2, Some(Color32::from_rgb(40, 180, 220)));
        assert_eq!(painted_60, vec![(id_1x, expected_tint(90))],
            "60ms cold fade must paint smoothstep(0.40)=0.352 -> alpha=90");

        let (pending_65, _, _) = run_frame(0.065, 7, 42, SRC, size_2x, 1);
        assert_eq!(pending_65, vec![(id_1x, expected_tint(90))],
            "cross-bucket pending must hold previously painted alpha=90 instead of snapping to dark matte or 255");

        let (pending_80, _, _) = run_frame(0.080, 7, 42, SRC, size_2x, 1);
        assert_eq!(pending_80, vec![(id_1x, expected_tint(90))],
            "continued cross-bucket pending past 75ms must not promote sub-half cover to full brightness");

        let (ready_90, _, _) = run_frame(0.090, 7, 42, SRC, size_2x, 2);
        assert_eq!(ready_90, vec![(id_2x, expected_tint(165))],
            "new bucket ready must continue fade (smoothstep(0.60)=0.648 -> alpha=165) without restarting from 0");

        let (ready_160, _, _) = run_frame(0.160, 7, 42, SRC, size_2x, 2);
        assert_eq!(ready_160, vec![(id_2x, expected_tint(255))]);

        // Counter-example 1: alpha=0 (never painted with alpha > 0) must NOT paint old texture on cross-bucket Pending.
        assert!(run_frame(1.000, 7, 43, SRC, size_1x, 0).0.is_empty());
        assert!(run_frame(1.000, 7, 43, SRC, size_1x, 1).0.is_empty());
        assert!(run_frame(1.060, 7, 43, SRC, size_2x, 1).0.is_empty(),
            "unpainted alpha=0 cover must not appear during cross-bucket pending");

        // Counter-example 2: source URI change during painted early fade must NOT paint old texture.
        assert!(run_frame(2.000, 7, 44, SRC, size_1x, 0).0.is_empty());
        assert!(run_frame(2.000, 7, 44, SRC, size_1x, 1).0.is_empty());
        assert_eq!(run_frame(2.060, 7, 44, SRC, size_1x, 1).0, vec![(id_1x, expected_tint(90))]);
        assert!(run_frame(2.065, 7, 44, OTHER_SRC, size_2x, 1).0.is_empty(),
            "different source URI must not reuse old painted cover");

        // Counter-example 3: account change during painted early fade must NOT paint old texture.
        assert!(run_frame(3.000, 7, 45, SRC, size_1x, 0).0.is_empty());
        assert!(run_frame(3.000, 7, 45, SRC, size_1x, 1).0.is_empty());
        assert_eq!(run_frame(3.060, 7, 45, SRC, size_1x, 1).0, vec![(id_1x, expected_tint(90))]);
        assert!(run_frame(3.065, 8, 45, SRC, size_2x, 1).0.is_empty(),
            "different account must not reuse old painted cover");

        // Real texture release verification through the same FrameTextures consumer.
        drop(handle_1x);
        drop(handle_2x);
        let mut released = ctx.run_ui(egui::RawInput {
            time: Some(3.100),
            screen_rect: Some(screen),
            ..Default::default()
        }, |_| {});
        textures.finish(&mut released);
        assert!(textures.image(id_1x).is_none(), "1x texture must be freed");
        assert!(textures.image(id_2x).is_none(), "2x texture must be freed");
    }

    #[test]
    fn w53_m28w_early_cold_missing_other_bucket_cannot_admit_unseen_candidate() {
        use egui::load::SizedTexture;
        let ctx = egui::Context::default();
        let key = ResidentCoverKey { account: 7, app_id: 42, kind: CapsuleCoverKind::Portrait,
            source: Id::new("m28w-bucket") };
        let cache = ResidentCoverCache::default();
        let uri = "https://fixture.invalid/m28w/portrait.jpg";
        let px = vec2(128.0, 192.0);
        let art = ResidentArt { texture: SizedTexture::new(egui::TextureId::User(533), px),
            uri_hint: w::sized_url(uri, px, true) };
        let mut output = ctx.run_ui(egui::RawInput { time: Some(1.0), ..Default::default() }, |_| {
            assert!(cache.lookup_live(&ctx, key).is_none());
            assert_eq!(cache.ready(&ctx, key, art.clone(), 1.0, false).opacity, 0.0);
            assert!(cache.retain_other_bucket(&ctx,key,&[uri],px*2.0).is_none(),
                "the current URL alone cannot turn invisible incoming art into resident fallback");
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
        let mut output = ctx.run_ui(egui::RawInput { time: Some(1.2), ..Default::default() }, |_| {
            assert_eq!(cache.ready(&ctx,key,art.clone(),1.2,false).opacity,1.0);
            assert_eq!(cache.retain_other_bucket(&ctx,key,&[uri],px*2.0).unwrap().texture.id,art.texture.id);
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }

    #[test]
    fn w53_resident_cover_survives_bytes_forget_and_pins_lru_during_paint() {
        use egui::load::{ImageLoadResult, ImageLoader, ImagePoll, LoadError, TexturePoll};
        use crate::sized_images::SizedLoader;

        // Only the pressure rasters and one terminal response are fixtures.
        // Covers use the real sized decoder, bounded uploader/LRU and card.
        struct PressurePixels { missing: String, pixel: Arc<egui::ColorImage> }
        impl ImageLoader for PressurePixels {
            fn id(&self) -> &str { "w53-resident-pressure-pixels" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::SizeHint) -> ImageLoadResult {
                if uri == self.missing {
                    Err(LoadError::Loading("Artwork not in local cache".into()))
                } else if uri.starts_with("fixture:w53-lease-pressure/") {
                    Ok(ImagePoll::Ready { image: self.pixel.clone() })
                } else {
                    Err(LoadError::NotSupported)
                }
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 4 }
        }

        const RAW: [&str; 5] = [
            "https://w53.invalid/loading.png", "https://w53.invalid/fade-base.png",
            "https://w53.invalid/old-bucket.png", "https://w53.invalid/offscreen.png",
            "https://w53.invalid/incoming.png",
        ];
        let small = vec2(64.0, 96.0);
        let large = small * 4.0; // not eligible for the adjacent-size loader shortcut
        let fit = RAW.map(|raw| w::sized_url(raw, small, true));
        let ctx = egui::Context::default();
        ctx.options_mut(|o| {
            o.reduce_texture_memory = true;
            o.max_passes = std::num::NonZeroUsize::new(1).unwrap();
        });
        let (sized, mut jobs) = SizedLoader::test_suspended();
        ctx.add_image_loader(sized.clone());
        ctx.add_image_loader(Arc::new(PressurePixels {
            missing: w::sized_url(RAW[2], large, true),
            pixel: Arc::new(egui::ColorImage::filled([1, 1], Color32::WHITE)),
        }));
        crate::image_cache::install_bounded_texture_loader(&ctx);
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(420.0, 200.0));
        let input = |time| egui::RawInput { time: Some(time), screen_rect: Some(screen), ..Default::default() };
        let slot = |i: usize| Rect::from_min_size(pos2(16.0 + 90.0 * i as f32, 24.0), small);
        let source = Id::new("w53-resident-owner");
        let paint = |ui: &Ui, i: usize, urls: &[&str], request_size, upstream_pending| {
            let meta = CapsuleCoverMeta { account: 17, app_id: 101 + i as u32,
                kind: CapsuleCoverKind::Portrait, request_size, upstream_pending };
            let hit = Hit { focused: false, activated: false, glow: 0.0, response: None };
            sp_capsule_card_with_meta(ui, slot(i), urls, meta, &hit, SpCapsuleStyle::default(),
                1.0, 0.0, CapsuleArtTreatment::Standard, |_, _| panic!("resident cover flashed Missing"));
        };
        let checked = CardArtProbe::Checked(source);
        let ready = |uri: &str| match ctx.try_load_texture(uri, egui::TextureOptions::LINEAR, Default::default()).unwrap() {
            TexturePoll::Ready { texture } => texture.id,
            TexturePoll::Pending { .. } => panic!("expected uploaded texture for {uri}"),
        };
        let png = |i: usize| {
            let mut out = std::io::Cursor::new(Vec::new());
            image::RgbImage::from_pixel(64, 96, image::Rgb([32 + i as u8 * 32, 64, 128]))
                .write_to(&mut out, image::ImageFormat::Png).unwrap();
            out.into_inner()
        };

        let mut ids = [egui::TextureId::Managed(0); 5];
        let mut cache = None;
        let mut seeded = ctx.run_ui(input(0.0), |ui| {
            cache = Some(resident_cover_cache(ui));
            for (i, &raw) in RAW.iter().enumerate() {
                ctx.include_bytes(raw, png(i));
                assert!(matches!(ctx.try_load_image(&fit[i], Default::default()), Ok(ImagePoll::Pending { .. })));
                assert!(sized.test_run_next_job(&mut jobs));
                ids[i] = ready(&fit[i]);
                if i < 3 { paint(ui, i, &[raw], small, checked); }
            }
        });
        textures.finish(&mut seeded);
        let cache = cache.unwrap();
        let has_base = || {
            let entries = cache.entries.lock();
            let entry = &entries.iter().find(|(k, _)| k.app_id == 102).unwrap().1;
            assert_eq!(entry.art.as_ref().unwrap().texture.id, ids[4]);
            assert_eq!(entry.fade.as_ref().unwrap().base.as_ref().unwrap().0.texture.id, ids[1]);
        };

        let mut transition = ctx.run_ui(input(0.01), |ui| {
            paint(ui, 1, &[RAW[4]], small, checked);
            has_base();
            // A real late decode for the base source calls bytes.forget(raw);
            // the real upload then also reclaims compressed bytes for its bucket.
            let extra = w::sized_url(RAW[1], large, true);
            ctx.include_bytes(RAW[1], png(1));
            ctx.include_bytes(extra.clone(), vec![42_u8]);
            assert!(matches!(ctx.try_load_image(&extra, Default::default()), Ok(ImagePoll::Pending { .. })));
            assert!(sized.test_run_next_job(&mut jobs));
            assert!(ctx.try_load_bytes(RAW[1]).is_err());
            assert!(ctx.try_load_bytes(&extra).is_ok());
            let _extra = ready(&extra);
            assert!(ctx.try_load_bytes(&extra).is_err());
            has_base();
        });
        textures.finish(&mut transition);

        let draw_visible = |ui: &Ui| {
            paint(ui, 0, &[], small, CardArtProbe::Pending(source)); // Loading
            paint(ui, 1, &[RAW[4]], small, checked);                 // crossfade
            paint(ui, 2, &[RAW[2]], large, checked);                 // checked Missing, retain old bucket
        };
        let mut pressured = ctx.run_ui(input(0.06), |ui| {
            draw_visible(ui);
            // More than the production 384-handle high water mark, all new
            // demand this pass. Only actually repainted old textures may survive.
            for i in 0..400 { ready(&format!("fixture:w53-lease-pressure/{i}")); }
        });
        textures.with_frame(&mut pressured, |frame, output| {
            let meshes = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
            for (old_or_new, card) in [(0, 0), (1, 1), (2, 2), (4, 1)] {
                let id = ids[old_or_new];
                let alpha = meshes.iter().filter_map(|p| match &p.primitive {
                    egui::epaint::Primitive::Mesh(m) if m.texture_id == id && !m.indices.is_empty()
                        && p.clip_rect.contains(slot(card).center()) && m.calc_bounds().contains(slot(card).center()) =>
                        m.vertices.iter().map(|v| v.color.a()).max(),
                    _ => None,
                }).max().expect("actual retained/incoming art mesh");
                if old_or_new == 4 { assert!((1..255).contains(&alpha)); } else { assert_eq!(alpha, 255); }
                assert_eq!(frame.image(id).unwrap().pixels[0],
                    Color32::from_rgb(32 + old_or_new as u8 * 32, 64, 128));
                assert!(ctx.tex_manager().read().meta(id).is_some(), "painted URI must survive real end_pass sweep");
            }
        });
        assert!(ctx.tex_manager().read().meta(ids[3]).is_none(), "offscreen control must actually be evicted");

        let mut next = ctx.run_ui(input(0.09), |ui| draw_visible(ui));
        textures.finish(&mut next);
        for i in [0, 1, 2, 4] { assert!(textures.image(ids[i]).is_some()); }
        assert!(textures.image(ids[3]).is_none());
        ctx.forget_image(RAW[1]);
        ctx.forget_image(RAW[0]);
        {
            let entries = cache.entries.lock();
            assert!(!entries.iter().any(|(k, _)| k.app_id == 101));
            let fade = &entries.iter().find(|(k, _)| k.app_id == 102).unwrap().1;
            assert!(fade.fade.is_none());
            assert_eq!(fade.art.as_ref().unwrap().texture.id, ids[4]);
            assert!(entries.iter().any(|(k, _)| k.app_id == 103));
        }
        ctx.forget_all_images();
        assert!(cache.entries.lock().is_empty());
        let mut end = ctx.run_ui(input(0.10), |_| {});
        textures.finish(&mut end);
        assert!(ids.iter().all(|id| textures.image(*id).is_none()));
    }

    #[test]
    fn m29yg_context_forget_raw_removes_retired_resident_art_and_fade_but_not_other_source() {
        use egui::load::SizedTexture;
        let ctx = egui::Context::default();
        let cache = Arc::new(ResidentCoverCache::default());
        ctx.add_texture_loader(cache.clone());
        let mut textures = crate::test_textures::FrameTextures::default();
        const RAW: &str = "file:///aurora-local-art/1234567890abcdef1234567890abcdef.png";
        const OTHER: &str = "file:///aurora-local-art/1234567890abcdef1234567890abcdef.webp";
        let px = vec2(64.0, 96.0);
        let fit = w::sized_url(RAW, px, true);
        let blur = format!("{fit}{}", w::BLUR_SUFFIX);
        let bottom = format!("{fit}{}", w::BLUR_BOTTOM_SUFFIX);
        let other_uri = w::sized_url(OTHER, px, true);
        let old_handle = ctx.load_texture("m29yg-retired-synthetic", egui::ColorImage::filled([64, 96], Color32::RED), egui::TextureOptions::LINEAR);
        let other_handle = ctx.load_texture("m29yg-retained-synthetic", egui::ColorImage::filled([64, 96], Color32::GREEN), egui::TextureOptions::LINEAR);
        let old_id = old_handle.id();
        let other_id = other_handle.id();
        let art = |id, uri: &str| ResidentArt { texture: SizedTexture::new(id, px), uri_hint: uri.into() };
        let key = |app_id| ResidentCoverKey {
            account: 7, app_id, kind: CapsuleCoverKind::Portrait,
            source: Id::new(("m29yg-resident", app_id)),
        };
        let (fit_key, current_key, base_key, other_key, exact_key) =
            (key(42), key(43), key(44), key(45), key(46));

        let mut paint = ctx.run_ui(egui::RawInput { time: Some(0.02), ..Default::default() }, |_| {
            cache.ready(&ctx, fit_key, art(old_id, &fit), 0.0, true);
            cache.ready(&ctx, exact_key, art(old_id, RAW), 0.0, true);
            cache.ready(&ctx, current_key, art(other_id, &other_uri), 0.0, true);
            cache.ready(&ctx, current_key, art(old_id, &bottom), 0.01, false);
            cache.ready(&ctx, base_key, art(old_id, &blur), 0.0, true);
            cache.ready(&ctx, base_key, art(other_id, &other_uri), 0.01, false);
            cache.ready(&ctx, other_key, art(other_id, &other_uri), 0.0, true);
            let entries = cache.entries.lock();
            let entry = |key| &entries.iter().find(|(k, _)| *k == key).unwrap().1;
            assert_eq!(entry(current_key).art.as_ref().unwrap().uri_hint, bottom);
            assert_eq!(entry(base_key).fade.as_ref().unwrap().base.as_ref().unwrap().0.uri_hint, blur);
            assert_eq!(entry(base_key).visible_art(0.02).unwrap().texture.id, old_id);
        });
        textures.with_frame(&mut paint, |frame, _| {
            assert_eq!(frame.image(old_id).unwrap().pixels[0], Color32::RED);
            assert_eq!(frame.image(other_id).unwrap().pixels[0], Color32::GREEN);
        });

        // This is the real egui callback used by local_art, not a direct call
        // to a private helper. Keep the old managed texture handle alive so
        // liveness alone cannot mask a missing resident-cache invalidation.
        ctx.forget_image(RAW);
        assert!(cover_is_live(&ctx, SizedTexture::new(old_id, px)));
        {
            let entries = cache.entries.lock();
            assert!(!entries.iter().any(|(k, _)| [fit_key, current_key, exact_key].contains(k)));
            let remaining = &entries.iter().find(|(k, _)| *k == base_key).unwrap().1;
            assert!(remaining.fade.is_none());
            assert_eq!(remaining.art.as_ref().unwrap().texture.id, other_id);
            assert!(entries.iter().any(|(k, _)| *k == other_key));
        }
        let mut next = ctx.run_ui(egui::RawInput { time: Some(0.03), ..Default::default() }, |_| {
            for k in [fit_key, current_key, exact_key] {
                assert!(cache.lookup_live(&ctx, k).is_none(), "no retired texture can reappear from loading/fade");
            }
            assert_eq!(cache.lookup_live(&ctx, base_key).unwrap().0.id, other_id);
            assert_eq!(cache.lookup_live(&ctx, other_key).unwrap().0.id, other_id);
        });
        textures.with_frame(&mut next, |frame, _| {
            assert_eq!(frame.image(other_id).unwrap().pixels[0], Color32::GREEN);
        });
        // Native texture free is consumed by the same explicit renderer,
        // not a bare clear or a simulated dimension-only cache.
        drop(old_handle);
        let mut released = ctx.run_ui(egui::RawInput { time: Some(0.04), ..Default::default() }, |_| {});
        textures.finish(&mut released);
        assert!(textures.image(old_id).is_none());
        assert_eq!(textures.image(other_id).unwrap().pixels[0], Color32::GREEN);
        drop(other_handle);
        let mut end = ctx.run_ui(egui::RawInput { time: Some(0.05), ..Default::default() }, |_| {});
        textures.finish(&mut end);
        assert!(textures.image(other_id).is_none());
    }

    #[test]
    fn w47_resident_texture_size_and_retirement_match_exact_storage() {
        use egui::load::SizedTexture;
        let ctx=egui::Context::default();
        let cache=ResidentCoverCache::default();
        let key=ResidentCoverKey{account:7,app_id:42,kind:CapsuleCoverKind::Portrait,
            source:Id::unique("w47-resident-dimension")};
        let mut handle=ctx.load_texture("synthetic-w47",egui::ColorImage::filled([8,12],Color32::WHITE),egui::TextureOptions::LINEAR);
        let tex=|size|SizedTexture::new(handle.id(),size);
        let old=tex(vec2(8.0,12.0));
        assert!(cover_is_live(&ctx,old));
        let invalid=tex(vec2(16.0,24.0));
        assert!(!cover_is_live(&ctx,invalid));
        cache.ready(&ctx,key,ResidentArt{texture:old,uri_hint:"synthetic-1x".into()},0.0,true);
        cache.ready(&ctx,key,ResidentArt{texture:invalid,uri_hint:"synthetic-stale".into()},0.1,true);
        assert_eq!(cache.lookup_live(&ctx,key).unwrap().0.size,old.size);
        let other=ResidentCoverKey{app_id:43,..key};
        assert!(cache.lookup_live(&ctx,other).is_none());
        handle.set(egui::ColorImage::filled([16,24],Color32::WHITE),egui::TextureOptions::LINEAR);
        assert!(!cover_is_live(&ctx,old));
        assert!(cache.lookup_live(&ctx,key).is_none());
        let resized=SizedTexture::new(handle.id(),vec2(16.0,24.0));
        assert!(cover_is_live(&ctx,resized));
        cache.ready(&ctx,key,ResidentArt{texture:resized,uri_hint:"synthetic-2x".into()},0.2,true);
        assert_eq!(cache.lookup_live(&ctx,key).unwrap().0.size,resized.size);
        drop(handle);
        assert!(!cover_is_live(&ctx,resized));
        assert!(cache.lookup_live(&ctx,key).is_none());
    }

    #[test]
    fn w47_resident_missing_higher_bucket_only_retains_current_same_source() {
        use egui::load::SizedTexture;
        let ctx=egui::Context::default();
        let cache=ResidentCoverCache::default();
        let key=ResidentCoverKey{account:7,app_id:42,kind:CapsuleCoverKind::Portrait,source:Id::new("fixture-root")};
        let url="https://cdn.example/fixture/42/capsule.jpg";
        let other="https://cdn.example/fixture/43/capsule.jpg";
        let px1=vec2(128.0,192.0);
        let px2=vec2(256.0,384.0);
        let texture=SizedTexture::new(egui::TextureId::User(1),px1);
        cache.ready(&ctx,key,ResidentArt{texture,uri_hint:w::sized_url(url,px1,true)},0.0,true);
        assert_eq!(cache.retain_other_bucket(&ctx,key,&[url],px2).unwrap().texture.id,texture.id);
        assert!(cache.retain_other_bucket(&ctx,key,&[url],px1).is_none());
        assert!(cache.retain_other_bucket(&ctx,key,&[other],px2).is_none());
        assert!(cache.retain_other_bucket(&ctx,ResidentCoverKey{app_id:43,..key},&[url],px2).is_none());
        assert!(cache.retain_other_bucket(&ctx,ResidentCoverKey{account:8,..key},&[url],px2).is_none());
        assert!(cache.retain_other_bucket(&ctx,ResidentCoverKey{kind:CapsuleCoverKind::Header,..key},&[url],px2).is_none());
        cache.remove(key);
        assert!(cache.retain_other_bucket(&ctx,key,&[url],px2).is_none());
    }

    #[test]
    fn w52_portrait_capsule_fallback_waits_for_primary_and_keeps_resident_banner_through_fade() {
        use std::sync::{Arc, Mutex, atomic::{AtomicU8, Ordering}};
        use egui::load::{LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};
        use egui::emath::GuiRounding as _;
        const PRIMARY: &str = "https://cdn.example/w52/portrait.jpg";
        const BANNER: &str = "https://cdn.example/w52/header.jpg";
        const PORTRAIT_ID: egui::TextureId = egui::TextureId::User(528);
        const BANNER_ID: egui::TextureId = egui::TextureId::User(529);
        struct Fixture { phase: AtomicU8, calls: Mutex<Vec<String>> }
        impl TextureLoader for Fixture {
            fn id(&self) -> &str { "w52-portrait-banner-fixture" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint) -> TextureLoadResult {
                self.calls.lock().unwrap().push(uri.to_owned());
                let base = w::parse_sized(uri).map_or(uri, |(base, ..)| base);
                match (base, self.phase.load(Ordering::Relaxed)) {
                    (PRIMARY, 0 | 3) => Ok(TexturePoll::Pending { size: None }),
                    (PRIMARY, 1) => Err(LoadError::Loading("HTTP 404 Not Found".into())),
                    (PRIMARY, 2) => Ok(TexturePoll::Ready { texture: SizedTexture::new(PORTRAIT_ID, vec2(300.0, 450.0)) }),
                    (BANNER, _) => Ok(TexturePoll::Ready { texture: SizedTexture::new(BANNER_ID, vec2(460.0, 215.0)) }),
                    _ => Err(LoadError::NotSupported),
                }
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let loader = Arc::new(Fixture { phase: AtomicU8::new(0), calls: Mutex::new(Vec::new()) });
        ctx.add_texture_loader(loader.clone());
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 500.0));
        let slot = Rect::from_min_size(pos2(90.0, 60.0), vec2(200.0, 300.0));
        let hit = Hit { focused: false, glow: 0.0, activated: false, response: None };
        let meta = CapsuleCoverMeta { account: 7, app_id: 52, kind: CapsuleCoverKind::Portrait,
            request_size: slot.size(), upstream_pending: CardArtProbe::Checked(Id::new("checked-fixture-source")) };
        let mut frame = |phase, time| {
            loader.phase.store(phase, Ordering::Relaxed);
            loader.calls.lock().unwrap().clear();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() }, |ui| {
                let shown = sp_capsule_card_with_meta(ui, slot, &[PRIMARY, BANNER], meta, &hit,
                    SpCapsuleStyle::default(), 1.0, 0.0, CapsuleArtTreatment::Standard,
                    |_, _| panic!("loading or admitted fallback must never paint missing title"));
                assert_eq!(shown, slot);
            });
            textures.finish(&mut out);
            let calls = loader.calls.lock().unwrap().clone();
            // The image rectangle owns the sampling UV, before epaint
            // expands transparent feather vertices and insets opaque ones.
            // Inspect only the actual source texture and preserve an exact
            // full UV assertion rather than loosening the old epsilon.
            let source_art = flatten_clipped_shapes(&out.shapes).into_iter().filter_map(|shape| match shape {
                egui::Shape::Rect(r) => {
                    let brush = r.brush.as_ref()?;
                    Some((brush.fill_texture_id, r.rect, brush.uv, r.fill.a()))
                }
                egui::Shape::Mesh(mesh) => {
                    let mut bounds=Rect::NOTHING;
                    let mut uv=Rect::NOTHING;
                    let mut alpha=0;
                    for item in &mesh.vertices {
                        bounds=bounds.union(Rect::from_min_max(item.pos,item.pos));
                        uv=uv.union(Rect::from_min_max(item.uv,item.uv));
                        alpha=alpha.max(item.color.a());
                    }
                    Some((mesh.texture_id,bounds,uv,alpha))
                }
                _ => None,
            }).filter(|(id,_,_,_)| *id==BANNER_ID || *id==PORTRAIT_ID).collect::<Vec<_>>();
            // Independent fixed fixture aspect and centered contain geometry.
            // Image::paint_at rounds each edge using this frame's actual ppp
            // before the source Shape is emitted, not its continuous height.
            let expected = Rect::from_center_size(
                slot.center(), vec2(slot.width(), slot.width() * 215.0 / 460.0),
            ).round_to_pixels(out.pixels_per_point);
            let paints = ctx.tessellate(out.shapes, out.pixels_per_point);
            let layer = |id| {
                let mut a = 0;
                let mut bounds = Rect::NOTHING;
                let mut u0 = f32::INFINITY;
                let mut u1 = f32::NEG_INFINITY;
                for mesh in paints.iter().filter_map(|m| match &m.primitive {
                    egui::epaint::Primitive::Mesh(mesh) if mesh.texture_id == id => Some(mesh),
                    _ => None,
                }) {
                    for v in &mesh.vertices {
                        if v.color.a() == 0 { continue; }
                        a = a.max(v.color.a());
                        bounds = bounds.union(Rect::from_min_max(v.pos, v.pos));
                        u0 = u0.min(v.uv.x); u1 = u1.max(v.uv.x);
                        if id==BANNER_ID {
                            let expected_u=(v.pos.x-slot.left())/slot.width();
                            assert!((v.uv.x-expected_u).abs()<0.001,
                                "actual banner mesh must sample affinely across the whole slot");
                        }
                    }
                }
                let active=source_art.iter().filter(|(source,_,_,alpha)| *source==id && *alpha!=0).collect::<Vec<_>>();
                if a==0 {
                    assert!(active.is_empty(), "no hidden extra image layer before a fade starts");
                } else {
                    assert_eq!(active.len(),1,"exactly one current texture layer per source");
                    let (_, rect, uv, alpha)=*active[0];
                    assert_eq!(alpha,a);
                    if id==BANNER_ID {
                        assert_eq!(uv,Rect::from_min_max(Pos2::ZERO,pos2(1.0,1.0)),
                            "horizontal fallback requests both full texture ends, no crop");
                        assert_eq!(rect,expected,"exact centered full-width banner raster rectangle");
                    }
                }
                (a, bounds, u0, u1)
            };
            (layer(PORTRAIT_ID), layer(BANNER_ID), calls)
        };
        let has_banner_call = |calls: &[String]| calls.iter().any(|uri|
            w::parse_sized(uri).map_or(uri.as_str(), |(base, ..)| base) == BANNER);
        let check_banner = |(a, bounds, u0, u1): (u8, Rect, f32, f32), alpha: u8| {
            assert!((i32::from(a) - i32::from(alpha)).abs() <= 1);
            assert!((bounds.width() - slot.width()).abs() <= 2.0);
            assert!((bounds.height() - slot.width() * 215.0 / 460.0).abs() <= 2.0);
            assert!((bounds.center().y - slot.center().y).abs() <= 1.0);
            // Opaque tessellated vertices are inset by the raster feather;
            // UV endpoints here belong at the corresponding opaque positions,
            // whereas the source rectangle above must still request [0,1].
            assert!((bounds.left()-slot.left()).abs()<=1.0 && (bounds.right()-slot.right()).abs()<=1.0);
            assert!((u0-(bounds.left()-slot.left())/slot.width()).abs()<0.001
                && (u1-(bounds.right()-slot.left())/slot.width()).abs()<0.001);
        };
        let (p, b, calls) = frame(0, 0.0);
        assert_eq!((p.0, b.0), (0, 0));
        assert!(!has_banner_call(&calls), "pending primary cannot start its fallback");
        let (p, b, calls) = frame(1, 1.0);
        assert_eq!((p.0, b.0), (0, 0), "cold ready still starts at original zero-opacity fade");
        assert!(has_banner_call(&calls));
        let (p, b, _) = frame(1, 1.075);
        assert_eq!(p.0, 0);
        check_banner(b, 128);
        let (p, b, _) = frame(1, 1.151);
        assert_eq!(p.0, 0);
        check_banner(b, 255);
        let (p, b, calls) = frame(2, 2.0);
        assert_eq!(p.0, 0);
        check_banner(b, 255);
        assert!(!has_banner_call(&calls));
        let (p, b, _) = frame(2, 2.075);
        assert!((i32::from(p.0) - 128).abs() <= 1);
        check_banner(b, 255);
        let (p, b, _) = frame(2, 2.151);
        assert_eq!(p.0, 255);
        assert_eq!(b.0, 0);
        assert!((p.1.width() - slot.width()).abs() <= 2.0 && (p.1.height() - slot.height()).abs() <= 2.0);
        assert!(p.2.abs() < 0.01 && (p.3 - 1.0).abs() < 0.01);
        let (p, b, calls) = frame(3, 3.0);
        assert_eq!((p.0, b.0), (255, 0), "loading retains the actual resolved primary, not a new fallback");
        assert!(!has_banner_call(&calls));
    }

    #[test]
    fn re8_capsule_retains_resident_texture_on_loading_matte_on_cold_loading_and_title_only_on_missing() {
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicU8, Ordering},
        };
        use egui::load::{LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};

        const PENDING: u8 = 0;
        const READY: u8 = 1;
        const MISSING: u8 = 2;

        struct PhaseLoader {
            phase: AtomicU8,
            texture: SizedTexture,
            calls: Mutex<Vec<String>>,
        }
        impl TextureLoader for PhaseLoader {
            fn id(&self) -> &str { "re8-primitives-resident-test" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint) -> TextureLoadResult {
                self.calls.lock().unwrap().push(uri.to_owned());
                match self.phase.load(Ordering::Relaxed) {
                    PENDING => Ok(TexturePoll::Pending { size: None }),
                    READY => Ok(TexturePoll::Ready {
                        texture: self.texture,
                    }),
                    _ => Err(LoadError::Loading("HTTP 404 Not Found".into())),
                }
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        // Keep real synthetic pixels resident even in the cold and Missing frames:
        // a cache hit alone then cannot satisfy an assertion about visible paint.
        let size = [30, 45];
        let cover_color = Color32::from_rgb(211, 73, 19);
        let handle = ctx.load_texture(
            "re8-synthetic-cover", egui::ColorImage::filled(size, cover_color),
            egui::TextureOptions::LINEAR,
        );
        let cover_id = handle.id();
        let loader = Arc::new(PhaseLoader {
            texture: SizedTexture::new(cover_id, vec2(size[0] as f32, size[1] as f32)),
            phase: AtomicU8::new(PENDING),
            calls: Mutex::new(Vec::new()),
        });
        ctx.add_texture_loader(loader.clone());

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let resting = Rect::from_min_size(pos2(80.0, 200.0), vec2(255.0, 382.5));
        let url = "https://cdn.example/re8/4200/library_600x900.jpg";
        let title_marker = "RE8 Fallback Title";
        let has_title = |shapes: &[egui::epaint::ClippedShape]| {
            flatten_clipped_shapes(shapes)
                .iter()
                .any(|s| matches!(s, egui::Shape::Text(t) if t.galley.text() == title_marker))
        };
        let cover_alpha = |shapes: &[egui::epaint::ClippedShape]| {
            flatten_clipped_shapes(shapes).into_iter().filter_map(|shape| match shape {
                egui::Shape::Rect(r) if r.brush.as_ref().is_some_and(|b| b.fill_texture_id == cover_id) => Some(r.fill.a()),
                egui::Shape::Mesh(m) if m.texture_id == cover_id => m.vertices.iter().map(|v| v.color.a()).max(),
                _ => None,
            }).max()
        };
        let has_matte = |shapes: &[egui::epaint::ClippedShape], glow| {
            has_capsule_matte(shapes, sp_capsule_card_rect(resting, glow, false),
                screen, corner_radius(SpMetrics::RADIUS_SM), ctx.pixels_per_point())
        };
        let has_tex = |shapes: &[egui::epaint::ClippedShape]| cover_alpha(shapes).is_some();

        let root_a = std::env::temp_dir().join("w112-steam-a");
        let root_b = std::env::temp_dir().join("w112-steam-b");
        let source = super::super::library::gap15::card_art_source;
        let english_a = source(Some(&root_a), "english");
        let clock = std::cell::Cell::new(0.0);
        let run_scoped = |textures: &mut FrameTextures, account: u32, glow: f32, urls: &[&str], pending: bool, origin: Id, kind| {
            let hit = Hit { focused: glow > 0.5, glow, activated: false, response: None };
            let meta = CapsuleCoverMeta {
                account,
                app_id: 4200,
                kind,
                request_size: resting.size(),
                upstream_pending: if pending { CardArtProbe::Pending(origin) } else { CardArtProbe::Checked(origin) },
            };
            let time = clock.get();
            clock.set(time + 1.0 / 60.0);
            let mut out = ctx.run_ui(egui::RawInput { time: Some(time), screen_rect: Some(screen), ..Default::default() }, |ui| {
                sp_capsule_card_with_meta(
                    ui,
                    resting,
                    urls,
                    meta,
                    &hit,
                    SpCapsuleStyle::default(),
                    1.0,
                    0.0,
                    CapsuleArtTreatment::Standard,
                    |p, shown| {
                        p.text(
                            shown.center(),
                            Align2::CENTER_CENTER,
                            title_marker,
                            w::font_bold(16.0),
                            SpPalette::HIGH_EMPHASIS,
                        );
                    },
                );
            });
            textures.with_frame(&mut out, |frame, output| {
                let image = frame.image(cover_id).expect("managed cover uploaded to this renderer");
                assert_eq!(image.size, size);
                assert_eq!(image.pixels[(size[1] / 2) * size[0] + size[0] / 2], cover_color);
                // Rounded Image::paint_at supplies a Rect brush. Check the submitted
                // geometry too: the correct ID must draw actual ink at this card.
                let meshes = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                let submitted = meshes.iter().filter_map(|prim| match &prim.primitive {
                    egui::epaint::Primitive::Mesh(m) if m.texture_id == cover_id
                        && !m.indices.is_empty() && prim.clip_rect.contains(resting.center())
                        && m.calc_bounds().contains(resting.center()) => m.vertices.iter().map(|v| v.color.a()).max(),
                    _ => None,
                }).max();
                assert_eq!(cover_alpha(&output.shapes), submitted, "cover paint must reach the clipped mesh");
                assert_ne!(submitted, Some(0), "transparent geometry is not a resident cover");
            });
            out.shapes
        };

        let run_card = |textures: &mut FrameTextures, account, glow, urls: &[&str], pending| {
            run_scoped(textures, account, glow, urls, pending, english_a, CapsuleCoverKind::Portrait)
        };

        // Frame 1: Cold Pending -> dark matte ONLY (0 title glyphs, 0 texture).
        let f1 = run_card(&mut textures, 7, 0.0, &[url], false);
        assert!(!has_title(&f1), "cold Pending must paint 0 title glyphs");
        assert!(has_matte(&f1, 0.0) && !has_tex(&f1));

        // Frame 2: Cold upstream Lookup::Pending (empty urls + upstream_pending=true) -> 0 title glyphs.
        let f2 = run_card(&mut textures, 7, 0.0, &[], true);
        assert!(!has_title(&f2), "cold upstream Lookup::Pending must paint 0 title glyphs");

        assert!(has_matte(&f2, 0.0) && !has_tex(&f2));

        // Frame 3: Ready unfocused (glow=0.0) & Frame 4: Ready focused (glow=1.0) -> SAME #sir-fit= URI!
        loader.phase.store(READY, Ordering::Relaxed);
        loader.calls.lock().unwrap().clear();
        let f3 = run_card(&mut textures, 7, 0.0, &[url], false);
        let f4 = run_card(&mut textures, 7, 1.0, &[url], false);
        assert!(!has_tex(&f3) && !has_title(&f3), "cold Ready starts on the already-painted matte");
        assert!(has_matte(&f3, 0.0));
        assert!(has_tex(&f4) && !has_title(&f4));
        assert!(has_matte(&f4, 1.0), "opacity ramp must still have a full matte beneath it");
        {
            let calls = loader.calls.lock().unwrap();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0], calls[1], "focus zoom must keep the EXACT SAME #sir-fit= cache URI");
            assert_eq!(w::parse_sized(&calls[0]), Some((url, true, 256, 384)));
        }

        // One 60 Hz frame into the 150 ms cold fade, the matte still dominates.
        // Seeing a little ink is not enough to promote this cover to full opacity.
        assert!(matches!(cover_alpha(&f4), Some(1..=127)));
        loader.phase.store(PENDING, Ordering::Relaxed);
        let early = run_card(&mut textures, 7, 1.0, &[url], false);
        assert!(has_matte(&early, 1.0) && !has_tex(&early) && !has_title(&early));

        // Restart on the matte and actually paint a settled Ready frame before
        // testing resident retention. Advancing the clock alone is not a paint.
        loader.phase.store(READY, Ordering::Relaxed);
        let restart = run_card(&mut textures, 7, 1.0, &[url], false);
        assert!(has_matte(&restart, 1.0) && !has_tex(&restart) && !has_title(&restart));
        clock.set(clock.get() + 0.2);
        let settled = run_card(&mut textures, 7, 1.0, &[url], false);
        assert_eq!(cover_alpha(&settled), Some(255));
        assert!(!has_title(&settled));

        // Frame 5: both texture and upstream Pending must keep that settled image.
        loader.phase.store(PENDING, Ordering::Relaxed);
        let f5a = run_card(&mut textures, 7, 1.0, &[url], false);
        let f5b = run_card(&mut textures, 7, 1.0, &[], true);
        assert!(cover_alpha(&f5a) == Some(255) && !has_title(&f5a), "TexturePoll::Pending must retain resident cover");
        assert!(cover_alpha(&f5b) == Some(255) && !has_title(&f5b), "Lookup::Pending must retain resident cover");

        // Same-source Header may retain the Portrait during a dual-aspect switch.
        let header = run_scoped(&mut textures, 7, 1.0, &[], true, english_a, CapsuleCoverKind::Header);
        assert!(has_tex(&header) && !has_title(&header));
        // An empty upstream lookup cannot be identified by URL. Isolate both the
        // exact Portrait and fallback Header paths, for both pending stages.
        for origin in [source(Some(&root_a), "schinese"), source(Some(&root_b), "english"), source(None, "english")] {
            for kind in [CapsuleCoverKind::Portrait, CapsuleCoverKind::Header] {
                for (urls, pending) in [(&[][..], true), (&[url][..], false)] {
                    let cold = run_scoped(&mut textures, 7, 1.0, urls, pending, origin, kind);
                    assert!(!has_tex(&cold), "another source's resident art leaked");
                    assert!(!has_title(&cold), "cold Loading must stay matte, even after a source switch");
                    assert!(has_matte(&cold, 1.0));
                }
            }
        }
        // Missing in root B must not erase root A's warm entry on return.
        loader.phase.store(MISSING, Ordering::Relaxed);
        let missing_b = run_scoped(&mut textures, 7, 1.0, &[url], false, source(Some(&root_b), "english"), CapsuleCoverKind::Portrait);
        assert!(has_title(&missing_b));
        loader.phase.store(PENDING, Ordering::Relaxed);
        assert!(has_tex(&run_card(&mut textures, 7, 1.0, &[], true)));

        // Frame 6: Different account (account=8) MUST NOT inherit account 7's resident cover!
        let f6 = run_card(&mut textures, 8, 0.0, &[url], false);
        assert!(!has_tex(&f6), "resident retention must be account-scoped");
        assert!(!has_title(&f6), "account 8 cold Pending still paints dark matte only");
        assert!(has_matte(&f6, 0.0));

        // Frame 7: Permanent HTTP 404 (CoverStatus::Missing) paints title fallback cleanly!
        loader.phase.store(MISSING, Ordering::Relaxed);
        let pending_missing=run_card(&mut textures, 7,0.0,&[url],true);
        assert!(has_tex(&pending_missing)&&!has_title(&pending_missing),
            "a failed first candidate cannot retire the live thumbnail while the app probe is pending");
        let f7 = run_card(&mut textures, 7, 0.0, &[url], false);
        assert!(has_title(&f7), "CoverStatus::Missing must paint title-text fallback");
        assert!(!has_tex(&f7));
        assert!(has_matte(&f7, 0.0), "confirmed Missing retains the neutral material under the title");

        // Frame 8: forget_all_images() invalidates resident cache cleanly.
        loader.phase.store(READY, Ordering::Relaxed);
        let before_forget = run_card(&mut textures, 7, 0.0, &[url], false);
        assert!(has_tex(&before_forget) && !has_title(&before_forget));
        ctx.forget_all_images();
        loader.phase.store(PENDING, Ordering::Relaxed);
        let f8 = run_card(&mut textures, 7, 0.0, &[url], false);
        assert!(!has_tex(&f8), "forget_all_images must clear resident cover cache");
        assert!(!has_title(&f8));
        assert!(has_matte(&f8, 0.0));

        drop(handle);
        let mut released = ctx.run_ui(egui::RawInput { time: Some(clock.get()), ..Default::default() }, |_| {});
        textures.finish(&mut released);
        assert!(textures.image(cover_id).is_none(), "renderer must consume the managed cover free");
    }

    #[test]
    fn w17_library_tabs_match_capsule_geometry_keep_counts_and_leave_standard_style() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let rect = Rect::from_min_size(pos2(54.0, 72.0), vec2(1812.0, 104.4));
        let ids = [Id::unique("w17-lib-all"), Id::unique("w17-lib-installed")];
        let tabs = [
            SpTabItem { id: ids[0], label: "All Games", count: Some(137), unread_dot: false },
            SpTabItem { id: ids[1], label: "Installed", count: Some(29), unread_dot: false },
        ];
        for library in [true, false] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut focus = Focus::default();
            focus.current = Some(ids[1]);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, true);
                let found = if library {
                    sp_library_tab_bar(ui, &mut focus, rect, screen, &tabs, 0, GlyphFamily::SteamDeck, 1.8)
                } else {
                    sp_tab_bar(ui, &mut focus, rect, screen, &tabs, 0, GlyphFamily::SteamDeck, 1.8)
                };
                assert_eq!(found, Some(1));
                let hit = ui.ctx().read_response(ids[1]).expect("current tab target").interact_rect;
                assert!(hit.height() >= paint::MIN_HIT_TARGET_PX && rect.contains_rect(hit));
            });
            textures.finish(&mut out);
            let filled_tab = |fill| out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.fill == fill && r.rect.height() > 55.0 && r.rect.width() > 80.0 => Some(r),
                _ => None,
            }).expect("tab capsule fill");
            for fill in [SpPalette::SURFACE_TRANSLUCENT_15, SpPalette::FOCUS_BG] {
                let tab = filled_tab(fill);
                let expected_h = if library { 64.8 } else { 57.6 };
                let expected_cy = if library { 131.4 } else { 124.2 };
                let expected_r = if library { 32.0 } else { 4.0 };
                assert!((tab.rect.height() - expected_h).abs() < 0.5);
                assert!((tab.rect.center().y - expected_cy).abs() < 0.5);
                assert!((f32::from(tab.corner_radius.nw) - expected_r).abs() <= 1.0);
            }
            for count in ["137", "29"] {
                assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == count)));
            }
        }
    }

    #[test]
    fn tab_bar_flanks_lb_rb_and_activates_clicked_tab() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let bar_rect = Rect::from_min_size(pos2(0.0, 320.0), vec2(1280.0, 48.0));
        let tabs = [
            SpTabItem {
                id: Id::unique("sp-tab-whats-new"),
                label: "What's New",
                count: None,
                unread_dot: true,
            },
            SpTabItem {
                id: Id::unique("sp-tab-friends"),
                label: "Friends",
                count: Some(3),
                unread_dot: false,
            },
            SpTabItem {
                id: Id::unique("sp-tab-recommended"),
                label: "Recommended",
                count: None,
                unread_dot: false,
            },
        ];

        // 1. Focus each tab in turn to verify >= 44px hit targets and collect tab 2 center.
        let mut focus = Focus::default();
        let mut tab_rects = [Rect::NOTHING; 3];
        for (idx, tab) in tabs.iter().enumerate() {
            focus.current = Some(tab.id);
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(1.0 + idx as f64 * 0.1),
                    ..Default::default()
                },
                |ui| {
                    focus.begin(ui, None, false);
                    let act = sp_tab_bar(
                        ui,
                        &mut focus,
                        bar_rect,
                        screen,
                        &tabs,
                        0,
                        GlyphFamily::SteamDeck,
                        1.0,
                    );
                    assert_eq!(act, None);
                    let (hit_rect, place) = focus.focused().expect("focused tab must be registered");
                    assert_eq!(place, Place::Page);
                    assert!(
                        hit_rect.width() >= paint::MIN_HIT_TARGET_PX
                            && hit_rect.height() >= paint::MIN_HIT_TARGET_PX,
                        "tab {idx} hit target {hit_rect:?} must be >= 44x44px"
                    );
                    tab_rects[idx] = hit_rect;
                },
            );
            textures.finish(&mut out);
            assert_all_shapes_finite(&out.shapes);

            // Focus ring must be suppressed when a tab pill owns `#ffffff` focus styling.
            let mut out_ring = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(1.05 + idx as f64 * 0.1),
                    ..Default::default()
                },
                |ui| {
                    focus.paint_ring(ui, &ui::Theme::default(), 1.0, 2.0, screen);
                },
            );
            textures.finish(&mut out_ring);
            assert!(
                out_ring.shapes.is_empty(),
                "sp_tab_bar must call focus.hide_ring() on focused tab"
            );

            if idx == 1 {
                let flat = flatten_clipped_shapes(&out.shapes);
                let texts: Vec<String> = flat
                    .iter()
                    .filter_map(|s| match s {
                        egui::Shape::Text(t) => Some(t.galley.job.text.clone()),
                        _ => None,
                    })
                    .collect();
                assert!(texts.iter().any(|t| t == "LB"), "must paint flanking LB glyph, got {texts:?}");
                assert!(texts.iter().any(|t| t == "RB"), "must paint flanking RB glyph, got {texts:?}");
                assert!(texts.iter().any(|t| t == "WHAT'S NEW"));
                assert!(texts.iter().any(|t| t == "FRIENDS"));
                assert!(texts.iter().any(|t| t == "RECOMMENDED"));
                assert!(texts.iter().any(|t| t == "3"), "must paint tab count badge");
                assert!(
                    flat.iter()
                        .any(|s| matches!(s, egui::Shape::Rect(r) if r.fill == SpPalette::FOCUS_BG)),
                    "focused tab must paint #ffffff pill fill"
                );
                assert!(
                    flat.iter().any(|s| matches!(
                        s,
                        egui::Shape::Rect(r) if r.fill == SpPalette::SURFACE_TRANSLUCENT_15
                    )),
                    "TabFlank badges and selected tab must paint SURFACE_TRANSLUCENT_15"
                );
                assert!(
                    flat.iter()
                        .any(|s| matches!(s, egui::Shape::Circle(c) if c.fill == SpPalette::BLUE_8)),
                    "unread_dot tab must paint #1a9fff indicator dot"
                );
            }
        }

        // 2. Gamepad A press activates the focused tab (`idx = 1`).
        focus.current = Some(tabs[1].id);
        let mut pad_activated = None;
        let mut out_pad = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(2.0),
                ..Default::default()
            },
            |ui| {
                focus.begin(ui, None, true);
                pad_activated = sp_tab_bar(
                    ui,
                    &mut focus,
                    bar_rect,
                    screen,
                    &tabs,
                    0,
                    GlyphFamily::SteamDeck,
                    1.0,
                );
            },
        );
        textures.finish(&mut out_pad);
        assert_eq!(pad_activated, Some(1), "gamepad A press must activate focused tab");

        // 3. Pointer press + release on tab 2 activates tab 2.
        let click_pos = tab_rects[2].center();
        let mut out_down = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(2.5),
                events: vec![
                    egui::Event::PointerMoved(click_pos),
                    egui::Event::PointerButton {
                        pos: click_pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |ui| {
                focus.begin(ui, None, false);
                sp_tab_bar(
                    ui,
                    &mut focus,
                    bar_rect,
                    screen,
                    &tabs,
                    0,
                    GlyphFamily::SteamDeck,
                    1.0,
                );
            },
        );
        textures.finish(&mut out_down);

        let mut click_activated = None;
        let mut out_up = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(2.55),
                events: vec![egui::Event::PointerButton {
                    pos: click_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ui| {
                focus.begin(ui, None, false);
                click_activated = sp_tab_bar(
                    ui,
                    &mut focus,
                    bar_rect,
                    screen,
                    &tabs,
                    0,
                    GlyphFamily::SteamDeck,
                    1.0,
                );
            },
        );
        textures.finish(&mut out_up);
        assert_eq!(click_activated, Some(2), "pointer click on tab 2 must return Some(2)");

        // 4. Empty tabs and NaN rect return None and emit 0 shapes.
        let mut out_bad = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(3.0),
                ..Default::default()
            },
            |ui| {
                assert_eq!(
                    sp_tab_bar(ui, &mut focus, bar_rect, screen, &[], 0, GlyphFamily::Xbox, 1.0),
                    None
                );
                assert_eq!(
                    sp_tab_bar(
                        ui,
                        &mut focus,
                        Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(400.0, 48.0)),
                        screen,
                        &tabs,
                        0,
                        GlyphFamily::Xbox,
                        f32::NAN,
                    ),
                    None
                );
            },
        );
        textures.finish(&mut out_bad);
        assert!(out_bad.shapes.is_empty());
    }

    #[test]
    fn m42i_live_ribbon_masks_ink_and_pointer_but_keeps_logical_focus() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1024.0, 720.0));
        let band = Rect::from_min_size(pos2(20.0, 190.0), vec2(984.0, 60.0));
        let id = Id::new("m42i-current-ribbon-tab");
        let tabs = [SpTabItem {
            id, label: "Lange \u{00dc}bersicht zur Spielesammlung",
            count: Some(1234), unread_dot: true,
        }];
        for library in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut focus = Focus::default();
            focus.current = Some(id);
            let mut time = 0.0;
            let mut render = |clip, gamepad, events| {
                let mut activation = None;
                let mut logical = None;
                let mut pointer = None;
                time += 0.05;
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen), time: Some(time), events, ..Default::default()
                    },
                    |ui| {
                        focus.begin(ui, None, gamepad);
                        activation = if library {
                            sp_library_tab_bar(ui, &mut focus, band, clip, &tabs, 0,
                                GlyphFamily::SteamDeck, 1.25)
                        } else {
                            sp_tab_bar(ui, &mut focus, band, clip, &tabs, 0,
                                GlyphFamily::SteamDeck, 1.25)
                        };
                        logical = focus.focused().map(|(rect, _)| rect);
                        pointer = ui.ctx().read_response(id).map(|r| r.interact_rect);
                    },
                );
                textures.finish(&mut output);
                (activation, logical, pointer, output.shapes)
            };

            let (_, logical, _, _) = render(screen, false, vec![]);
            let logical = logical.expect("the actual live lane is registered");
            let clip = Rect::from_min_max(pos2(logical.center().x, band.top()), band.max);
            let (_, stable, pointer, ink) = render(clip, false, vec![]);
            assert_eq!(stable, Some(logical));
            assert_eq!(pointer, Some(logical.intersect(clip)));
            assert!(ink.iter().any(|s| matches!(
                &s.shape, egui::Shape::Rect(r)
                    if r.fill == SpPalette::FOCUS_BG && s.clip_rect == clip
                        && r.rect.left() == logical.left() && r.rect.right() == logical.right()
            )));

            let pointer_event = |pos, pressed| egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let inside = logical.intersect(clip).center();
            let outside = pos2((logical.left() + clip.left()) * 0.5, inside.y);
            for (pos, expected) in [(outside, None), (inside, Some(0))] {
                let (down, _, _, _) = render(clip, false,
                    vec![egui::Event::PointerMoved(pos), pointer_event(pos, true)]);
                assert_eq!(down, None);
                let (up, _, _, _) = render(clip, false, vec![pointer_event(pos, false)]);
                assert_eq!(up, expected);
            }

            let offscreen = band.translate(vec2(0.0, 2.0 * band.height()));
            let (activation, stable, _, ink) = render(offscreen, true, vec![]);
            assert_eq!(activation, Some(0), "a deliberate gamepad press is independent of pointer clip");
            assert_eq!(stable, Some(logical));
            assert!(ink.is_empty(), "a fully masked ribbon must emit no artwork");
        }
    }

    #[test]
    fn slide_drawer_and_scroll_fades_bounds_and_nan_guards() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let bounds = Rect::from_min_size(pos2(0.0, 40.0), vec2(1280.0, 640.0));
        let width = SpMetrics::MAIN_MENU_WIDTH;

        // 1. Left drawer sliding progression: extent = 0.0 -> 0.5 -> 1.0.
        for (extent, expected_left) in [(0.0_f32, -width), (0.5, -width * 0.5), (1.0, 0.0)] {
            let mut panel = Rect::NOTHING;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    let (r, dismissed) = sp_slide_drawer(
                        ui,
                        bounds,
                        false,
                        width,
                        extent,
                        SpPalette::GREYNEUTRAL_2,
                        "test-left",
                        1.0,
                    );
                    panel = r;
                    assert!(!dismissed);
                },
            );
            textures.finish(&mut out);
            assert_all_shapes_finite(&out.shapes);
            assert!((panel.left() - expected_left).abs() < 1e-3);
            assert!((panel.width() - width).abs() < 1e-3);
            assert!((panel.top() - bounds.top()).abs() < 1e-3);
            assert!((panel.bottom() - bounds.bottom()).abs() < 1e-3);
            if extent == 1.0 {
                let flat = flatten_clipped_shapes(&out.shapes);
                assert!(flat.iter().any(|s| matches!(
                    s,
                    egui::Shape::Rect(r) if r.fill == SpPalette::BAR_TRANSLUCENT_BG
                )));
                assert!(flat.iter().any(|s| matches!(
                    s,
                    egui::Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_2
                )));
                assert!(flat.iter().any(|s| matches!(
                    s,
                    egui::Shape::LineSegment { stroke, .. } if stroke.color == SpPalette::GREYNEUTRAL_8
                )));
            }
        }

        // 2. Right drawer sliding progression: extent = 0.0 -> 0.5 -> 1.0.
        for (extent, expected_left) in [
            (0.0_f32, bounds.right()),
            (0.5, bounds.right() - width * 0.5),
            (1.0, bounds.right() - width),
        ] {
            let mut panel = Rect::NOTHING;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    let (r, dismissed) = sp_slide_drawer(
                        ui,
                        bounds,
                        true,
                        width,
                        extent,
                        SpPalette::GREYNEUTRAL_2,
                        "test-right",
                        1.0,
                    );
                    panel = r;
                    assert!(!dismissed);
                },
            );
            textures.finish(&mut out);
            assert_all_shapes_finite(&out.shapes);
            assert!((panel.left() - expected_left).abs() < 1e-3);
            assert!((panel.width() - width).abs() < 1e-3);
        }

        // 3. Outside-scrim click dismisses left drawer; inside-panel click does not.
        let outside_pos = pos2(width + 80.0, bounds.center().y);
        let mut out_warm = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(0.9),
                events: vec![egui::Event::PointerMoved(outside_pos)],
                ..Default::default()
            },
            |ui| {
                let (_, dismissed) = sp_slide_drawer(
                    ui,
                    bounds,
                    false,
                    width,
                    1.0,
                    SpPalette::GREYNEUTRAL_2,
                    "test-click",
                    1.0,
                );
                assert!(!dismissed);
            },
        );
        textures.finish(&mut out_warm);

        let mut out_d1 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(1.0),
                events: vec![
                    egui::Event::PointerMoved(outside_pos),
                    egui::Event::PointerButton {
                        pos: outside_pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |ui| {
                let (_, dismissed) = sp_slide_drawer(
                    ui,
                    bounds,
                    false,
                    width,
                    1.0,
                    SpPalette::GREYNEUTRAL_2,
                    "test-click",
                    1.0,
                );
                assert!(!dismissed);
            },
        );
        textures.finish(&mut out_d1);

        let mut dismissed_outside = false;
        let mut out_d2 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(1.05),
                events: vec![egui::Event::PointerButton {
                    pos: outside_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ui| {
                let (_, dismissed) = sp_slide_drawer(
                    ui,
                    bounds,
                    false,
                    width,
                    1.0,
                    SpPalette::GREYNEUTRAL_2,
                    "test-click",
                    1.0,
                );
                dismissed_outside = dismissed;
            },
        );
        textures.finish(&mut out_d2);
        assert!(dismissed_outside, "clicking scrim outside left drawer must dismiss");

        let inside_pos = pos2(width * 0.5, bounds.center().y);
        let mut out_in1 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(2.0),
                events: vec![
                    egui::Event::PointerMoved(inside_pos),
                    egui::Event::PointerButton {
                        pos: inside_pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |ui| {
                sp_slide_drawer(
                    ui,
                    bounds,
                    false,
                    width,
                    1.0,
                    SpPalette::GREYNEUTRAL_2,
                    "test-click",
                    1.0,
                );
            },
        );
        textures.finish(&mut out_in1);
        let mut dismissed_inside = true;
        let mut out_in2 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(2.05),
                events: vec![egui::Event::PointerButton {
                    pos: inside_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ui| {
                let (_, dismissed) = sp_slide_drawer(
                    ui,
                    bounds,
                    false,
                    width,
                    1.0,
                    SpPalette::GREYNEUTRAL_2,
                    "test-click",
                    1.0,
                );
                dismissed_inside = dismissed;
            },
        );
        textures.finish(&mut out_in2);
        assert!(!dismissed_inside, "clicking inside drawer panel must not dismiss");

        // 4. `sp_scroll_fades`: none when no overflow; 1 at top/bottom; 2 at mid-scroll.
        let vp = Rect::from_min_size(pos2(0.0, 40.0), vec2(240.0, 300.0));
        for (scroll_pos, content_h, expected_meshes) in [
            (0.0_f32, 280.0_f32, 0_usize),
            (0.0, 600.0, 1),
            (120.0, 600.0, 2),
            (300.0, 600.0, 1),
        ] {
            let mut out_f = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    sp_scroll_fades(
                        ui.painter(),
                        vp,
                        scroll_pos,
                        content_h,
                        SpPalette::GREYNEUTRAL_2,
                        1.0,
                    );
                },
            );
            textures.finish(&mut out_f);
            assert_all_shapes_finite(&out_f.shapes);
            let meshes = flatten_clipped_shapes(&out_f.shapes)
                .iter()
                .filter(|s| matches!(s, egui::Shape::Mesh(_)))
                .count();
            assert_eq!(
                meshes, expected_meshes,
                "scroll_pos={scroll_pos}, content_h={content_h} expected {expected_meshes} fades"
            );
        }

        // 5. NaN / degenerate inputs to both `sp_slide_drawer` and `sp_scroll_fades` emit 0 shapes.
        let bad_rect = Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(240.0, 300.0));
        let mut out_nan = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                let (p1, d1) = sp_slide_drawer(
                    ui,
                    bad_rect,
                    false,
                    width,
                    1.0,
                    SpPalette::GREYNEUTRAL_2,
                    "nan-1",
                    1.0,
                );
                assert!(!d1 && p1.min.x.is_finite() && p1.min.y.is_finite());
                let (p2, d2) = sp_slide_drawer(
                    ui,
                    bounds,
                    true,
                    f32::NAN,
                    f32::NAN,
                    SpPalette::GREYNEUTRAL_2,
                    "nan-2",
                    f32::NAN,
                );
                assert!(!d2 && p2.min.x.is_finite() && p2.min.y.is_finite());
                sp_scroll_fades(ui.painter(), bad_rect, 10.0, 500.0, SpPalette::GREYNEUTRAL_2, 1.0);
                sp_scroll_fades(ui.painter(), vp, f32::NAN, 500.0, SpPalette::GREYNEUTRAL_2, 1.0);
                sp_scroll_fades(ui.painter(), vp, 10.0, f32::INFINITY, SpPalette::GREYNEUTRAL_2, 1.0);
                sp_scroll_fades(ui.painter(), vp, 10.0, 500.0, Color32::TRANSPARENT, f32::NAN);
            },
        );
        textures.finish(&mut out_nan);
        assert!(out_nan.shapes.is_empty(), "NaN inputs must emit zero shapes");
    }

    #[test]
    fn gradients_and_radial_backdrop_emit_finite_shapes_and_guard_nan() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let btn = Rect::from_min_size(pos2(40.0, 40.0), vec2(218.0, 48.0));
        let hero_top = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 75.0));

        // 1. Standard radial backdrop emits base rect + radial fan mesh with finite vertices.
        let mut out_rad = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                sp_radial_backdrop(
                    ui.painter(),
                    screen,
                    SpPalette::GREYNEUTRAL_1,
                    SpPalette::GREYNEUTRAL_2,
                    (0.0, 0.0),
                    false,
                );
            },
        );
        textures.finish(&mut out_rad);
        assert_all_shapes_finite(&out_rad.shapes);
        let rad_flat = flatten_clipped_shapes(&out_rad.shapes);
        assert!(
            rad_flat
                .iter()
                .any(|s| matches!(s, egui::Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_2)),
            "radial backdrop must fill base edge color"
        );
        assert!(
            rad_flat.iter().any(|s| matches!(s, egui::Shape::Mesh(m) if !m.vertices.is_empty())),
            "radial backdrop must emit radial gradient mesh"
        );

        // 2. High-contrast radial backdrop collapses to flat `center_color` rect with 0 meshes.
        let mut out_hc = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                sp_radial_backdrop(
                    ui.painter(),
                    screen,
                    SpPalette::GREYNEUTRAL_1,
                    SpPalette::GREYNEUTRAL_2,
                    (0.45, 0.35),
                    true,
                );
            },
        );
        textures.finish(&mut out_hc);
        assert_all_shapes_finite(&out_hc.shapes);
        let hc_flat = flatten_clipped_shapes(&out_hc.shapes);
        assert_eq!(hc_flat.len(), 1);
        assert!(matches!(
            hc_flat[0],
            egui::Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_1
        ));

        // 3. Horizontal (square + rounded) and vertical gradients emit finite meshes.
        let mut out_grad = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                sp_horizontal_gradient(
                    ui.painter(),
                    btn,
                    CornerRadius::ZERO,
                    SpPalette::ACTIVE_TAB_BLUE_22,
                    Color32::TRANSPARENT,
                );
                sp_horizontal_gradient(
                    ui.painter(),
                    btn,
                    corner_radius(SpMetrics::RADIUS_SM),
                    SpPalette::PLAY_GRADIENT_START,
                    SpPalette::PLAY_GRADIENT_END,
                );
                sp_vertical_gradient(
                    ui.painter(),
                    hero_top,
                    SpPalette::BAR_TRANSLUCENT_BG,
                    Color32::TRANSPARENT,
                );
            },
        );
        textures.finish(&mut out_grad);
        assert_all_shapes_finite(&out_grad.shapes);
        let meshes: Vec<_> = flatten_clipped_shapes(&out_grad.shapes)
            .into_iter()
            .filter_map(|s| match s {
                egui::Shape::Mesh(m) => Some(m),
                _ => None,
            })
            .collect();
        assert_eq!(meshes.len(), 3, "expected 2 horizontal + 1 vertical gradient meshes");
        assert_eq!(meshes[0].vertices.len(), 4);
        assert!(meshes[1].vertices.len() > 4, "rounded horizontal gradient uses perimeter fan");
        assert_eq!(meshes[2].vertices.len(), 4);
        assert_eq!(meshes[2].vertices[0].color, SpPalette::BAR_TRANSLUCENT_BG);
        assert_eq!(meshes[2].vertices[2].color, Color32::TRANSPARENT);

        // 4. NaN, Inf, Rect::ZERO, Rect::NOTHING, and fully transparent gradients emit 0 shapes.
        let nan_rect = Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(200.0, 50.0));
        let mut out_bad = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                sp_radial_backdrop(
                    ui.painter(),
                    nan_rect,
                    SpPalette::GREYNEUTRAL_1,
                    SpPalette::GREYNEUTRAL_2,
                    (0.0, 0.0),
                    false,
                );
                sp_radial_backdrop(
                    ui.painter(),
                    Rect::ZERO,
                    SpPalette::GREYNEUTRAL_1,
                    SpPalette::GREYNEUTRAL_2,
                    (f32::NAN, f32::INFINITY),
                    false,
                );
                sp_horizontal_gradient(
                    ui.painter(),
                    nan_rect,
                    CornerRadius::same(2),
                    SpPalette::PLAY_GRADIENT_START,
                    SpPalette::PLAY_GRADIENT_END,
                );
                sp_horizontal_gradient(
                    ui.painter(),
                    Rect::ZERO,
                    CornerRadius::ZERO,
                    SpPalette::PLAY_GRADIENT_START,
                    SpPalette::PLAY_GRADIENT_END,
                );
                sp_horizontal_gradient(
                    ui.painter(),
                    btn,
                    CornerRadius::ZERO,
                    Color32::TRANSPARENT,
                    Color32::TRANSPARENT,
                );
                sp_vertical_gradient(
                    ui.painter(),
                    Rect::NOTHING,
                    SpPalette::BAR_TRANSLUCENT_BG,
                    Color32::TRANSPARENT,
                );
                sp_vertical_gradient(
                    ui.painter(),
                    Rect::ZERO,
                    SpPalette::BAR_TRANSLUCENT_BG,
                    Color32::TRANSPARENT,
                );
            },
        );
        textures.finish(&mut out_bad);
        assert!(out_bad.shapes.is_empty(), "degenerate/NaN gradient calls must emit 0 shapes");

        // 5. Non-finite center_uv on a valid rect sanitizes safely without panicking.
        let mut out_uv = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                sp_radial_backdrop(
                    ui.painter(),
                    screen,
                    SpPalette::GREYNEUTRAL_1,
                    SpPalette::GREYNEUTRAL_2,
                    (f32::NAN, f32::INFINITY),
                    false,
                );
            },
        );
        textures.finish(&mut out_uv);
        assert_all_shapes_finite(&out_uv.shapes);
    }

    #[test]
    fn sp_button_all_kinds_and_progress_bar_render_and_activate() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let kinds = [
            (SpButtonKind::PlayGreen, Some(icons::PLAY), "Play", Rect::from_min_size(pos2(40.0, 40.0), vec2(218.0, 48.0))),
            (SpButtonKind::InstallBlue, Some(icons::DOWNLOAD), "Install", Rect::from_min_size(pos2(280.0, 40.0), vec2(218.0, 48.0))),
            (SpButtonKind::Neutral, None, "Browse files", Rect::from_min_size(pos2(520.0, 40.0), vec2(160.0, 48.0))),
            (SpButtonKind::Danger, Some(icons::STOP), "Stop", Rect::from_min_size(pos2(700.0, 40.0), vec2(120.0, 48.0))),
            // Intentionally smaller than 44px to assert >= 44px hit-target enforcement.
            (SpButtonKind::IconSquare, Some(icons::GEAR), "", Rect::from_min_size(pos2(840.0, 40.0), vec2(32.0, 32.0))),
        ];

        let mut focus = Focus::default();
        for (idx, &(kind, icon, label, rect)) in kinds.iter().enumerate() {
            let id = Id::unique(("sp-btn-test", idx));
            focus.current = Some(id);
            let mut hit_activated = false;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(1.0 + idx as f64 * 0.1),
                    ..Default::default()
                },
                |ui| {
                    focus.begin(ui, None, true);
                    let hit = sp_button(ui, &mut focus, id, rect, screen, icon, label, kind, None, 1.0);
                    assert!(hit.focused);
                    hit_activated = hit.activated;
                    let (hit_rect, place) = focus.focused().expect("focused button must be registered");
                    assert_eq!(place, Place::Page);
                    assert!(
                        hit_rect.width() >= paint::MIN_HIT_TARGET_PX
                            && hit_rect.height() >= paint::MIN_HIT_TARGET_PX,
                        "button {kind:?} hit target {hit_rect:?} must be >= 44x44px"
                    );
                },
            );
            textures.finish(&mut out);
            assert!(hit_activated, "button {kind:?} must activate on gamepad A press");
            assert_all_shapes_finite(&out.shapes);

            // Focused `sp_button` must suppress external focus ring.
            let mut out_ring = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(1.05 + idx as f64 * 0.1),
                    ..Default::default()
                },
                |ui| {
                    focus.paint_ring(ui, &ui::Theme::default(), 1.0, 2.0, screen);
                },
            );
            textures.finish(&mut out_ring);
            assert!(out_ring.shapes.is_empty(), "sp_button must call focus.hide_ring() when focused");

            let flat = flatten_clipped_shapes(&out.shapes);
            match kind {
                SpButtonKind::PlayGreen | SpButtonKind::InstallBlue => {
                    assert!(
                        flat.iter().any(|s| matches!(s, egui::Shape::Mesh(_))),
                        "{kind:?} must paint horizontal gradient mesh"
                    );
                }
                SpButtonKind::Neutral | SpButtonKind::IconSquare => {
                    assert!(
                        flat.iter().any(|s| matches!(s, egui::Shape::Rect(r) if r.fill == Color32::from_rgb(0x39, 0x3f, 0x49))),
                        "{kind:?} must paint the pressed slate on the activation frame"
                    );
                }
                SpButtonKind::Danger => {
                    assert!(
                        flat.iter().any(|s| matches!(s, egui::Shape::Rect(r) if r.fill == Color32::from_rgb(162, 40, 20))),
                        "Danger activation must use the darker destructive fill"
                    );
                }
            }
        }

        // Progress bar overlay (`progress: Some(0.55)` and `Some(f32::NAN)` safety).
        let prog_id = Id::unique("sp-btn-progress");
        let prog_rect = Rect::from_min_size(pos2(40.0, 120.0), vec2(218.0, 48.0));
        focus.current = None;
        let mut out_prog = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(2.0),
                ..Default::default()
            },
            |ui| {
                focus.begin(ui, None, false);
                let h = sp_button(
                    ui,
                    &mut focus,
                    prog_id,
                    prog_rect,
                    screen,
                    None,
                    "Downloading 55%",
                    SpButtonKind::InstallBlue,
                    Some(0.55),
                    1.0,
                );
                assert!(!h.activated);
                let _ = sp_button(
                    ui,
                    &mut focus,
                    Id::unique("sp-btn-prog-nan"),
                    Rect::from_min_size(pos2(300.0, 120.0), vec2(218.0, 48.0)),
                    screen,
                    None,
                    "Sync",
                    SpButtonKind::InstallBlue,
                    Some(f32::NAN),
                    f32::NAN,
                );
            },
        );
        textures.finish(&mut out_prog);
        assert_all_shapes_finite(&out_prog.shapes);
        assert!(
            flatten_clipped_shapes(&out_prog.shapes)
                .iter()
                .any(|s| matches!(s, egui::Shape::Rect(r) if r.fill == SpPalette::BLUE_8)),
            "progress button must paint #1a9fff progress fill"
        );

        // Non-finite rect returns empty Hit and emits 0 shapes.
        let mut out_nan = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(2.5),
                ..Default::default()
            },
            |ui| {
                focus.begin(ui, None, true);
                let hit = sp_button(
                    ui,
                    &mut focus,
                    Id::unique("sp-btn-nan"),
                    Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(218.0, 48.0)),
                    screen,
                    Some(icons::PLAY),
                    "Play",
                    SpButtonKind::PlayGreen,
                    None,
                    1.0,
                );
                assert!(!hit.focused && !hit.activated);
            },
        );
        textures.finish(&mut out_nan);
        assert!(out_nan.shapes.is_empty());
    }

    #[test]
    fn field_rows_modal_shell_and_dropdown_overlay_work_headlessly() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));

        // 1. `sp_section_header`, `sp_row_action` (normal + danger), `sp_row_toggle`, `sp_row_info`, `sp_warning_callout`.
        let mut focus = Focus::default();
        let act_id = Id::unique("sp-row-action-normal");
        let danger_id = Id::unique("sp-row-action-danger");
        let toggle_id = Id::unique("sp-row-toggle");
        focus.current = Some(act_id);

        let mut act_hit = false;
        let mut out_rows = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(1.0),
                ..Default::default()
            },
            |ui| {
                focus.begin(ui, None, true);
                sp_section_header(
                    ui.painter(),
                    Rect::from_min_size(pos2(40.0, 20.0), vec2(400.0, 24.0)),
                    "General",
                    1.0,
                );
                let h1 = sp_row_action(
                    ui,
                    &mut focus,
                    act_id,
                    Rect::from_min_size(pos2(40.0, 50.0), vec2(400.0, 48.0)),
                    screen,
                    "Auto-Updates",
                    Some("Always keep this game updated"),
                    Some("High Priority"),
                    false,
                    1.0,
                );
                act_hit = h1.activated;
                assert!(h1.focused);

                let h2 = sp_row_toggle(
                    ui,
                    &mut focus,
                    toggle_id,
                    Rect::from_min_size(pos2(40.0, 100.0), vec2(400.0, 48.0)),
                    screen,
                    "Enable Steam Overlay",
                    Some("Available while in-game"),
                    true,
                    1.0,
                );
                assert!(!h2.focused);

                sp_row_info(
                    ui.painter(),
                    Rect::from_min_size(pos2(40.0, 152.0), vec2(400.0, 48.0)),
                    "Build ID",
                    "14289012",
                    1.0,
                );
                sp_warning_callout(
                    ui.painter(),
                    Rect::from_min_size(pos2(40.0, 210.0), vec2(400.0, 56.0)),
                    "Switching beta branch will download updated files.",
                    false,
                    1.0,
                );
                sp_warning_callout(
                    ui.painter(),
                    Rect::from_min_size(pos2(40.0, 276.0), vec2(400.0, 56.0)),
                    "Uninstalling removes all local game files.",
                    true,
                    1.0,
                );
            },
        );
        textures.finish(&mut out_rows);
        assert!(act_hit, "focused sp_row_action must activate on A press");
        assert_all_shapes_finite(&out_rows.shapes);
        let flat_rows = flatten_clipped_shapes(&out_rows.shapes);
        assert!(
            flat_rows.iter().any(|s| matches!(s, egui::Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_8)),
            "focused sp_row_action must fill with #3d4450"
        );
        assert!(
            flat_rows.iter().any(|s| matches!(s, egui::Shape::LineSegment { stroke, .. } if stroke.color == SpPalette::FIELD_SEPARATOR)),
            "Field.Classic rows must paint FIELD_SEPARATOR hairline"
        );
        assert!(
            flat_rows.iter().any(|s| matches!(s, egui::Shape::Rect(r) if r.fill == SpPalette::AMBER)),
            "non-destructive callout must paint amber accent bar"
        );
        assert!(
            flat_rows.iter().any(|s| matches!(s, egui::Shape::Rect(r) if r.fill == SpPalette::DESTRUCTIVE_RED)),
            "destructive callout must paint red accent bar"
        );

        // Focused danger action row paints `#de3618`.
        focus.current = Some(danger_id);
        let mut out_danger = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(1.2),
                ..Default::default()
            },
            |ui| {
                focus.begin(ui, None, false);
                let hd = sp_row_action(
                    ui,
                    &mut focus,
                    danger_id,
                    Rect::from_min_size(pos2(40.0, 340.0), vec2(400.0, 48.0)),
                    screen,
                    "Uninstall",
                    None,
                    None,
                    true,
                    1.0,
                );
                assert!(hd.focused);
            },
        );
        textures.finish(&mut out_danger);
        assert!(
            flatten_clipped_shapes(&out_danger.shapes)
                .iter()
                .any(|s| matches!(s, egui::Shape::Rect(r) if r.fill == SpPalette::DESTRUCTIVE_RED)),
            "danger focused sp_row_action must fill with #de3618"
        );

        // 2. `sp_modal_shell` layout + outside-click dismissal vs inside-click non-dismissal.
        let card = Rect::from_center_size(screen.center(), vec2(320.0, 260.0));
        let outside_pt = pos2(20.0, 20.0);
        let mut out_m0 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(2.0),
                events: vec![egui::Event::PointerMoved(outside_pt)],
                ..Default::default()
            },
            |ui| {
                let chrome = sp_modal_shell(ui, screen, card, 1.0, Some("Manage"), 1.0);
                assert!(!chrome.dismissed_outside);
                assert!(chrome.content_rect.top() > card.top(), "title header must reserve top space");
                assert_eq!(chrome.content_rect.bottom(), card.bottom());
            },
        );
        textures.finish(&mut out_m0);
        assert_all_shapes_finite(&out_m0.shapes);
        let m0_flat = flatten_clipped_shapes(&out_m0.shapes);
        assert!(m0_flat.iter().any(|s| matches!(s, egui::Shape::Rect(r) if r.fill == SpPalette::MODAL_SCRIM_40)));
        assert!(m0_flat.iter().any(|s| matches!(s, egui::Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_6)));

        let mut out_m1 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(2.1),
                events: vec![
                    egui::Event::PointerMoved(outside_pt),
                    egui::Event::PointerButton {
                        pos: outside_pt,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |ui| {
                let chrome = sp_modal_shell(ui, screen, card, 1.0, Some("Manage"), 1.0);
                assert!(!chrome.dismissed_outside);
            },
        );
        textures.finish(&mut out_m1);

        let mut dismissed = false;
        let mut out_m2 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(2.15),
                events: vec![egui::Event::PointerButton {
                    pos: outside_pt,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ui| {
                let chrome = sp_modal_shell(ui, screen, card, 1.0, Some("Manage"), 1.0);
                dismissed = chrome.dismissed_outside;
            },
        );
        textures.finish(&mut out_m2);
        assert!(dismissed, "clicking scrim outside sp_modal_shell must set dismissed_outside");

        // Inside-card click must NOT dismiss.
        let inside_pt = card.center();
        let mut out_in1 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(2.3),
                events: vec![
                    egui::Event::PointerMoved(inside_pt),
                    egui::Event::PointerButton {
                        pos: inside_pt,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |ui| {
                let _ = sp_modal_shell(ui, screen, card, 1.0, Some("Manage"), 1.0);
            },
        );
        textures.finish(&mut out_in1);
        let mut inside_dismissed = true;
        let mut out_in2 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(2.35),
                events: vec![egui::Event::PointerButton {
                    pos: inside_pt,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ui| {
                let chrome = sp_modal_shell(ui, screen, card, 1.0, Some("Manage"), 1.0);
                inside_dismissed = chrome.dismissed_outside;
            },
        );
        textures.finish(&mut out_in2);
        assert!(!inside_dismissed, "clicking inside sp_modal_shell card must not dismiss");

        // 3. `sp_dropdown_overlay`: Open -> Selected(1) via A press -> Cancelled via outside click & empty options.
        let options = ["Always keep updated", "Only update on launch", "High Priority"];
        let mut dd_focus = Focus::default();

        // Frame 1: Open, initializes focus to `selected = 1` and renders checkmark.
        let mut outcome_open = SpDropdownOutcome::Cancelled;
        let mut out_dd1 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(3.0),
                ..Default::default()
            },
            |ui| {
                dd_focus.begin(ui, None, false);
                outcome_open = sp_dropdown_overlay(
                    ui,
                    &mut dd_focus,
                    screen,
                    "Automatic Updates",
                    &options,
                    1,
                    1.0,
                );
            },
        );
        textures.finish(&mut out_dd1);
        assert_eq!(outcome_open, SpDropdownOutcome::Open);
        assert_all_shapes_finite(&out_dd1.shapes);
        let dd_texts: Vec<String> = flatten_clipped_shapes(&out_dd1.shapes)
            .into_iter()
            .filter_map(|s| match s {
                egui::Shape::Text(t) => Some(t.galley.job.text.clone()),
                _ => None,
            })
            .collect();
        assert!(dd_texts.iter().any(|t| t == icons::CHECK), "selected option must render checkmark");

        // Frame 2: Gamepad A press selects the focused option (`1`).
        let mut outcome_sel = SpDropdownOutcome::Open;
        let mut out_dd2 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(3.1),
                ..Default::default()
            },
            |ui| {
                dd_focus.begin(ui, None, true);
                outcome_sel = sp_dropdown_overlay(
                    ui,
                    &mut dd_focus,
                    screen,
                    "Automatic Updates",
                    &options,
                    1,
                    1.0,
                );
            },
        );
        textures.finish(&mut out_dd2);
        assert_eq!(outcome_sel, SpDropdownOutcome::Selected(1));

        // Selection ended the previous generation. Reopen with a clean
        // foreground frame so egui registers the new generation's outside
        // targets before a press; an opening gesture is not an outside click.
        let mut reopened = SpDropdownOutcome::Cancelled;
        let mut out_reopened = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(3.15),
                ..Default::default()
            },
            |ui| {
                dd_focus.begin(ui, None, false);
                reopened = sp_dropdown_overlay(ui, &mut dd_focus, screen,
                    "Automatic Updates", &options, 1, 1.0);
            },
        );
        textures.finish(&mut out_reopened);
        assert_eq!(reopened, SpDropdownOutcome::Open);

        // Press/release in the real outside hit region cancels the new sheet.
        let dd_out_pt = pos2(12.0, 12.0);
        let mut outcome_down = SpDropdownOutcome::Cancelled;
        let mut out_dd3 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(3.4),
                events: vec![
                    egui::Event::PointerMoved(dd_out_pt),
                    egui::Event::PointerButton {
                        pos: dd_out_pt,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |ui| {
                dd_focus.begin(ui, None, false);
                outcome_down = sp_dropdown_overlay(
                    ui,
                    &mut dd_focus,
                    screen,
                    "Automatic Updates",
                    &options,
                    1,
                    1.0,
                );
            },
        );
        textures.finish(&mut out_dd3);
        assert_eq!(outcome_down, SpDropdownOutcome::Open);

        let mut outcome_cancel = SpDropdownOutcome::Open;
        let mut out_dd4 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(3.45),
                events: vec![egui::Event::PointerButton {
                    pos: dd_out_pt,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ui| {
                dd_focus.begin(ui, None, false);
                outcome_cancel = sp_dropdown_overlay(
                    ui,
                    &mut dd_focus,
                    screen,
                    "Automatic Updates",
                    &options,
                    1,
                    1.0,
                );
            },
        );
        textures.finish(&mut out_dd4);
        assert_eq!(outcome_cancel, SpDropdownOutcome::Cancelled);

        // Empty options & NaN screen cancel cleanly with 0 shapes.
        let mut out_dd_empty = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(3.6),
                ..Default::default()
            },
            |ui| {
                assert_eq!(
                    sp_dropdown_overlay(ui, &mut dd_focus, screen, "Empty", &[], 0, 1.0),
                    SpDropdownOutcome::Cancelled
                );
                assert_eq!(
                    sp_dropdown_overlay(
                        ui,
                        &mut dd_focus,
                        Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(400.0, 400.0)),
                        "Bad",
                        &options,
                        0,
                        f32::NAN,
                    ),
                    SpDropdownOutcome::Cancelled
                );
            },
        );
        textures.finish(&mut out_dd_empty);
        assert!(out_dd_empty.shapes.is_empty());
    }

    #[test]
    fn m4_modal_dialog_shell_paints_and_dismisses_outside() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let card = Rect::from_center_size(screen.center(), vec2(660.0, 300.0));

        let mut chrome = None;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                chrome = Some(sp_modal_dialog_shell(ui, screen, card, 1.0, 1.0));
            },
        );
        textures.finish(&mut out);
        assert_all_shapes_finite(&out.shapes);
        let chrome = chrome.expect("modal chrome");
        assert_eq!(chrome.content_rect, card);
        assert!(!chrome.dismissed_outside);

        let flat = flatten_clipped_shapes(&out.shapes);
        assert!(
            flat.iter().any(|shape| matches!(
                shape,
                egui::Shape::Rect(r)
                    if r.fill == SpPalette::GREYNEUTRAL_2
                        && r.rect == card
                        && r.corner_radius == corner_radius(SpMetrics::RADIUS_SM)
            )),
            "modal dialog shell must paint #0e141b surface with 2px radius"
        );
        assert!(
            flat.iter().any(|shape| matches!(
                shape,
                egui::Shape::Rect(r)
                    if r.rect == card
                        && r.stroke.color == SpPalette::GREYNEUTRAL_6
                        && (r.stroke.width - 2.0).abs() < 1e-4
                        && r.corner_radius == corner_radius(SpMetrics::RADIUS_SM)
            )),
            "modal dialog shell must paint 2px #23262e border"
        );

        // Outside click dismisses.
        let outside = pos2(8.0, 8.0);
        let mut out_down = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(1.0),
                events: vec![
                    egui::Event::PointerMoved(outside),
                    egui::Event::PointerButton {
                        pos: outside,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |ui| {
                sp_modal_dialog_shell(ui, screen, card, 1.0, 1.0);
            },
        );
        textures.finish(&mut out_down);
        let mut dismissed = false;
        let mut out_up = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(1.05),
                events: vec![egui::Event::PointerButton {
                    pos: outside,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
            |ui| {
                dismissed = sp_modal_dialog_shell(ui, screen, card, 1.0, 1.0).dismissed_outside;
            },
        );
        textures.finish(&mut out_up);
        assert!(dismissed, "outside click must set dismissed_outside");

        // NaN / Rect::ZERO inputs guard cleanly without painting.
        let mut nan_chrome = None;
        let mut zero_chrome = None;
        let mut out_nan = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(2.0),
                ..Default::default()
            },
            |ui| {
                nan_chrome = Some(sp_modal_dialog_shell(
                    ui,
                    Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(400.0, 400.0)),
                    card,
                    f32::NAN,
                    f32::NAN,
                ));
                zero_chrome = Some(sp_modal_dialog_shell(ui, screen, Rect::ZERO, 1.0, 1.0));
            },
        );
        textures.finish(&mut out_nan);
        assert!(out_nan.shapes.is_empty(), "NaN/ZERO modal shell must emit zero shapes");
        let nan_chrome = nan_chrome.expect("nan chrome");
        assert!(!nan_chrome.dismissed_outside);
        assert_eq!(nan_chrome.content_rect.size(), Vec2::ZERO);
        let zero_chrome = zero_chrome.expect("zero chrome");
        assert!(!zero_chrome.dismissed_outside);
        assert_eq!(zero_chrome.content_rect.size(), Vec2::ZERO);
    }

    #[test]
    fn w53_sp_dropdown_overlay_scales_text_and_wraps_long_options_without_clip() {
        use super::super::super::focus::Dir;
        use super::super::settings_paint::{publish_native_text_scale, text_scale_factor};

        fn collect_clipped_texts(
            shape: &egui::Shape,
            clip: Rect,
            out: &mut Vec<(Rect, Pos2, Arc<Galley>)>,
        ) {
            match shape {
                egui::Shape::Vec(children) => {
                    for child in children {
                        collect_clipped_texts(child, clip, out);
                    }
                }
                egui::Shape::Text(t) => out.push((clip, t.pos, Arc::clone(&t.galley))),
                _ => {}
            }
        }

        let card_and_sep = |shapes: &[egui::epaint::ClippedShape]| -> (Rect, f32) {
            let flat = flatten_clipped_shapes(shapes);
            let card = flat
                .iter()
                .find_map(|s| match s {
                    egui::Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_6 => Some(r.rect),
                    _ => None,
                })
                .expect("painted dropdown card");
            let sep_y = flat
                .iter()
                .find_map(|s| match s {
                    egui::Shape::LineSegment { points, stroke }
                        if stroke.color == SpPalette::FIELD_SEPARATOR =>
                    {
                        Some(points[0].y)
                    }
                    _ => None,
                })
                .expect("painted title separator");
            (card, sep_y)
        };

        // 1. 100% text scale with single-line options preserves exact baseline geometry (zero drift).
        {
            let mut picker = W07Picker::new(true);
            ui::install_fonts(&picker.ctx);
            publish_native_text_scale(&picker.ctx, 100);
            let standard = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
            let short_opts = [
                "Always keep updated",
                "Only update on launch",
                "High Priority",
            ];
            for (owner_id, scale) in [(1_u8, 1.0_f32), (2_u8, 1.42_f32)] {
                picker.screen = standard;
                let (outcome, state) = picker.frame(
                    owner_id,
                    "Automatic Updates",
                    &short_opts,
                    1,
                    scale,
                    Default::default(),
                );
                assert_eq!(outcome, SpDropdownOutcome::Open);
                assert_all_shapes_finite(&picker.shapes);
                let rest = state.owned_rest.as_ref().expect("owned rest geometry");
                let expected_row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, scale);
                let expected_header_h = 48.0 * scale;
                let expected_pad_y = 8.0 * scale;
                assert_eq!(rest.text_pct, 100);
                assert_eq!(rest.row_offsets.len(), short_opts.len() + 1);
                for idx in 0..short_opts.len() {
                    let h = rest.row_offsets[idx + 1] - rest.row_offsets[idx];
                    assert!(
                        (h - expected_row_h).abs() < 0.01,
                        "100% single-line row {idx} drifted: got {h}, expected {expected_row_h}"
                    );
                }
                let expected_list_h = expected_row_h * short_opts.len() as f32;
                let expected_card_h = expected_header_h + expected_pad_y * 2.0 + expected_list_h;
                let (card, sep_y) = card_and_sep(&picker.shapes);
                assert!((card.height() - expected_card_h).abs() < 0.02);
                assert!((rest.list.height() - expected_list_h).abs() < 0.02);
                assert!((sep_y - card.top() - expected_header_h).abs() < 0.02);
                assert!((rest.list.top() - sep_y - expected_pad_y).abs() < 0.02);

                let mut texts = Vec::new();
                for clipped in &picker.shapes {
                    collect_clipped_texts(&clipped.shape, clipped.clip_rect, &mut texts);
                }
                let (_, _, title_galley) = texts
                    .iter()
                    .find(|(_, _, g)| g.job.text == "Automatic Updates")
                    .expect("painted title");
                assert!(
                    (title_galley.job.sections[0].format.font_id.size
                        - SpTypography::PAGE_TITLE * scale)
                        .abs()
                        < 0.01
                );
                for opt in short_opts {
                    let (_, _, opt_galley) = texts
                        .iter()
                        .find(|(_, _, g)| g.job.text == opt)
                        .expect("painted short option");
                    assert_eq!(opt_galley.rows.len(), 1);
                    assert!(
                        (opt_galley.job.sections[0].format.font_id.size
                            - SpTypography::FIELD_LABEL * scale)
                            .abs()
                            < 0.01
                    );
                }
            }
        }

        // 2. zh-CN / de-DE / ru long options across 100%/125%/150% and 1280x720 + 320x240 viewports.
        let locales: [(&str, &str, [&str; 4]); 3] = [
            (
                "zh-CN",
                "输出音频配置文件选择",
                [
                    "标准模式",
                    "合成高清多声道数字音频输出配置文件（外部 USB-C 扩展坞直通无损环绕声高级路由通道 A）",
                    "合成高清多声道数字音频输出配置文件（外部 USB-C 扩展坞直通无损环绕声高级路由通道 B）",
                    "紧凑默认",
                ],
            ),
            (
                "de-DE",
                "Audioausgabekonfiguration",
                [
                    "Standard",
                    "Synthetisches Mehrkanal-Digitalaudioprofil für externe USB-C-Dockingstation (Ausgang A)",
                    "Synthetisches Mehrkanal-Digitalaudioprofil für externe USB-C-Dockingstation (Ausgang B)",
                    "Kompakt",
                ],
            ),
            (
                "ru",
                "Профиль вывода звука",
                [
                    "Обычный",
                    "Синтетический многоканальный цифровой аудиопрофиль внешней док-станции USB-C (Канал A)",
                    "Синтетический многоканальный цифровой аудиопрофиль внешней док-станции USB-C (Канал B)",
                    "Компактный",
                ],
            ),
        ];

        let viewports = [
            ("standard-1280x720", Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))),
            ("narrow-320x240", Rect::from_min_size(Pos2::ZERO, vec2(320.0, 240.0))),
        ];

        // Reuse one Context + FrameTextures across the entire matrix.
        let mut picker = W07Picker::new(true);
        ui::install_fonts(&picker.ctx);
        let mut owner_seq: u8 = 10;

        for (locale, title, options) in locales {
            for (vp_name, viewport) in viewports {
                let mut baseline_title_size = 0.0_f32;
                let mut baseline_option_size = 0.0_f32;
                for text_pct in [100_u8, 125, 150] {
                    owner_seq = owner_seq.wrapping_add(1);
                    let owner = owner_seq;
                    let factor = text_scale_factor(text_pct);
                    picker.screen = viewport;
                    publish_native_text_scale(&picker.ctx, text_pct);

                    // Open focused on long wrapped option #1.
                    let (open_outcome, state) =
                        picker.frame(owner, title, &options, 1, 1.0, Default::default());
                    assert_eq!(open_outcome, SpDropdownOutcome::Open);
                    assert_all_shapes_finite(&picker.shapes);

                    let rest = state.owned_rest.as_ref().expect("owned rest geometry");
                    assert_eq!(rest.text_pct, text_pct);
                    assert_eq!(rest.row_offsets.len(), options.len() + 1);
                    let geom = SpDropdownGeometry {
                        list: rest.list,
                        clip: rest.list.intersect(rest.viewport),
                        row_offsets: &rest.row_offsets,
                        scroll: state.scroll,
                    };

                    let base_row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, 1.0);
                    for idx in 0..options.len() {
                        let h = rest.row_offsets[idx + 1] - rest.row_offsets[idx];
                        assert!(
                            h + 0.01 >= paint::MIN_HIT_TARGET_PX,
                            "{locale} {vp_name} {text_pct}% row {idx} height {h} < MIN_HIT_TARGET_PX"
                        );
                        assert!(
                            h <= rest.list.height() + 0.01,
                            "{locale} {vp_name} {text_pct}% row {idx} height {h} > list height {}",
                            rest.list.height()
                        );
                    }
                    let row1_h = rest.row_offsets[2] - rest.row_offsets[1];
                    let row2_h = rest.row_offsets[3] - rest.row_offsets[2];
                    assert!(
                        row1_h > base_row_h + 0.5 && row2_h > base_row_h + 0.5,
                        "{locale} {vp_name} {text_pct}% long rows must expand: row1={row1_h}, row2={row2_h}, base={base_row_h}"
                    );

                    // Verify card, scaled header reserve, title font enlargement, and zero vertical clip.
                    let (card, sep_y) = card_and_sep(&picker.shapes);
                    let header_h = sep_y - card.top();
                    assert!(
                        header_h + 0.5 >= 48.0 * factor,
                        "{locale} {vp_name} {text_pct}% header_h {header_h} too small for factor {factor}"
                    );
                    assert!(
                        rest.list.top() >= sep_y - 0.01,
                        "{locale} {vp_name} {text_pct}% list overlaps header"
                    );

                    let mut texts = Vec::new();
                    for clipped in &picker.shapes {
                        collect_clipped_texts(&clipped.shape, clipped.clip_rect, &mut texts);
                    }
                    let (title_clip, title_pos, title_galley) = texts
                        .iter()
                        .find(|(_, _, g)| g.job.text == title)
                        .expect("painted title");
                    let title_font_sz = title_galley.job.sections[0].format.font_id.size;
                    assert!(
                        (title_font_sz - SpTypography::PAGE_TITLE * factor).abs() < 0.05,
                        "{locale} {vp_name} {text_pct}% title font {title_font_sz} != expected {}",
                        SpTypography::PAGE_TITLE * factor
                    );
                    let title_rect = Rect::from_min_size(*title_pos, title_galley.size());
                    assert!(
                        title_rect.top() >= card.top() - 0.5
                            && title_rect.bottom() <= sep_y + 0.5
                            && title_clip.top() <= title_rect.top() + 0.5
                            && title_clip.bottom() >= title_rect.bottom() - 0.5,
                        "{locale} {vp_name} {text_pct}% title clipped: rect={title_rect:?}, header=[{}, {sep_y}], clip={title_clip:?}",
                        card.top()
                    );

                    // Verify wrapped option #1 enlarges, wraps onto >=2 lines, fits inside its row and clip.
                    let (opt1_clip, opt1_pos, opt1_galley) = texts
                        .iter()
                        .find(|(_, _, g)| g.job.text == options[1])
                        .expect("painted wrapped option #1");
                    let opt_font_sz = opt1_galley.job.sections[0].format.font_id.size;
                    assert!(
                        (opt_font_sz - SpTypography::FIELD_LABEL * factor).abs() < 0.05,
                        "{locale} {vp_name} {text_pct}% option font {opt_font_sz} != expected {}",
                        SpTypography::FIELD_LABEL * factor
                    );
                    assert!(
                        opt1_galley.rows.len() >= 2,
                        "{locale} {vp_name} {text_pct}% long option must wrap onto >=2 lines"
                    );
                    let opt1_rect = Rect::from_min_size(*opt1_pos, opt1_galley.size());
                    assert!(
                        opt1_clip.top() <= opt1_rect.top() + 0.5
                            && opt1_clip.bottom() >= opt1_rect.bottom() - 0.5,
                        "{locale} {vp_name} {text_pct}% wrapped option #1 vertically clipped: rect={opt1_rect:?}, clip={opt1_clip:?}"
                    );
                    if text_pct == 100 {
                        baseline_title_size = title_font_sz;
                        baseline_option_size = opt_font_sz;
                    } else {
                        assert!(
                            title_font_sz > baseline_title_size * (factor - 0.02),
                            "{locale} {vp_name} {text_pct}% title font must enlarge"
                        );
                        assert!(
                            opt_font_sz > baseline_option_size * (factor - 0.02),
                            "{locale} {vp_name} {text_pct}% option font must enlarge"
                        );
                    }

                    // Verify all visible rows have no text overflow and zero adjacent overlap.
                    let mut painted_rows: Vec<(usize, Rect, Rect)> = Vec::new();
                    for (idx, opt) in options.iter().enumerate() {
                        if let Some((_, pos, galley)) =
                            texts.iter().find(|(_, _, g)| g.job.text == *opt)
                        {
                            let row_rect = geom.row(idx);
                            let text_rect = Rect::from_min_size(*pos, galley.size());
                            assert!(
                                text_rect.top() >= row_rect.top() - 0.5
                                    && text_rect.bottom() <= row_rect.bottom() + 0.5,
                                "{locale} {vp_name} {text_pct}% row {idx} text {text_rect:?} overflows row {row_rect:?}"
                            );
                            painted_rows.push((idx, row_rect, text_rect));
                        }
                    }
                    if vp_name == "standard-1280x720" {
                        assert_eq!(painted_rows.len(), options.len());
                    }
                    for pair in painted_rows.windows(2) {
                        let (i_a, row_a, text_a) = pair[0];
                        let (i_b, row_b, text_b) = pair[1];
                        assert!(
                            row_a.bottom() <= row_b.top() + 0.01,
                            "{locale} {vp_name} {text_pct}% rows {i_a}/{i_b} overlap: {row_a:?} vs {row_b:?}"
                        );
                        assert!(
                            text_a.bottom() <= text_b.top() + 0.01,
                            "{locale} {vp_name} {text_pct}% text {i_a}/{i_b} overlap: {text_a:?} vs {text_b:?}"
                        );
                    }

                    // Painted focus pill, registered hit, and pointer hit align 1:1 with cumulative geometry.
                    let row1_rect = geom.row(1);
                    assert!(
                        geom.selectable(1),
                        "{locale} {vp_name} {text_pct}% focused wrapped row must be selectable"
                    );
                    let hit1 = picker.focused_hit();
                    let pill1 = picker.focus_pill(1.0);
                    assert!((hit1.top() - row1_rect.top()).abs() < 0.01);
                    assert!((hit1.bottom() - row1_rect.bottom()).abs() < 0.01);
                    assert!((pill1.top() - row1_rect.top()).abs() < 0.01);
                    assert!((pill1.bottom() - row1_rect.bottom()).abs() < 0.01);

                    // Click on the lower wrapped band of row 1 (past the legacy 48px single-row edge)
                    // must select row 1 (not row 2) and restore focus to return_to.
                    let lower_line_pt = pos2(row1_rect.center().x, row1_rect.bottom() - 1.5);
                    assert!(
                        lower_line_pt.y > row1_rect.top() + base_row_h,
                        "{locale} {vp_name} {text_pct}% lower tap {lower_line_pt:?} must lie past legacy 48px edge of {row1_rect:?}"
                    );
                    assert!(geom.hits(1, lower_line_pt) && !geom.hits(2, lower_line_pt));
                    assert_eq!(
                        picker
                            .frame(owner, title, &options, 1, 1.0, w19_pointer(lower_line_pt, true, 0.02))
                            .0,
                        SpDropdownOutcome::Open
                    );
                    assert_eq!(
                        picker
                            .frame(owner, title, &options, 1, 1.0, w19_pointer(lower_line_pt, false, 0.02))
                            .0,
                        SpDropdownOutcome::Selected(1),
                        "{locale} {vp_name} {text_pct}% lower-line pointer click must select wrapped row 1"
                    );
                    assert_eq!(
                        picker.focus.current,
                        Some(picker.return_to),
                        "{locale} {vp_name} {text_pct}% Select must restore return_to"
                    );

                    // Reopen, navigate down to wrapped option #2, verify reveal + Cancel restores return_to.
                    owner_seq = owner_seq.wrapping_add(1);
                    let cancel_owner = owner_seq;
                    assert_eq!(
                        picker
                            .frame(cancel_owner, title, &options, 1, 1.0, Default::default())
                            .0,
                        SpDropdownOutcome::Open
                    );
                    let (moved_out, moved_state) = picker.frame(
                        cancel_owner,
                        title,
                        &options,
                        1,
                        1.0,
                        W07PickerInput {
                            dir: Some(Dir::Down),
                            ..Default::default()
                        },
                    );
                    assert_eq!(moved_out, SpDropdownOutcome::Open);
                    let moved_rest = moved_state.owned_rest.as_ref().expect("moved rest geometry");
                    let moved_geom = SpDropdownGeometry {
                        list: moved_rest.list,
                        clip: moved_rest.list.intersect(moved_rest.viewport),
                        row_offsets: &moved_rest.row_offsets,
                        scroll: moved_state.scroll,
                    };
                    assert!(
                        moved_geom.selectable(2),
                        "{locale} {vp_name} {text_pct}% navigating down must reveal wrapped row 2"
                    );
                    let pill2 = picker.focus_pill(1.0);
                    assert!(
                        moved_geom.clip.expand(0.05).contains_rect(pill2),
                        "{locale} {vp_name} {text_pct}% revealed row 2 focus pill must sit inside clip"
                    );
                    assert_eq!(
                        picker
                            .frame(
                                cancel_owner,
                                title,
                                &options,
                                1,
                                1.0,
                                W07PickerInput {
                                    back: true,
                                    ..Default::default()
                                },
                            )
                            .0,
                        SpDropdownOutcome::Cancelled,
                        "{locale} {vp_name} {text_pct}% Back must cancel"
                    );
                    assert_eq!(
                        picker.focus.current,
                        Some(picker.return_to),
                        "{locale} {vp_name} {text_pct}% Cancel must restore return_to"
                    );
                }
            }
        }

        // 3. Live 100% -> 150% text-scale transition on an open owned dropdown triggers refit,
        //    retires an old pointer press, keeps the focused wrapped row revealed, and restores return_to.
        {
            let owner = 99_u8;
            let (_, title, options) = locales[0];
            picker.screen = viewports[1].1;
            publish_native_text_scale(&picker.ctx, 100);
            let (_, opened) = picker.frame(owner, title, &options, 2, 1.0, Default::default());
            let old_pt = picker.focused_hit().center();
            assert_eq!(
                picker
                    .frame(owner, title, &options, 2, 1.0, w19_pointer(old_pt, true, 0.02))
                    .0,
                SpDropdownOutcome::Open
            );
            publish_native_text_scale(&picker.ctx, 150);
            let (refit_out, refit_state) = picker.frame(
                owner,
                title,
                &options,
                2,
                1.0,
                W07PickerInput {
                    confirm: true,
                    events: vec![w07_pointer_button(old_pt, false)],
                    elapsed: Some(0.02),
                    ..Default::default()
                },
            );
            assert_eq!(
                refit_out,
                SpDropdownOutcome::Open,
                "text-scale refit cannot commit stale press or A"
            );
            assert_eq!(refit_state.generation, opened.generation);
            assert!(refit_state.pointer.is_none());
            let rest = refit_state.owned_rest.as_ref().expect("refit rest geometry");
            assert_eq!(rest.text_pct, 150);
            let geom = SpDropdownGeometry {
                list: rest.list,
                clip: rest.list.intersect(rest.viewport),
                row_offsets: &rest.row_offsets,
                scroll: refit_state.scroll,
            };
            assert!(
                geom.selectable(2),
                "focused wrapped row must remain revealed after 100% -> 150% refit"
            );
            assert_eq!(
                picker
                    .frame(
                        owner,
                        title,
                        &options,
                        2,
                        1.0,
                        W07PickerInput {
                            confirm: true,
                            ..Default::default()
                        },
                    )
                    .0,
                SpDropdownOutcome::Selected(2)
            );
            assert_eq!(picker.focus.current, Some(picker.return_to));
        }
    }
}
