//! Custom `egui::Painter` SteamOS Game Mode widget primitives (`sp.css` empirical 1:1 spec).
//!
//! M1+M2-active primitives (every item has a verified live caller):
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

use std::sync::Arc;

use egui::epaint::Shadow;
use egui::text::{LayoutJob, TextFormat};
use egui::{
    Align2, Color32, CornerRadius, Galley, Id, Painter, Pos2, Rect, Sense, Stroke, StrokeKind, Ui,
    Vec2, pos2, vec2,
};
use ui::widgets as w;

use super::super::focus::{Focus, Hit, Place};
use super::super::input::Press;
use super::super::paint::{self, GlyphFamily};
use super::super::steam_skin::{SpMetrics, SpPalette, SpTypography};
use super::super::ui_motion::{self, SteamFocusRingSample};
use super::glyphs::{self, GlyphStyle, SteamGlyph};

#[inline]
fn is_high_contrast_ctx(ctx: &egui::Context) -> bool {
    ctx.data(|d| {
        d.get_temp::<bool>(egui::Id::unique("aurora_decky_live_high_contrast"))
            .unwrap_or(false)
    })
}

/// Clamp scale safely into `0.5..=4.0` (fallback `1.0` for NaN/Inf/<=0).
#[inline]
pub(crate) fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 4.0)
    } else {
        1.0
    }
}

/// True iff `rect` has strictly positive, finite coordinates.
#[inline]
pub(crate) fn rect_is_finite(rect: Rect) -> bool {
    rect.min.x.is_finite()
        && rect.min.y.is_finite()
        && rect.max.x.is_finite()
        && rect.max.y.is_finite()
        && rect.width().is_finite()
        && rect.height().is_finite()
        && rect.width() > 0.0
        && rect.height() > 0.0
}

