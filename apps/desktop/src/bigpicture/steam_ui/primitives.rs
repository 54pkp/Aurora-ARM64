//! Custom `egui::Painter` SteamOS Game Mode widget primitives (`sp.css` empirical 1:1 spec).
//!
//! M1-active primitives only (every item has a verified live caller in M1):
//! - Geometry & sanitization helpers ([`sanitize_scale`], [`rect_is_finite`], [`corner_radius`])
//! - Verbatim `mod 52733` slim slider ([`SpSliderGeometry`], [`compute_sp_slider_geometry`],
//!   [`paint_sp_slider_track`]): `6px` track (`3px` radius) + `24x24px` white circular handle
//!   + `3px` focus halo + optional discrete notches
//! - Verbatim `mod 2053` compact pill toggle ([`toggle_track_rect`], [`sp_toggle`]):
//!   `38x22px` track, `22px` white circular thumb, `16px` travel (`0ms` snap under reduced motion)
//! - Verbatim `mod 18402` 4-stage `.FocusRing` ([`sp_focus_frame`])
//! - Horizontal center-peaked gradient hairline ([`sp_gradient_divider`])
//! - Temporary M1 legacy settings row background ([`paint_sp_legacy_row_bg`])

use egui::{Color32, CornerRadius, Painter, Pos2, Rect, Stroke, StrokeKind, Vec2, pos2, vec2};

use super::super::paint;
use super::super::steam_skin::{SpMetrics, SpPalette};
use super::super::ui_motion::SteamFocusRingSample;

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

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_all_shapes_finite(shapes: &[egui::epaint::ClippedShape]) {
        for clipped in shapes {
            match &clipped.shape {
                egui::Shape::Rect(r) => {
                    assert!(rect_is_finite(r.rect), "non-finite rect shape: {:?}", r.rect);
                    assert!(r.stroke.width.is_finite(), "non-finite rect stroke width");
                }
                egui::Shape::Circle(c) => {
                    assert!(
                        c.center.x.is_finite() && c.center.y.is_finite() && c.radius.is_finite() && c.radius >= 0.0,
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
}
