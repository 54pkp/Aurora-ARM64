//! Production main-menu row and backdrop pixels, without input registration.
use egui::Color32;

/// Tint-only fallback for the launcher's darkblur appearance. Neither the
/// regular Painter nor a separate game surface exposes a composited backdrop.
/// Keep this explicitly a tint; it does not implement the 8 CSS px filter.
pub(super) fn paint_launcher_dark_tint(p: &Painter, bounds: Rect, extent: f32) {
    if !bounds.is_finite() || !bounds.is_positive() || !extent.is_finite() {
        return;
    }
    let clip = p.clip_rect().intersect(bounds);
    let alpha = (255.0 * 0.70 * extent.clamp(0.0, 1.0)).round() as u8;
    if alpha > 0 && clip.is_positive() {
        p.with_clip_rect(clip)
            .rect_filled(bounds, 0, Color32::from_black_alpha(alpha));
    }
}
use super::{SpMetrics, SpPalette, SpTypography, paint, primitives, w};
use egui::{Align2, Painter, Rect, Vec2, pos2, vec2};

pub(crate) fn compute_main_menu_width(screen: Rect, scale: f32) -> f32 {
    let s = primitives::sanitize_scale(scale);
    let preferred = SpMetrics::MAIN_MENU_WIDTH * s;
    if screen.width().is_finite() && screen.width() > 0.0 {
        preferred.min(screen.width() * 0.92)
    } else {
        preferred
    }
}

#[derive(Clone, Copy)]
pub(super) enum MenuPane {
    Root,
    RunningControls,
}

impl MenuPane {
    fn row_insets(self, width: f32, scale: f32) -> (f32, f32) {
        match self {
            // mod 64617: --menu-item-padding: 3px 50px 3px 30px.
            // Collapse the gutters only when an unusually narrow drawer would crowd the icon/label.
            Self::Root => {
                let unit = scale.min((width - 64.0 * scale).max(0.0) / 80.0);
                (30.0 * unit, 50.0 * unit)
            }
            // AppRunningControls is a separate panel, not a mod 64617 root row.
            Self::RunningControls => (20.0 * scale, 16.0 * scale),
        }
    }
}

