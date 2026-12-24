//! Production main-menu row and backdrop pixels, without input registration.
use super::{SpMetrics, SpPalette, SpTypography, icons, paint, primitives, w};
use egui::{Align2, Color32, CornerRadius, Mesh, Painter, Rect, Shape, Stroke, Vec2, pos2, vec2};

/// SteamOS D02 `BackgroundGlass` `darkblur` constants (`sp.css` mod 136):
/// `rgba(0, 0, 0, 0.70)` dim paired with `8 CSS px` (`σ ≈ 11.36px` at `1.42×`)
/// right-hand Gaussian backdrop blur matching `home.steam-menu.{home,settings}.png`.
pub(crate) const LAUNCHER_BACKDROP_DIM: f32 = 0.70;
#[allow(dead_code, reason = "consumed by native main_menu and shared headless backdrop glue")]
pub(crate) const LAUNCHER_BACKDROP_BLUR_CSS_PX: f32 = 8.0;

/// Exposed right-hand launcher canvas to the right of the sliding Left Menu panel.
#[allow(dead_code, reason = "consumed by native main_menu and shared headless backdrop glue")]
pub(crate) fn launcher_exposed_backdrop_rect(bounds: Rect, panel_right: f32) -> Rect {
    if !primitives::rect_is_finite(bounds) || !panel_right.is_finite() {
        return Rect::NOTHING;
    }
    let left = panel_right.clamp(bounds.left(), bounds.right());
    Rect::from_min_max(pos2(left, bounds.top()), bounds.max)
}

