//! SteamOS / Steam Deck Game Mode (`sp.css` Contract B2) shared widget
//! painting primitives for QAM and Settings:
//! - [`paint_sp_slider_track`] (`6px` track, `3px` radius, `11x28px` focused vertical-line handle)
//! - [`paint_sp_toggle_pill`] & [`toggle_track_rect`] (`48x26px` pill switch)
//! - [`paint_sp_settings_row_bg`] (`ItemFocusAnim-darkGreySettings` row surface & white focus pill)

use egui::{Color32, CornerRadius, Pos2, Rect, Stroke, StrokeKind, Vec2, pos2, vec2};

use super::steam_skin::SpPalette;

// ---------- Pure geometry helpers ----------

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 4.0)
    } else {
        1.0
    }
}

fn sanitize_rect(rect: Rect) -> Rect {
    let min_x = if rect.min.x.is_finite() { rect.min.x } else { 0.0 };
    let min_y = if rect.min.y.is_finite() { rect.min.y } else { 0.0 };
    let max_x = if rect.max.x.is_finite() { rect.max.x.max(min_x) } else { min_x };
    let max_y = if rect.max.y.is_finite() { rect.max.y.max(min_y) } else { min_y };
    Rect::from_min_max(pos2(min_x, min_y), pos2(max_x, max_y))
}

fn safe_rect(min: Pos2, size: Vec2) -> Rect {
    let w = if size.x.is_finite() { size.x.max(0.0) } else { 0.0 };
    let h = if size.y.is_finite() { size.y.max(0.0) } else { 0.0 };
    let x = if min.x.is_finite() { min.x } else { 0.0 };
    let y = if min.y.is_finite() { min.y } else { 0.0 };
    Rect::from_min_size(pos2(x, y), vec2(w, h))
}

fn corner_radius(r: f32) -> CornerRadius {
    let v = if r.is_finite() { r.clamp(0.0, 255.0).round() as u8 } else { 0 };
    CornerRadius::same(v)
}

fn toggle_thumb_radius(track: Rect) -> f32 {
    let track = sanitize_rect(track);
    let h = track.height();
    let pad = (h * 0.12).max(1.5).min(h * 0.5);
    (h * 0.5 - pad).max(0.0)
}