pub(super) fn menu_trailing_inset(room: f32, measured: f32, preferred: f32, minimum: f32) -> f32 {
    (room - measured).clamp(minimum.min(preferred), preferred)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn menu_label_top(top: f32, height: f32, measured_h: f32) -> f32 {
    top + ((height - measured_h) * 0.5).max(0.0)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_main_menu_row_face(
    p: &Painter,
    rect: Rect,
    pane: MenuPane,
    s: f32,
    label: &str,
    badge: &str,
    icon: &str,
    danger: bool,
    active_route: bool,
    running_title: bool,
    focused: bool,
    glow: f32,
    high_contrast: bool,
    content_scale: f32,
    paint_icon: impl FnOnce(Rect) -> bool,
) {
    let focus_radius = primitives::corner_radius((8.0 * s).min(rect.height() * 0.25));

    // Row focus / hover surface: verbatim `ItemFocusAnim-translucent-white-20`
    // (or solid `#ffffff` only under high-contrast; `#de3618` on focused destructive rows).
    if focused {
        let bg = if high_contrast {
            SpPalette::FOCUS_BG
        } else if danger {
            SpPalette::DESTRUCTIVE_RED
        } else {
            SpPalette::SURFACE_TRANSLUCENT_20
        };
        p.rect_filled(rect, focus_radius, bg);
    } else if glow > 0.01 {
        let fade_bg = if danger {
            SpPalette::DESTRUCTIVE_RED.gamma_multiply(0.35 * glow)
        } else {
            SpPalette::SURFACE_TRANSLUCENT_20.gamma_multiply(glow)
        };
        p.rect_filled(rect, focus_radius, fade_bg);
    }

    // Active top-level route indicator (`.ActiveDot`: 3x24px, 6px radius, `#1a9fff`).
    if active_route {
        let pill_w = (3.0 * s).max(2.0);
        let pill_h = (24.0 * s).min(rect.height() * 0.70);
        let pill = Rect::from_min_size(
            pos2(rect.left(), rect.center().y - pill_h * 0.5),
            vec2(pill_w, pill_h),
        );
        p.rect_filled(
            pill,
            primitives::corner_radius(SpMetrics::RADIUS_MD * s),
            SpPalette::BLUE_8,
        );
    }

    let fg = if focused && high_contrast {
        SpPalette::FOCUS_INK
    } else if focused {
        SpPalette::HIGH_EMPHASIS
    } else if danger {
        SpPalette::DESTRUCTIVE_RED
    } else if active_route {
        SpPalette::HIGH_EMPHASIS
    } else {
        SpPalette::GREYNEUTRAL_11
    };

    let badge_fg = if focused && high_contrast {
        SpPalette::FOCUS_INK
    } else if focused {
        SpPalette::HIGH_EMPHASIS
    } else {
        SpPalette::GREYNEUTRAL_11
    };

    let (pad_left, pad_right) = pane.row_insets(rect.width(), s);
    let cy = rect.center().y;

    let icon_cx = rect.left() + pad_left + 10.0 * s;
    let icon_size = SpMetrics::MAIN_MENU_ICON_SIZE * s * content_scale;
    let icon_rect = Rect::from_center_size(pos2(icon_cx, cy), Vec2::splat(icon_size));
    if !paint_icon(icon_rect) {
        p.text(
            pos2(icon_cx, cy),
            Align2::CENTER_CENTER,
            icon,
            w::font(icon_size),
            fg,
        );
    }

    let badge_font = w::font_medium(SpTypography::ACTIVITY_META * s);
    let badge_w = if badge.is_empty() {
        0.0
    } else {
        paint::text_width(p, badge, badge_font.clone()).min(rect.width() * 0.28)
    };
    let badge_gap = if badge_w > 0.0 { 8.0 * s } else { 0.0 };

    // Keep a single icon/label column through the focus animation. Give
    // localized text the trailing gutter before reducing type or wrapping.
    let label_x = rect.left() + pad_left + 30.0 * s;
    let size = SpTypography::MENU_ITEM * s * content_scale;
    let measured = paint::text_width(p, label, w::font_medium(size));
    let room = rect.right() - badge_w - badge_gap - label_x;
    let pad_right = menu_trailing_inset(room, measured, pad_right, 6.0 * s);
    let width = (room - pad_right).max(1.0);
    let fitted = size * (width / measured.max(1.0)).clamp(0.84, 1.0);
    let label_bounds = Rect::from_min_max(
        pos2(label_x, rect.top()),
        pos2(label_x + width, rect.bottom()),
    );
    let label_painter = p.with_clip_rect(label_bounds.intersect(p.clip_rect()));
    if running_title || measured * fitted / size <= width + 0.01 {
        paint::line(
            &label_painter,
            pos2(label_x, cy),
            Align2::LEFT_CENTER,
            label,
            w::font_medium(fitted),
            fg,
            width,
        );
    } else {
        // Keep arbitrary game titles bounded; real route labels get two lines.
        // Center the actual wrapped galley rather than guessing two line heights.
        // The animated icon and caret keep their columns even for wider CJK labels.
        let mut text_size = fitted.min(rect.height() * 0.35);
        let floor = (9.0 * s).min(text_size);
        let galley = loop {
            let job = egui::text::LayoutJob::simple(
                label.to_owned(),
                w::font_medium(text_size),
                fg,
                width,
            );
            let g = p.layout_job(job);
            if g.size().y <= rect.height() || text_size <= floor {
                break g;
            }
            text_size = (text_size - 1.0).max(floor);
        };
        let y = menu_label_top(rect.top(), rect.height(), galley.size().y);
        label_painter.galley(pos2(label_x, y), galley, fg);
    }

    if badge_w > 0.0 {
        paint::line(
            p,
            pos2(rect.right() - pad_right, cy),
            Align2::RIGHT_CENTER,
            badge,
            badge_font,
            badge_fg,
            badge_w,
        );
    }
}

#[cfg(test)]
mod dark_tint_tests {
    use super::*;

    #[test]
    fn launcher_dark_tint_is_clipped_and_has_no_hidden_veil() {
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 600.0));
        let body = Rect::from_min_max(pos2(0.0, 40.0), pos2(800.0, 560.0));
        let ancestor = Rect::from_min_max(pos2(10.0, 30.0), pos2(790.0, 570.0));
        for (extent, alpha) in [(1.0, 179), (0.5, 89), (2.0, 179), (0.0, 0), (-1.0, 0), (f32::NAN, 0)] {
            let ctx = egui::Context::default();
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(ancestor);
                paint_launcher_dark_tint(&p, body, extent);
                paint_launcher_dark_tint(&p, Rect::NOTHING, extent);
            });
            output.textures_delta.clear();
            let fills: Vec<_> = output.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.rect == body => Some((r.fill, s.clip_rect)),
                _ => None,
            }).collect();
            if alpha == 0 {
                assert!(fills.is_empty());
            } else {
                assert_eq!(fills, vec![(Color32::from_black_alpha(alpha), body.intersect(ancestor))]);
            }
        }
    }
}