/// Convert a logical radius `r` to a clamped `CornerRadius::same(u8)`.
#[inline]
pub(crate) fn corner_radius(r: f32) -> CornerRadius {
    let v = if r.is_finite() {
        r.clamp(0.0, 255.0).round() as u8
    } else {
        0
    };
    CornerRadius::same(v)
}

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
    if !rect_is_finite(rect) {
        return;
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
        p.rect_filled(geom.track, track_cr, unfilled_color);
        if geom.active_fill.width() > 0.5 {
            p.rect_filled(geom.active_fill, track_cr, SpPalette::BLUE_8);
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
        if focused {
            let halo_w = SpMetrics::SLIDER_FOCUS_HALO_PX * s;
            let halo_color = if on_light_bg {
                SpPalette::BLUE_8.gamma_multiply(if high_contrast { 0.65 } else { 0.35 })
            } else if high_contrast {
                SpPalette::HIGH_EMPHASIS.gamma_multiply(0.45)
            } else {
                SpPalette::SURFACE_TRANSLUCENT_15
            };
            p.circle_stroke(
                geom.handle_center,
                geom.handle_radius + halo_w * 0.5,
                Stroke::new(halo_w, halo_color),
            );
        }

        p.circle_filled(geom.handle_center, geom.handle_radius, SpPalette::FOCUS_BG);
        let rim_color = if high_contrast && focused {
            SpPalette::FOCUS_INK
        } else {
            SpPalette::SHADOW_SUBTLE
        };
        p.circle_stroke(
            geom.handle_center,
            geom.handle_radius,
            Stroke::new((1.0 * s).max(1.0), rim_color),
        );
    }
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
///   interpolated along `16px * s` travel by `anim_t.clamp(0.0, 1.0)` (or snapped immediately under reduced motion).
pub(crate) fn sp_toggle(
    p: &Painter,
    rect: Rect,
    enabled: bool,
    focused: bool,
    anim_t: f32,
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

    let reduced_motion = paint::is_reduced_motion_ctx(p.ctx());
    let high_contrast = is_high_contrast_ctx(p.ctx());
    let t = if reduced_motion {
        if enabled { 1.0 } else { 0.0 }
    } else if anim_t.is_finite() {
        anim_t.clamp(0.0, 1.0)
    } else if enabled {
        1.0
    } else {
        0.0
    };

    let cr = corner_radius(track.height() * 0.5);
    let track_fill = if enabled {
        SpPalette::BLUE_8
    } else if focused {
        SpPalette::GREYNEUTRAL_6
    } else {
        SpPalette::SURFACE_TRANSLUCENT_15
    };
    p.rect_filled(track, cr, track_fill);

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
        p.circle_filled(thumb_center, thumb_r, SpPalette::FOCUS_BG);
        let rim = if high_contrast && focused {
            SpPalette::FOCUS_INK
        } else {
            SpPalette::SHADOW_SUBTLE
        };
        p.circle_stroke(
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

/// Paint a horizontal center-peaked gradient hairline mesh (`transparent -> peak_color -> transparent`)
/// spanning `rect` (`1px`–`2px` tall).
pub(crate) fn sp_gradient_divider(p: &Painter, rect: Rect, peak_color: Color32) {
    if !rect_is_finite(rect) || peak_color.a() == 0 {
        return;
    }
    let mut mesh = egui::Mesh::default();
    mesh.vertices.reserve(6);
    mesh.indices.reserve(12);
    let edge = Color32::TRANSPARENT;
    let cx = rect.center().x;
    mesh.colored_vertex(pos2(rect.left(), rect.top()), edge);
    mesh.colored_vertex(pos2(cx, rect.top()), peak_color);
    mesh.colored_vertex(pos2(rect.right(), rect.top()), edge);
    mesh.colored_vertex(pos2(rect.left(), rect.bottom()), edge);
    mesh.colored_vertex(pos2(cx, rect.bottom()), peak_color);
    mesh.colored_vertex(pos2(rect.right(), rect.bottom()), edge);
    mesh.add_triangle(0, 1, 4);
    mesh.add_triangle(0, 4, 3);
    mesh.add_triangle(1, 2, 5);
    mesh.add_triangle(1, 5, 4);
    p.add(mesh);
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
    if !rect_is_finite(rect) {
        return sanitize_rect(rect);
    }
    let s = sanitize_scale(scale);
    let reduced_motion = paint::is_reduced_motion_ctx(ui.ctx());
    let shown = sp_capsule_card_rect(rect, hit.glow, reduced_motion);
    let cr = corner_radius(SpMetrics::RADIUS_SM * s);
    let p = ui.painter();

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

    // 2. Elevation drop shadow (`rgba(0, 0, 0, 0.60)` focused, subtle idle).
    let elev_t = if reduced_motion {
        if hit.focused { 1.0 } else { 0.0 }
    } else if hit.glow.is_finite() {
        hit.glow.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let shadow_alpha = (72.0 + 81.0 * elev_t).round().clamp(0.0, 255.0) as u8;
    let drop = Shadow {
        offset: [0, ((4.0 + 6.0 * elev_t) * s).clamp(0.0, 127.0) as i8],
        blur: ((14.0 + 18.0 * elev_t) * s).clamp(1.0, 255.0) as u8,
        spread: 0,
        color: Color32::from_rgba_unmultiplied(0, 0, 0, shadow_alpha),
    };
    p.add(drop.as_shape(shown, cr));

    // 3. Capsule artwork or clean `#23262e -> #141a21` gradient placeholder (ZERO overlaid text).
    let loaded = !urls.is_empty() && w::paint_cover_first(ui, shown, urls, cr);
    if !loaded {
        p.rect_filled(shown, cr, SpPalette::GREYNEUTRAL_6);
        w::gradient(p, shown, SpPalette::GREYNEUTRAL_6, SpPalette::GREYNEUTRAL_3, false);
    }

    // 4. Subtle `1px` dark inner keyline (`rgba(6, 10, 14, 0.45)`) for bright-art edge definition.
    p.rect_stroke(
        shown,
        cr,
        Stroke::new(
            (1.0 * s).max(1.0),
            Color32::from_rgba_unmultiplied(6, 10, 14, 115),
        ),
        StrokeKind::Inside,
    );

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

/// Descriptor for a single tab inside [`sp_tab_bar`] (`mod 62645 .Tab`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SpTabItem<'a> {
    pub id: Id,
    pub label: &'a str,
    /// Optional numeric count shown inline beside label (`.TabCount`, e.g. online friends).
    pub count: Option<usize>,
    /// Optional subtle `#1a9fff` unread indicator dot (e.g. What's New unread).
    pub unread_dot: bool,
}

fn layout_tab_label(p: &Painter, text: &str, s: f32, color: Color32) -> Option<Arc<Galley>> {
    if text.is_empty() {
        return None;
    }
    let upper = text.to_uppercase();
    let mut job = LayoutJob::default();
    job.append(
        &upper,
        0.0,
        TextFormat {
            font_id: w::font_bold(SpTypography::TAB_LABEL * s),
            extra_letter_spacing: 0.5 * s,
            color,
            ..Default::default()
        },
    );
    Some(p.layout_job(job))
}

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
    if !rect_is_finite(rect) || tabs.is_empty() {
        return None;
    }
    let s = sanitize_scale(scale);
    let p = ui.painter();
    let high_contrast = is_high_contrast_ctx(ui.ctx());
    let cr = corner_radius(SpMetrics::RADIUS_SM * s);

    let lb_glyph = SteamGlyph::from_press(Press::Lb, family);
    let rb_glyph = SteamGlyph::from_press(Press::Rb, family);
    let glyph_h = (22.0 * s).min(rect.height() * 0.72).max(14.0 * s);
    let lb_w = glyphs::measure_glyph(p, lb_glyph, family, glyph_h, s);
    let rb_w = glyphs::measure_glyph(p, rb_glyph, family, glyph_h, s);
    let flank_gap = 12.0 * s;
    let tab_gap = 8.0 * s;
    let pad_x = 16.0 * s;
    let item_inner_gap = 6.0 * s;
    let dot_d = 5.0 * s;
    let count_font = w::font_bold((11.0 * s).max(8.0));

    struct MeasuredTab {
        label_w: f32,
        count_text: Option<String>,
        count_w: f32,
        content_w: f32,
        pill_w: f32,
    }

    let mut measured = Vec::with_capacity(tabs.len());
    for tab in tabs {
        let label_w = layout_tab_label(p, tab.label, s, SpPalette::HIGH_EMPHASIS)
            .map_or(0.0, |g| g.size().x);
        let count_text = tab.count.map(|n| n.to_string());
        let count_w = count_text
            .as_deref()
            .map_or(0.0, |txt| paint::text_width(p, txt, count_font.clone()));
        let mut content_w = label_w;
        if count_w > 0.0 {
            if content_w > 0.0 {
                content_w += item_inner_gap;
            }
            content_w += count_w;
        }
        if tab.unread_dot {
            if content_w > 0.0 {
                content_w += item_inner_gap;
            }
            content_w += dot_d;
        }
        let pill_w = (content_w + pad_x * 2.0).max(paint::MIN_HIT_TARGET_PX);
        measured.push(MeasuredTab {
            label_w,
            count_text,
            count_w,
            content_w,
            pill_w,
        });
    }

    let tabs_sum_w: f32 = measured.iter().map(|m| m.pill_w).sum();
    let tabs_gaps_w = tab_gap * (tabs.len().saturating_sub(1) as f32);
    let flanks_total_w = lb_w + flank_gap + flank_gap + rb_w;
    let avail_tabs_w = (rect.width() - flanks_total_w - tabs_gaps_w).max(0.0);
    let shrink = if tabs_sum_w > avail_tabs_w && tabs_sum_w > 0.0 && avail_tabs_w > 0.0 {
        avail_tabs_w / tabs_sum_w
    } else {
        1.0
    };
    let total_w = flanks_total_w + tabs_sum_w * shrink + tabs_gaps_w;
    let start_x = (rect.center().x - total_w * 0.5).max(rect.left());
    let cy = rect.center().y;

    let lb_rect = Rect::from_min_size(pos2(start_x, cy - glyph_h * 0.5), vec2(lb_w, glyph_h));
    glyphs::paint_glyph(p, lb_rect, lb_glyph, family, GlyphStyle::TabFlank, s);

    let visual_h = (32.0 * s).min(rect.height()).max(26.0 * s);
    let hit_h = visual_h.max(paint::MIN_HIT_TARGET_PX);
    let mut x = lb_rect.right() + flank_gap;
    let mut activated = None;

    for (idx, (tab, m)) in tabs.iter().zip(measured.iter()).enumerate() {
        let pill_w = (m.pill_w * shrink).max(1.0);
        let hit_w = pill_w.max(paint::MIN_HIT_TARGET_PX);
        let pill_rect = Rect::from_min_size(pos2(x, cy - visual_h * 0.5), vec2(pill_w, visual_h));
        let hit_rect = Rect::from_center_size(pill_rect.center(), vec2(hit_w, hit_h));

        let hit = focus.item(ui, tab.id, hit_rect, clip, Place::Page);
        let focused = hit.focused;
        let glow = hit.glow;
        if hit.activated {
            activated = Some(idx);
        }
        if let Some(resp) = hit.response {
            resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        }

        let selected = idx == active_idx;
        if focused {
            focus.hide_ring();
            let drop = Shadow {
                offset: [0, (2.0 * s).clamp(0.0, 127.0) as i8],
                blur: (10.0 * s).clamp(1.0, 255.0) as u8,
                spread: 0,
                color: SpPalette::SHADOW_SUBTLE,
            };
            p.add(drop.as_shape(pill_rect, cr));
            p.rect_filled(pill_rect, cr, SpPalette::FOCUS_BG);
            if high_contrast {
                p.rect_stroke(
                    pill_rect.expand(1.0 * s),
                    cr,
                    Stroke::new((2.0 * s).max(1.5), SpPalette::BLUE_8),
                    StrokeKind::Outside,
                );
            }
        } else if selected {
            p.rect_filled(pill_rect, cr, SpPalette::SURFACE_TRANSLUCENT_15);
        } else if glow.is_finite() && glow > 0.01 {
            p.rect_filled(
                pill_rect,
                cr,
                SpPalette::SURFACE_TRANSLUCENT_15.gamma_multiply(glow.clamp(0.0, 1.0) * 0.5),
            );
        }

        let label_color = if focused {
            SpPalette::FOCUS_INK
        } else if selected {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::GREYNEUTRAL_11
        };
        let count_color = if focused {
            SpPalette::FOCUS_INK.gamma_multiply(0.75)
        } else {
            SpPalette::LABEL_SUBTEXT
        };

        let tab_p = p.with_clip_rect(pill_rect.intersect(p.clip_rect()));
        let mut cx = pill_rect.center().x - m.content_w * 0.5;
        if let Some(galley) = layout_tab_label(p, tab.label, s, label_color) {
            let g_pos = Align2::LEFT_CENTER
                .anchor_size(pos2(cx, cy), galley.size())
                .min;
            tab_p.galley(g_pos, galley, label_color);
            cx += m.label_w;
        }
        if let Some(count_str) = &m.count_text {
            if m.label_w > 0.0 {
                cx += item_inner_gap;
            }
            let galley = p.layout_no_wrap(count_str.clone(), count_font.clone(), count_color);
            let g_pos = Align2::LEFT_CENTER
                .anchor_size(pos2(cx, cy), galley.size())
                .min;
            tab_p.galley(g_pos, galley, count_color);
            cx += m.count_w;
        }
        if tab.unread_dot {
            if m.label_w > 0.0 || m.count_w > 0.0 {
                cx += item_inner_gap;
            }
            tab_p.circle_filled(pos2(cx + dot_d * 0.5, cy), dot_d * 0.5, SpPalette::BLUE_8);
        }

        x = pill_rect.right() + if idx + 1 < tabs.len() { tab_gap } else { flank_gap };
    }

    let rb_rect = Rect::from_min_size(pos2(x, cy - glyph_h * 0.5), vec2(rb_w, glyph_h));
    glyphs::paint_glyph(p, rb_rect, rb_glyph, family, GlyphStyle::TabFlank, s);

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
    if e > 0.001 {
        let scrim_a = (f32::from(SpPalette::BAR_TRANSLUCENT_BG.a()) * e)
            .round()
            .clamp(0.0, 255.0) as u8;
        if scrim_a > 0 {
            p.rect_filled(
                bounds,
                CornerRadius::ZERO,
                Color32::from_rgba_unmultiplied(
                    SpPalette::BAR_TRANSLUCENT_BG.r(),
                    SpPalette::BAR_TRANSLUCENT_BG.g(),
                    SpPalette::BAR_TRANSLUCENT_BG.b(),
                    scrim_a,
                ),
            );
        }
    }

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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn toggle_geometry_matches_re_38x22_and_animates_16px() {
        let container = Rect::from_min_size(pos2(10.0, 20.0), vec2(300.0, 48.0));
        let track = toggle_track_rect(container, 1.0);
        assert!((track.width() - SpMetrics::TOGGLE_WIDTH).abs() < 1e-4);
        assert!((track.height() - SpMetrics::TOGGLE_HEIGHT).abs() < 1e-4);
        assert!((track.right() - container.right()).abs() < 1e-4);
        assert!((track.center().y - container.center().y).abs() < 1e-4);

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));

        // OFF idle (`anim_t = 0.0`): translucent track + thumb at left edge.
        let mut out_off = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            sp_toggle(ui.painter(), track, false, false, 0.0, 1.0);
        });
        out_off.textures_delta.clear();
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
        out_off_focus.textures_delta.clear();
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
        out_on.textures_delta.clear();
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

        // Reduced motion snaps mid-flight `anim_t = 0.35` straight to ON (`1.0`) endpoint.
        paint::set_reduced_motion_ctx(&ctx, true);
        let mut out_rm = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            sp_toggle(ui.painter(), track, true, false, 0.35, 1.0);
        });
        out_rm.textures_delta.clear();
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
        out_nan.textures_delta.clear();
        assert!(out_nan.shapes.is_empty());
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
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));

        // Dark background, focused with 5 notches.
        let mut out_dark = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_sp_slider_track(ui.painter(), thin_rect, 0.5, Some(5), true, false, 1.0);
        });
        out_dark.textures_delta.clear();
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
        out_light.textures_delta.clear();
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
        out_nan.textures_delta.clear();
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
        out.textures_delta.clear();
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
        out_rm.textures_delta.clear();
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
        out_hc.textures_delta.clear();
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
        out_nan.textures_delta.clear();
        assert!(out_nan.shapes.is_empty(), "non-finite inputs must emit zero shapes");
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
        out_idle.textures_delta.clear();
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
        out_focused.textures_delta.clear();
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
        out_rm.textures_delta.clear();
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
        out_nan.textures_delta.clear();
        assert!(out_nan.shapes.is_empty());
    }

    #[test]
    fn tab_bar_flanks_lb_rb_and_activates_clicked_tab() {
        let ctx = egui::Context::default();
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
            out.textures_delta.clear();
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
            out_ring.textures_delta.clear();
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
        out_pad.textures_delta.clear();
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
        out_down.textures_delta.clear();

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
        out_up.textures_delta.clear();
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
        out_bad.textures_delta.clear();
        assert!(out_bad.shapes.is_empty());
    }

    #[test]
    fn slide_drawer_and_scroll_fades_bounds_and_nan_guards() {
        let ctx = egui::Context::default();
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
            out.textures_delta.clear();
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
            out.textures_delta.clear();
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
        out_warm.textures_delta.clear();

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
        out_d1.textures_delta.clear();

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
        out_d2.textures_delta.clear();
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
        out_in1.textures_delta.clear();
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
        out_in2.textures_delta.clear();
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
            out_f.textures_delta.clear();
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
        out_nan.textures_delta.clear();
        assert!(out_nan.shapes.is_empty(), "NaN inputs must emit zero shapes");
    }
}
