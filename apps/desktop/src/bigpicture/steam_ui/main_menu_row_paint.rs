//! Production main-menu row and backdrop pixels, without input registration.
use super::{SpMetrics, SpPalette, SpTypography, icons, paint, primitives, w};
use egui::{Align2, Color32, CornerRadius, Mesh, Painter, Rect, Shape, Stroke, Vec2, pos2, vec2};

/// SteamOS D02 `BackgroundGlass` `darkblur` constants (`sp.css` mod 136):
/// `rgba(0, 0, 0, 0.70)` dim paired with `8 CSS px` (`σ ≈ 11.36px` at `1.42×`)
/// right-hand Gaussian backdrop blur matching `home.steam-menu.{home,settings}.png`.
pub(crate) const LAUNCHER_BACKDROP_DIM: f32 = 0.70;
pub(crate) const LAUNCHER_BACKDROP_BLUR_CSS_PX: f32 = 8.0;

/// Exposed right-hand launcher canvas to the right of the sliding Left Menu panel.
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
            // Solid pitched-roof house with genuinely transparent doorway built as
            // one seamless non-overlapping mesh (calibrated to SteamOS 20×20 menu SVG).
            let mut mesh = Mesh::default();
            let v = |m: &mut Mesh, x: f32, y: f32| -> u32 {
                let idx = m.vertices.len() as u32;
                m.colored_vertex(pt(x, y), fg);
                idx
            };
            // Roof triangle: apex (10.0, 1.72), eaves (2.10, 8.55) & (17.90, 8.55)
            let apex = v(&mut mesh, 10.0, 1.72);
            let eave_l = v(&mut mesh, 2.10, 8.55);
            let eave_r = v(&mut mesh, 17.90, 8.55);
            mesh.add_triangle(apex, eave_r, eave_l);
            // Upper fascia above doorway: y = 8.55..12.20
            let mid_l = v(&mut mesh, 2.10, 12.20);
            let door_tl = v(&mut mesh, 7.65, 12.20);
            let door_tr = v(&mut mesh, 12.35, 12.20);
            let mid_r = v(&mut mesh, 17.90, 12.20);
            mesh.add_triangle(eave_l, eave_r, mid_r);
            mesh.add_triangle(eave_l, mid_r, mid_l);
            // Left leg: x = 2.10..7.65, y = 12.20..17.95
            let bot_l = v(&mut mesh, 2.10, 17.95);
            let door_bl = v(&mut mesh, 7.65, 17.95);
            mesh.add_triangle(mid_l, door_tl, door_bl);
            mesh.add_triangle(mid_l, door_bl, bot_l);
            // Right leg: x = 12.35..17.90, y = 12.20..17.95
            let door_br = v(&mut mesh, 12.35, 17.95);
            let bot_r = v(&mut mesh, 17.90, 17.95);
            mesh.add_triangle(door_tr, mid_r, bot_r);
            mesh.add_triangle(door_tr, bot_r, door_br);
            p.add(Shape::mesh(mesh));
            true
        }
        icons::BOOKS => {
            // 2x2 solid tile grid (SteamOS Library 36×36 SVG: 4..16 & 20..32 -> 2.25..8.85 & 11.15..17.75u).
            for (x0, x1) in [(2.25, 8.85), (11.15, 17.75)] {
                for (y0, y1) in [(2.25, 8.85), (11.15, 17.75)] {
                    p.rect_filled(r(x0, y0, x1, y1), CornerRadius::ZERO, fg);
                }
            }
            true
        }
        icons::STORE => {
            // Solid 45-degree tilted tag pentagon (SteamOS Store glyph).
            p.add(Shape::convex_polygon(
                vec![
                    pt(2.15, 2.15),
                    pt(10.35, 2.15),
                    pt(18.35, 10.15),
                    pt(10.25, 18.25),
                    pt(2.15, 10.15),
                ],
                fg,
                Stroke::NONE,
            ));
            true
        }
        icons::USERS => {
            // Two clearly separated solid person silhouettes (foreground left, slightly raised right
            // with a clean vertical breathing gap between shoulders matching SteamOS Friends glyph).
            let mut left_pts = Vec::with_capacity(16);
            left_pts.push(pt(1.15, 16.50));
            for i in 0..=12 {
                let a = std::f32::consts::PI * (1.0 - i as f32 / 12.0);
                left_pts.push(pt(5.65 + 4.50 * a.cos(), 13.70 - 4.00 * a.sin()));
            }
            left_pts.push(pt(10.15, 16.50));
            p.circle_filled(pt(5.50, 5.55), 2.42 * u, fg);
            p.add(Shape::convex_polygon(left_pts, fg, Stroke::NONE));

            let mut right_pts = Vec::with_capacity(16);
            right_pts.push(pt(11.75, 15.55));
            right_pts.push(pt(11.75, 11.80));
            for i in 0..=10 {
                let t = i as f32 / 10.0;
                // Smooth arch from left cutout (11.55, 9.85) over crown (14.40, 8.70) to right shoulder (18.75, 13.10)
                let a = (138.0_f32 - 138.0 * t).to_radians();
                right_pts.push(pt(14.35 + 4.40 * a.cos(), 12.80 - 4.10 * a.sin()));
            }
            right_pts.push(pt(18.75, 15.55));
            p.circle_filled(pt(14.35, 4.40), 2.42 * u, fg);
            p.add(Shape::convex_polygon(right_pts, fg, Stroke::NONE));
            true
        }
        icons::IMAGE => {
            // Solid full-width 4:3 landscape frame centered vertically (y=2.75..17.65u)
            // with mountain & sun cutouts calibrated to SteamOS Media glyph.
            p.rect_filled(r(0.15, 2.75, 19.85, 17.65), CornerRadius::ZERO, fg);
            p.add(Shape::convex_polygon(
                vec![pt(2.55, 15.30), pt(7.65, 9.25), pt(12.65, 15.30)],
                cutout_bg,
                Stroke::NONE,
            ));
            p.add(Shape::convex_polygon(
                vec![pt(9.95, 15.30), pt(13.35, 11.45), pt(16.75, 15.30)],
                cutout_bg,
                Stroke::NONE,
            ));
            p.circle_filled(pt(14.35, 7.15), 1.55 * u, cutout_bg);
            true
        }
        icons::DOWNLOAD => {
            // Crisp downward arrow (2.1u stem + 45-degree V chevron) above U-shaped tray.
            p.rect_filled(r(8.95, 1.15, 11.05, 10.45), CornerRadius::ZERO, fg);
            let sw = (2.00 * u).max(1.4);
            p.add(Shape::line(
                vec![pt(6.00, 6.10), pt(10.00, 10.30), pt(14.00, 6.10)],
                Stroke::new(sw, fg),
            ));
            p.rect_filled(r(1.15, 15.20, 18.85, 17.70), CornerRadius::ZERO, fg);
            p.rect_filled(r(1.15, 12.90, 3.75, 15.20), CornerRadius::ZERO, fg);
            p.rect_filled(r(16.25, 12.90, 18.85, 15.20), CornerRadius::ZERO, fg);
            true
        }
        icons::GEAR => {
            // Solid 8-tooth cogwheel built with a genuinely transparent annular hub.
            let c = pt(10.0, 10.0);
            let r_in = 2.95 * u;
            let r_out = 6.55 * u;
            const SEGS: usize = 20;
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
            let r_tooth_in = 5.90 * u;
            let r_tooth_out = 8.45 * u;
            let hw_in = 1.75 * u;
            let hw_out = 1.40 * u;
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
            // Crisp open circular arc (2.15u stroke, 7.25u radius) + top vertical stem.
            let c = pt(10.0, 10.05);
            let rad = 7.25 * u;
            let sw = (2.15 * u).max(1.4);
            let start = -59.0_f32.to_radians();
            let end = 239.0_f32.to_radians();
            const STEPS: usize = 28;
            let arc: Vec<_> = (0..=STEPS)
                .map(|i| {
                    let a = start + (end - start) * (i as f32 / STEPS as f32);
                    c + vec2(a.cos(), a.sin()) * rad
                })
                .collect();
            p.add(Shape::line(arc, Stroke::new(sw, fg)));
            p.rect_filled(r(8.90, 0.45, 11.10, 8.05), CornerRadius::ZERO, fg);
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
    end_mark: &str,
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
    if matches!(pane, MenuPane::Root) {
        // Keep every root row's face flush `#0E141B` to the drawer edge before
        // compositing translucent focus bands (`rgba(255,255,255,0.20 / 0.10)`).
        p.rect_filled(rect, CornerRadius::ZERO, base_bg);
    }
    if let Some(bg) = row_fill {
        p.rect_filled(rect, focus_radius, bg);
    }

    let optical_cy = rect.center().y;

    // Active top-level route indicator (`.ActiveDot`: [-6, 200, 11, 26.5] with
    // `border-radius: 6px`, clipped at `x >= rect.left()` -> full semicircular right cap
    // `5x26.5 CSS px` flush left without epaint clamping radius to `5/2 = 2.5px`).
    if active_route {
        let visible_w = (5.0 * s).max(3.0);
        let full_w = visible_w + 6.0 * s;
        let pill_h = (26.5 * s).min(rect.height() * 0.72);
        let pill = Rect::from_min_size(
            pos2(rect.left() - (full_w - visible_w), optical_cy - pill_h * 0.5),
            vec2(full_w, pill_h),
        );
        let r = (SpMetrics::RADIUS_MD * s).clamp(0.0, 255.0).round() as u8;
        let pill_clip = p.clip_rect().intersect(rect);
        if pill_clip.is_positive() {
            p.with_clip_rect(pill_clip)
                .rect_filled(pill, CornerRadius::same(r), SpPalette::BLUE_8);
        }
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

    // Only a running-game disclosure caret or the verified Settings update
    // indicator is accepted at the shared desktop/headless paint boundary.
    let settings_mark = matches!(pane, MenuPane::Root)
        && !running_title && icon == icons::GEAR && end_mark == "!";
    let disclosure = matches!(pane, MenuPane::Root)
        && running_title && end_mark.chars().count() == 1
        && end_mark.chars().all(|glyph| (0xe000..=0xf8ff).contains(&(glyph as u32)));

    let (pad_left, pad_right) = pane.row_insets(rect.width(), s);
    let cy = rect.center().y;

    let focus_t = if matches!(pane, MenuPane::Root) {
        ((content_scale - 1.0) / 0.10).clamp(0.0, 1.0)
    } else {
        0.0
    };
    // CSS `transform: scale(1.1); transform-origin: 12% 50%` shifts the icon center
    // by +0.5 CSS px (34.0 -> 34.5) and the label origin by +3.4 CSS px (60.0 -> 63.4).
    let icon_cx = rect.left() + pad_left + 10.0 * s + 0.5 * s * focus_t;
    let icon_size = SpMetrics::MAIN_MENU_ICON_SIZE * s * content_scale;
    let icon_rect = Rect::from_center_size(pos2(icon_cx, optical_cy), Vec2::splat(icon_size));
    if !paint_icon(icon_rect) && !paint_steam_main_menu_icon(p, icon_rect, icon, fg, cutout_bg) {
        p.text(
            pos2(icon_cx, optical_cy),
            Align2::CENTER_CENTER,
            icon,
            w::font(icon_size),
            fg,
        );
    }

    let mark_font = w::font_medium(SpTypography::ACTIVITY_META * s);
    let mark_w = if settings_mark {
        (14.0 * s).min(rect.width() * 0.28)
    } else if disclosure {
        paint::text_width(p, end_mark, mark_font.clone()).min(rect.width() * 0.28)
    } else {
        0.0
    };
    let mark_gap = if mark_w > 0.0 { 8.0 * s } else { 0.0 };

    // Keep a single icon/label column through the focus animation (x=60 idle, x=63.4 at 1.1x).
    let label_x = rect.left()
        + pad_left
        + if matches!(pane, MenuPane::Root) {
            36.0 * s + 3.4 * s * focus_t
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
    let room = rect.right() - mark_w - mark_gap - label_x;
    let pad_right = menu_trailing_inset(room, measured, pad_right, 6.0 * s);
    let width = (room - pad_right).max(1.0);
    let fitted = size * (width / measured.max(1.0)).clamp(0.84, 1.0);
    let label_bounds = Rect::from_min_max(
        pos2(label_x, rect.top()),
        pos2(label_x + width, rect.bottom()),
    );
    let label_painter = p.with_clip_rect(label_bounds.intersect(p.clip_rect()));
    let label_cy = if matches!(pane, MenuPane::Root) {
        // Compensate for egui's font line-box descent bias at 1.0x vs 1.1x scale so
        // both idle and focused CJK/Latin visual ink centers sit on the exact row axis.
        cy - (1.65 - 1.15 * focus_t) * s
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

    if settings_mark && mark_w > 0.0 {
        let center = pos2(rect.right() - pad_right - mark_w * 0.5, cy);
        let radius = (mark_w * 0.5).min(rect.height() * 0.25);
        p.circle_filled(center, radius, SpPalette::BATTERY_LOW_YELLOW);
        p.text(center, Align2::CENTER_CENTER, "!", w::font(radius * 1.6), SpPalette::GREYNEUTRAL_2);
    } else if disclosure && mark_w > 0.0 {
        paint::line(
            p,
            pos2(rect.right() - pad_right, cy),
            Align2::RIGHT_CENTER,
            end_mark,
            mark_font,
            fg,
            mark_w,
        );
    }
}

/// Subtle upward bottom shadow above the 40–41.5 CSS px footer (`sp.css` mod 18831:
/// `box-shadow: 0px -4px 10px 0px rgba(0, 0, 0, 0.25)` on `.BottomMask`).
pub(super) fn paint_main_menu_bottom_shadow(p: &Painter, panel: Rect, s: f32) {
    if !primitives::rect_is_finite(panel) || !panel.is_positive() {
        return;
    }
    let shadow_h = (10.0 * primitives::sanitize_scale(s)).min(panel.height());
    if shadow_h <= 0.5 {
        return;
    }
    let band = Rect::from_min_max(pos2(panel.left(), panel.bottom() - shadow_h), panel.max);
    // Calibrated to empirical SteamOS `.BottomMask` edge darkening (`[14,20,27] -> [12,17,23]`).
    w::gradient(p, band, Color32::TRANSPARENT, Color32::from_black_alpha(40), false);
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
    fn main_menu_row_never_paints_counts_and_only_settings_accepts_pending_mark() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 400.0));
        let row = Rect::from_min_size(pos2(0.0, 100.0), vec2(240.0, 48.0) * 1.42);
        for (icon, mark, label, expected) in [
            (icons::USERS, "105", "Friends & Chat", false),
            (icons::DOWNLOAD, "7", "Downloads", false),
            (icons::USERS, "!", "Friends & Chat", false),
            (icons::GEAR, "", "Settings", false),
            (icons::GEAR, "!", "Settings", true),
        ] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_main_menu_row_face(ui.painter(), row, MenuPane::Root, 1.42, label, mark,
                    icon, false, false, false, false, 0.0, false, 1.0, |_| false);
            });
            out.textures_delta.clear();
            assert!(out.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(t)
                if t.galley.job.text == label)));
            assert_eq!(out.shapes.iter().any(|s| matches!(&s.shape, Shape::Circle(c)
                if c.fill == SpPalette::BATTERY_LOW_YELLOW)), expected);
            assert_eq!(out.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(t)
                if t.galley.job.text == "!")), expected);
            assert!(!out.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(t)
                if t.galley.job.text == "105" || t.galley.job.text == "7")));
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
                && (r.rect.width() - 11.0).abs() < 0.01
                && (r.rect.right() - (row.left() + 5.0)).abs() < 0.01
                && (r.rect.height() - 26.5).abs() < 0.01
                && (r.rect.center().y - row.center().y).abs() < 0.01
                && r.corner_radius == CornerRadius::same(6)
                && (s.clip_rect.left() - row.left()).abs() < 0.01)));
        assert!(active_out.shapes.iter().any(|s| matches!(&s.shape, Shape::Mesh(_))));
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

        // 3. All 8 permanent Left Main Menu icons render as crisp vector shapes (zero Phosphor text fallback).
        let all_icons = [
            icons::HOUSE,
            icons::BOOKS,
            icons::STORE,
            icons::USERS,
            icons::IMAGE,
            icons::DOWNLOAD,
            icons::GEAR,
            icons::POWER,
        ];
        for (idx, glyph) in all_icons.into_iter().enumerate() {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_main_menu_row_face(
                    ui.painter(), row, MenuPane::Root, 1.0, "Item", "", glyph,
                    false, idx == 0, false, idx == 0, 0.0, false, if idx == 0 { 1.1 } else { 1.0 }, |_| false,
                );
            });
            out.textures_delta.clear();
            assert!(
                !out.shapes.iter().any(|s| matches!(&s.shape,
                    Shape::Text(t) if t.galley.job.text == glyph)),
                "icon {idx} unexpectedly fell back to Phosphor text glyph"
            );
            assert!(
                out.shapes.iter().any(|s| matches!(&s.shape,
                    Shape::Rect(r) if r.rect == row && r.corner_radius == CornerRadius::ZERO
                        && r.fill == SpPalette::GREYNEUTRAL_2)),
                "root row {idx} must paint flush #0E141B base"
            );
        }

        // 4. RunningControls pane retains rounded focus highlight without flush Root base overwrite.
        let mut running_out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_main_menu_row_face(
                ui.painter(), row, MenuPane::RunningControls, 1.0, "Resume", "", icons::HOUSE,
                false, false, false, true, 0.0, false, 1.0, |_| false,
            );
        });
        running_out.textures_delta.clear();
        assert!(running_out.shapes.iter().any(|s| matches!(&s.shape,
            Shape::Rect(r) if r.rect == row && r.corner_radius == CornerRadius::same(8))));
        assert!(!running_out.shapes.iter().any(|s| matches!(&s.shape,
            Shape::Rect(r) if r.rect == row && r.fill == SpPalette::GREYNEUTRAL_2)));

        // 5. Exposed backdrop rect helper clips strictly right of the panel.
        let bounds = Rect::from_min_max(pos2(0.0, 57.0), pos2(1920.0, 1021.0));
        assert_eq!(
            launcher_exposed_backdrop_rect(bounds, 341.0),
            Rect::from_min_max(pos2(341.0, 57.0), pos2(1920.0, 1021.0))
        );
        assert_eq!(launcher_exposed_backdrop_rect(bounds, f32::NAN), Rect::NOTHING);
    }
}