fn toggle_thumb_center(track: Rect, on: bool) -> Pos2 {
    let track = sanitize_rect(track);
    let t = if on { 1.0 } else { 0.0 };
    let h = track.height();
    let pad = (h * 0.12).max(1.5).min(h * 0.5);
    let r = (h * 0.5 - pad).max(0.0);
    let left_x = (track.left() + pad + r).min(track.right());
    let right_x = (track.right() - pad - r).max(left_x);
    let x = left_x + (right_x - left_x) * t;
    pos2(x, track.center().y)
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

// ---------- Section 7: Verbatim `sp.css` Contract B2 Primitives ----------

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
        SP_SLIDER_FOCUSED_HANDLE_HEIGHT * s
    } else {
        handle_w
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

    let unfilled_color = if focused {
        Color32::from_rgba_unmultiplied(14, 20, 27, 72)
    } else {
        SpPalette::SLIDER_TRACK_UNFILLED
    };
    if geom.track.width() > 0.0 && geom.track.height() > 0.0 {
        painter.rect_filled(geom.track, track_cr, unfilled_color);
        if geom.active_fill.width() > 0.5 {
            painter.rect_filled(geom.active_fill, track_cr, SpPalette::BLUE_8);
        }
    }

    if geom.handle.width() > 0.0 && geom.handle.height() > 0.0 {
        if focused {
            let handle_cr = corner_radius(SP_SLIDER_TRACK_RADIUS * s);
            painter.rect_filled(geom.handle, handle_cr, SpPalette::BLUE_8);
            painter.rect_stroke(
                geom.handle,
                handle_cr,
                Stroke::new((1.0 * s).max(1.0), SpPalette::FOCUS_INK),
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
            Stroke::new((1.5 * s).max(1.0), SpPalette::BLUE_8),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sp_slider_track_geometry_and_painters_match_sp_css_and_guard_nan() {
        let rect = Rect::from_min_size(pos2(20.0, 40.0), vec2(260.0, 32.0));
        let focused = compute_sp_slider_track_geometry(rect, 0.5, true, 1.0);
        assert!((focused.track.height() - SP_SLIDER_TRACK_HEIGHT).abs() < 1e-4);
        assert!((focused.track_radius - SP_SLIDER_TRACK_RADIUS).abs() < 1e-4);
        assert!((focused.handle.width() - SP_SLIDER_FOCUSED_HANDLE_WIDTH).abs() < 1e-4);
        assert!((focused.handle.height() - SP_SLIDER_FOCUSED_HANDLE_HEIGHT).abs() < 1e-4);
        assert!((focused.active_fill.width() - focused.track.width() * 0.5).abs() < 1e-3);

        let nan_geom = compute_sp_slider_track_geometry(
            Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(f32::INFINITY, 32.0)),
            f32::NAN,
            true,
            f32::NAN,
        );
        assert!(nan_geom.track.width() >= 0.0 && nan_geom.track.height() >= 0.0);

        let pill = toggle_track_rect(Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 48.0)), 1.0);
        assert!((pill.width() - 48.0).abs() < 1e-4);
        assert!((pill.height() - 26.0).abs() < 1e-4);

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter();
            paint_sp_slider_track(p, rect, 0.65, true, 1.0);
            paint_sp_slider_track(p, rect, 0.25, false, 1.0);
            paint_sp_toggle_pill(p, pill, true, true, 1.0);
            paint_sp_toggle_pill(p, pill, false, false, 1.0);
            paint_sp_settings_row_bg(p, Rect::from_min_size(pos2(20.0, 100.0), vec2(400.0, 52.0)), true, 1.0);
            paint_sp_settings_row_bg(p, Rect::from_min_size(pos2(20.0, 160.0), vec2(400.0, 52.0)), false, 1.0);
        });
        out.textures_delta.clear();
        assert!(!out.shapes.is_empty());
    }

    #[test]
    fn sp_slider_thin_track_preserves_full_handle_height_and_focused_contrast() {
        // Callers such as QAM pass a 6px-tall track rect; handle must stay uncrushed.
        let thin_rect = Rect::from_min_size(pos2(20.0, 50.0), vec2(220.0, SP_SLIDER_TRACK_HEIGHT));
        let focused = compute_sp_slider_track_geometry(thin_rect, 0.5, true, 1.0);
        assert!((focused.handle.width() - SP_SLIDER_FOCUSED_HANDLE_WIDTH).abs() < 1e-4);
        assert!((focused.handle.height() - SP_SLIDER_FOCUSED_HANDLE_HEIGHT).abs() < 1e-4);
        assert!((focused.handle.center().y - focused.track.center().y).abs() < 1e-4);

        let unfocused = compute_sp_slider_track_geometry(thin_rect, 0.5, false, 1.0);
        assert!((unfocused.handle.width() - 16.0).abs() < 1e-4);
        assert!((unfocused.handle.height() - 16.0).abs() < 1e-4);
        assert!((unfocused.handle.center().y - unfocused.track.center().y).abs() < 1e-4);

        // Focused slider on #FFFFFF row uses dark slate unfilled track and #1A9FFF handle with #0E141B border.
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_sp_slider_track(ui.painter(), thin_rect, 0.4, true, 1.0);
            paint_sp_toggle_pill(
                ui.painter(),
                Rect::from_min_size(pos2(20.0, 120.0), vec2(64.0, 36.0)),
                true,
                true,
                1.0,
            );
        });
        out.textures_delta.clear();

        let expected_unfilled = Color32::from_rgba_unmultiplied(14, 20, 27, 72);
        let has_dark_unfilled = out.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Rect(r) => r.rect == focused.track && r.fill == expected_unfilled,
            _ => false,
        });
        assert!(has_dark_unfilled, "focused slider unfilled track must use dark slate rgba(14,20,27,72)");

        let has_blue_handle_dark_border = out.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Rect(r) => r.fill == SpPalette::BLUE_8 && (r.rect.height() - SP_SLIDER_FOCUSED_HANDLE_HEIGHT).abs() < 1e-3,
            _ => false,
        }) && out.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Rect(r) => r.stroke.color == SpPalette::FOCUS_INK && (r.rect.height() - SP_SLIDER_FOCUSED_HANDLE_HEIGHT).abs() < 1e-3,
            _ => false,
        });
        assert!(has_blue_handle_dark_border, "focused slider handle must fill #1A9FFF with #0E141B border");

        let has_blue_toggle_ring = out.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Rect(r) => r.stroke.color == SpPalette::BLUE_8 && r.fill == Color32::TRANSPARENT,
            _ => false,
        });
        assert!(has_blue_toggle_ring, "focused toggle pill outline must use #1A9FFF instead of invisible #FFFFFF");
    }
}