/// Tint layer for the launcher's darkblur appearance (`rgba(0, 0, 0, 0.70)`).
/// When the host renderer submits a same-frame Gaussian backdrop pass before this
/// tint, the exposed canvas composites blurred + dimmed; otherwise this preserves
/// the deterministic 70% dim fallback.
pub(super) fn paint_launcher_dark_tint(p: &Painter, bounds: Rect, extent: f32) {
    if !bounds.is_finite() || !bounds.is_positive() || !extent.is_finite() {
        return;
    }
    let clip = p.clip_rect().intersect(bounds);
    let alpha = (255.0 * LAUNCHER_BACKDROP_DIM * extent.clamp(0.0, 1.0)).round() as u8;
    if alpha > 0 && clip.is_positive() {
        p.with_clip_rect(clip)
            .rect_filled(bounds, 0, Color32::from_black_alpha(alpha));
    }
}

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
            // home.steam-menu.default.layout.json: padding 0 16px 0 24px
            // (icon at x=24..44, 16px gap, label at x=60).
            // Collapse gutters only when an unusually narrow drawer would crowd the icon/label.
            Self::Root => {
                let unit = scale.min((width - 64.0 * scale).max(0.0) / 80.0);
                (24.0 * unit, 16.0 * unit)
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

/// Crisp filled SteamOS vector glyphs for the 8 permanent Left Main Menu rows,
/// replacing thin outline Phosphor strokes with scale-independent geometry.
fn paint_steam_main_menu_icon(
    p: &Painter,
    rect: Rect,
    icon: &str,
    fg: Color32,
    cutout_bg: Color32,
) -> bool {
    let side = rect.width().min(rect.height());
    if !side.is_finite() || side <= 1.0 {
        return false;
    }
    let u = side / 20.0;
    let origin = rect.center() - Vec2::splat(side * 0.5);
    let pt = |x: f32, y: f32| origin + vec2(x, y) * u;
    let r = |x0: f32, y0: f32, x1: f32, y1: f32| Rect::from_min_max(pt(x0, y0), pt(x1, y1));

    match icon {
        icons::HOUSE => {
            // Solid pitched-roof house with genuinely transparent doorway
            // calibrated to SteamOS 20×20 CSS px menu icon geometry.
            p.add(Shape::convex_polygon(
                vec![
                    pt(10.0, 1.8),
                    pt(17.8, 8.6),
                    pt(17.8, 12.6),
                    pt(2.2, 12.6),
                    pt(2.2, 8.6),
                ],
                fg,
                Stroke::NONE,
            ));
            p.rect_filled(r(2.2, 12.4, 8.0, 18.4), CornerRadius::ZERO, fg);
            p.rect_filled(r(12.0, 12.4, 17.8, 18.4), CornerRadius::ZERO, fg);
            true
        }
        icons::BOOKS => {
            // 2x2 solid tile grid (SteamOS Library glyph: 7×7u tiles, 1.6u gap).
            for (x0, x1) in [(2.2, 9.2), (10.8, 17.8)] {
                for (y0, y1) in [(2.2, 9.2), (10.8, 17.8)] {
                    p.rect_filled(r(x0, y0, x1, y1), CornerRadius::ZERO, fg);
                }
            }
            true
        }
        icons::STORE => {
            // Solid 45-degree tilted tag pentagon (SteamOS Store glyph).
            p.add(Shape::convex_polygon(
                vec![
                    pt(1.8, 1.8),
                    pt(10.2, 1.8),
                    pt(18.4, 10.0),
                    pt(10.2, 18.2),
                    pt(1.8, 10.0),
                ],
                fg,
                Stroke::NONE,
            ));
            true
        }
        icons::USERS => {
            // Two solid person silhouettes (left foreground, right slightly raised & separated).
            let paint_shoulders = |cx: f32, base_y: f32, rx: f32, ry: f32, bottom_y: f32| {
                let mut pts = Vec::with_capacity(15);
                pts.push(pt(cx - rx, bottom_y));
                for i in 0..=12 {
                    let a = std::f32::consts::PI * (1.0 - i as f32 / 12.0);
                    pts.push(pt(cx + rx * a.cos(), base_y - ry * a.sin()));
                }
                pts.push(pt(cx + rx, bottom_y));
                p.add(Shape::convex_polygon(pts, fg, Stroke::NONE));
            };
            p.circle_filled(pt(6.2, 6.2), 2.4 * u, fg);
            paint_shoulders(6.3, 14.4, 4.8, 3.8, 17.8);
            p.circle_filled(pt(14.3, 4.8), 2.4 * u, fg);
            paint_shoulders(14.8, 13.0, 4.1, 3.6, 16.4);
            true
        }
        icons::IMAGE => {
            // Solid full-width landscape frame (19.2×15.6u) with mountain & sun cutout.
            p.rect_filled(r(0.4, 2.2, 19.6, 17.8), CornerRadius::ZERO, fg);
            p.add(Shape::convex_polygon(
                vec![pt(3.2, 15.4), pt(7.6, 9.0), pt(12.2, 15.4)],
                cutout_bg,
                Stroke::NONE,
            ));
            p.add(Shape::convex_polygon(
                vec![pt(10.6, 15.4), pt(13.6, 11.2), pt(16.6, 15.4)],
                cutout_bg,
                Stroke::NONE,
            ));
            p.circle_filled(pt(14.3, 6.8), 1.55 * u, cutout_bg);
            true
        }
        icons::DOWNLOAD => {
            // Crisp downward arrow (2.0u stem + clean V chevron) above U-shaped tray.
            p.rect_filled(r(9.0, 1.4, 11.0, 11.4), CornerRadius::ZERO, fg);
            let sw = (2.1 * u).max(1.4);
            p.add(Shape::line(
                vec![pt(5.2, 6.8), pt(10.0, 11.8), pt(14.8, 6.8)],
                Stroke::new(sw, fg),
            ));
            p.rect_filled(r(1.6, 15.4, 18.4, 18.2), CornerRadius::ZERO, fg);
            p.rect_filled(r(1.6, 13.0, 4.1, 15.4), CornerRadius::ZERO, fg);
            p.rect_filled(r(15.9, 13.0, 18.4, 15.4), CornerRadius::ZERO, fg);
            true
        }
        icons::GEAR => {
            // Solid 8-tooth cogwheel built with a genuinely transparent annular hub.
            let c = pt(10.0, 10.0);
            let r_in = 3.25 * u;
            let r_out = 6.0 * u;
            const SEGS: usize = 16;
            let mut mesh = Mesh::default();
            for i in 0..SEGS {
                let a = std::f32::consts::TAU * i as f32 / SEGS as f32;
                let (sin, cos) = a.sin_cos();
                mesh.colored_vertex(c + vec2(cos, sin) * r_in, fg);
                mesh.colored_vertex(c + vec2(cos, sin) * r_out, fg);
            }
            for i in 0..SEGS {
                let next = (i + 1) % SEGS;
                let i0 = (2 * i) as u32;
                let o0 = i0 + 1;
                let i1 = (2 * next) as u32;
                let o1 = i1 + 1;
                mesh.add_triangle(i0, o0, o1);
                mesh.add_triangle(i0, o1, i1);
            }
            let r_tooth_in = 5.4 * u;
            let r_tooth_out = 8.6 * u;
            let hw_in = 1.60 * u;
            let hw_out = 1.25 * u;
            for k in 0..8 {
                let a = std::f32::consts::FRAC_PI_4 * k as f32;
                let (sin, cos) = a.sin_cos();
                let dir = vec2(cos, sin);
                let perp = vec2(-sin, cos);
                let base = mesh.vertices.len() as u32;
                mesh.colored_vertex(c + dir * r_tooth_in - perp * hw_in, fg);
                mesh.colored_vertex(c + dir * r_tooth_out - perp * hw_out, fg);
                mesh.colored_vertex(c + dir * r_tooth_out + perp * hw_out, fg);
                mesh.colored_vertex(c + dir * r_tooth_in + perp * hw_in, fg);
                mesh.add_triangle(base, base + 1, base + 2);
                mesh.add_triangle(base, base + 2, base + 3);
            }
            p.add(Shape::mesh(mesh));
            true
        }
        icons::POWER => {
            // Crisp open circular arc (2.0u stroke, 7.2u radius) + top vertical stem.
            let c = pt(10.0, 10.8);
            let rad = 7.2 * u;
            let sw = (2.0 * u).max(1.4);
            let start = -52.0_f32.to_radians();
            let end = 232.0_f32.to_radians();
            const STEPS: usize = 24;
            let arc: Vec<_> = (0..=STEPS)
                .map(|i| {
                    let a = start + (end - start) * (i as f32 / STEPS as f32);
                    c + vec2(a.cos(), a.sin()) * rad
                })
                .collect();
            p.add(Shape::line(arc, Stroke::new(sw, fg)));
            p.rect_filled(r(9.0, 0.8, 11.0, 9.6), CornerRadius::ZERO, fg);
            true
        }
        _ => false,
    }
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
    // Official SteamOS Left Main Menu rows are sharp full-width bands (border-radius: 0px).
    let focus_radius = match pane {
        MenuPane::Root => CornerRadius::ZERO,
        MenuPane::RunningControls => primitives::corner_radius((8.0 * s).min(rect.height() * 0.25)),
    };

    // Row focus / hover surface:
    // - Active route + focused: rgba(255, 255, 255, 0.20) (#3E4349 on #0E141B)
    // - Inactive route + focused: rgba(255, 255, 255, 0.10) (#272C32 on #0E141B)
    // - High-contrast: solid #ffffff; Destructive: #de3618.
    let base_bg = SpPalette::GREYNEUTRAL_2;
    let (row_fill, cutout_bg) = if focused {
        if high_contrast {
            (Some(SpPalette::FOCUS_BG), SpPalette::FOCUS_BG)
        } else if danger {
            (Some(SpPalette::DESTRUCTIVE_RED), SpPalette::DESTRUCTIVE_RED)
        } else if active_route {
            (
                Some(SpPalette::SURFACE_TRANSLUCENT_20),
                w::mix(base_bg, Color32::WHITE, 0.20),
            )
        } else {
            (
                Some(Color32::from_rgba_unmultiplied(255, 255, 255, 26)),
                w::mix(base_bg, Color32::WHITE, 0.10),
            )
        }
    } else if glow > 0.01 {
        let g = glow.clamp(0.0, 1.0);
        if danger {
            (
                Some(SpPalette::DESTRUCTIVE_RED.gamma_multiply(0.35 * g)),
                w::mix(base_bg, SpPalette::DESTRUCTIVE_RED, 0.35 * g),
            )
        } else {
            let alpha = if active_route { 0.20 * g } else { 0.10 * g };
            (
                Some(Color32::from_rgba_unmultiplied(
                    255,
                    255,
                    255,
                    (alpha * 255.0).round() as u8,
                )),
                w::mix(base_bg, Color32::WHITE, alpha),
            )
        }
    } else {
        (None, base_bg)
    };
    if let Some(bg) = row_fill {
        p.rect_filled(rect, focus_radius, bg);
    }

    // Active top-level route indicator (`.ActiveDot`: [-6, 200, 11, 26.5] clipped to x>=0
    // -> 5x26.5 CSS px flush left with 6px right-edge radius, `#1a9fff`).
    if active_route {
        let pill_w = (5.0 * s).max(3.0);
        let pill_h = (26.5 * s).min(rect.height() * 0.72);
        let pill = Rect::from_min_size(
            pos2(rect.left(), rect.center().y - pill_h * 0.5),
            vec2(pill_w, pill_h),
        );
        let r = (SpMetrics::RADIUS_MD * s).clamp(0.0, 255.0).round() as u8;
        p.rect_filled(
            pill,
            CornerRadius { nw: 0, ne: r, se: r, sw: 0 },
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
        SpPalette::GREYNEUTRAL_12
    };

    let badge_fg = if focused && high_contrast {
        SpPalette::FOCUS_INK
    } else if focused {
        SpPalette::HIGH_EMPHASIS
    } else {
        SpPalette::GREYNEUTRAL_12
    };

    let (pad_left, pad_right) = pane.row_insets(rect.width(), s);
    let cy = rect.center().y;

    let focus_shift = if matches!(pane, MenuPane::Root) {
        3.0 * s * ((content_scale - 1.0) / 0.10).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let icon_cx = rect.left() + pad_left + 10.0 * s + focus_shift * (1.0 / 6.0);
    let icon_size = SpMetrics::MAIN_MENU_ICON_SIZE * s * content_scale;
    let icon_rect = Rect::from_center_size(pos2(icon_cx, cy), Vec2::splat(icon_size));
    if !paint_icon(icon_rect) && !paint_steam_main_menu_icon(p, icon_rect, icon, fg, cutout_bg) {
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

    // Keep a single icon/label column through the focus animation (x=60 idle, x=63 at 1.1x).
    let label_x = rect.left()
        + pad_left
        + if matches!(pane, MenuPane::Root) {
            36.0 * s + focus_shift
        } else {
            30.0 * s
        };
    // Official SteamOS Left Main Menu (`Heading-small`) uses Regular 400 weight (`18px/22px`),
    // while RunningControls keeps medium emphasis.
    let label_font = |sz: f32| match pane {
        MenuPane::Root => w::font(sz),
        MenuPane::RunningControls => w::font_medium(sz),
    };
    let size = SpTypography::MENU_ITEM * s * content_scale;
    let measured = paint::text_width(p, label, label_font(size));
    let room = rect.right() - badge_w - badge_gap - label_x;
    let pad_right = menu_trailing_inset(room, measured, pad_right, 6.0 * s);
    let width = (room - pad_right).max(1.0);
    let fitted = size * (width / measured.max(1.0)).clamp(0.84, 1.0);
    let label_bounds = Rect::from_min_max(
        pos2(label_x, rect.top()),
        pos2(label_x + width, rect.bottom()),
    );
    let label_painter = p.with_clip_rect(label_bounds.intersect(p.clip_rect()));
    let label_cy = if matches!(pane, MenuPane::Root) {
        // Compensate for egui's font line-box descent bias so CJK/Latin visual
        // ink centers align on the exact row/icon horizontal axis.
        cy - 1.0 * s
    } else {
        cy
    };
    if running_title || measured * fitted / size <= width + 0.01 {
        paint::line(
            &label_painter,
            pos2(label_x, label_cy),
            Align2::LEFT_CENTER,
            label,
            label_font(fitted),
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
                label_font(text_size),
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

/// Subtle upward bottom shadow above the 40–41.5 CSS px footer (`sp.css` mod 18831:
/// `box-shadow: 0px -4px 10px 0px rgba(0, 0, 0, 0.25)` on `.BottomMask`).
#[allow(dead_code, reason = "consumed by native main_menu and shared headless backdrop glue")]
pub(super) fn paint_main_menu_bottom_shadow(p: &Painter, panel: Rect, s: f32) {
    if !primitives::rect_is_finite(panel) || !panel.is_positive() {
        return;
    }
    let shadow_h = (10.0 * primitives::sanitize_scale(s)).min(panel.height());
    if shadow_h <= 0.5 {
        return;
    }
    let band = Rect::from_min_max(pos2(panel.left(), panel.bottom() - shadow_h), panel.max);
    w::gradient(p, band, Color32::TRANSPARENT, Color32::from_black_alpha(64), false);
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

    #[test]
    fn root_rows_use_sharp_focus_distinct_active_vs_inactive_surface_and_filled_icons() {
        let ctx = egui::Context::default();
        let row = Rect::from_min_size(pos2(0.0, 200.0), vec2(240.0, 48.0));
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 400.0));
        // 1. Active + focused row ("Home") uses sharp r=0 + 20% white + 5px blue pill + filled house.
        let mut active_out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_main_menu_row_face(
                ui.painter(), row, MenuPane::Root, 1.0, "Home", "", icons::HOUSE,
                false, true, false, true, 0.0, false, 1.1, |_| false,
            );
        });
        active_out.textures_delta.clear();
        assert!(active_out.shapes.iter().any(|s| matches!(&s.shape,
            Shape::Rect(r) if r.rect == row && r.corner_radius == CornerRadius::ZERO
                && r.fill == SpPalette::SURFACE_TRANSLUCENT_20)));
        assert!(active_out.shapes.iter().any(|s| matches!(&s.shape,
            Shape::Rect(r) if r.fill == SpPalette::BLUE_8
                && (r.rect.width() - 5.0).abs() < 0.01
                && (r.rect.height() - 26.5).abs() < 0.01
                && r.corner_radius.nw == 0 && r.corner_radius.ne == 6)));
        assert!(!active_out.shapes.iter().any(|s| matches!(&s.shape,
            Shape::Text(t) if t.galley.job.text == icons::HOUSE)));

        // 2. Inactive + focused row ("Settings") uses sharp r=0 + 10% white (#272C32 on #0E141B) + solid gear mesh.
        let mut settings_out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_main_menu_row_face(
                ui.painter(), row, MenuPane::Root, 1.0, "Settings", "", icons::GEAR,
                false, false, false, true, 0.0, false, 1.1, |_| false,
            );
        });
        settings_out.textures_delta.clear();
        assert!(settings_out.shapes.iter().any(|s| matches!(&s.shape,
            Shape::Rect(r) if r.rect == row && r.corner_radius == CornerRadius::ZERO
                && r.fill == Color32::from_rgba_unmultiplied(255, 255, 255, 26))));
        assert!(settings_out.shapes.iter().any(|s| matches!(&s.shape, Shape::Mesh(_))));
        assert!(!settings_out.shapes.iter().any(|s| matches!(&s.shape,
            Shape::Text(t) if t.galley.job.text == icons::GEAR)));

        // 3. Exposed backdrop rect helper clips strictly right of the panel.
        let bounds = Rect::from_min_max(pos2(0.0, 57.0), pos2(1920.0, 1021.0));
        assert_eq!(
            launcher_exposed_backdrop_rect(bounds, 341.0),
            Rect::from_min_max(pos2(341.0, 57.0), pos2(1920.0, 1021.0))
        );
        assert_eq!(launcher_exposed_backdrop_rect(bounds, f32::NAN), Rect::NOTHING);
    }
}
