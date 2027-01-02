//! Calibration readback visuals. Neither the software rasterizer nor this
//! painter owns a controller, a settings snapshot, focus, or write intents.

use super::{SpPalette, glyphs, paint, primitives, w};
use egui::{
    Align2, Color32, CornerRadius, Mesh, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, pos2, vec2,
};
use egui::epaint::{Vertex, WHITE_UV};
use egui::text::{LayoutJob, TextFormat};

/// Retire the last pose across an unavailable or expired observation. A
/// timestamp older than that boundary cannot revive a calibration caption.
pub(crate) fn gyro_calibration_pose_expiry(
    invalid_through: &mut Option<std::time::Instant>,
    report: Option<(std::time::Instant, std::time::Instant)>,
    now: std::time::Instant,
) -> Option<std::time::Instant> {
    let Some((observed, expires)) = report.filter(|(observed, expires)| *observed <= now && now < *expires)
    else {
        *invalid_through = Some(invalid_through.map_or(now, |previous| previous.max(now)));
        return None;
    };
    if invalid_through.is_some_and(|boundary| observed <= boundary) {
        return None;
    }
    // Keep the current packet eligible for paint-only repeats up to its
    // unchanged deadline, but do not allow an older report to replace it.
    // The same exclusive floor also retires equal stamps across a gap.
    if let Some(before_observed) = observed.checked_sub(std::time::Duration::from_nanos(1)) {
        *invalid_through = Some(invalid_through.map_or(before_observed, |old| old.max(before_observed)));
    }
    Some(expires)
}

/// Format a gyro calibration readback only during its host-verified pose
/// window. This gates presentation, not a calibration or Clear write.
pub(crate) fn gyro_calibration_readback_for_frame<T>(
    pose_expires: Option<std::time::Instant>,
    now: std::time::Instant,
    read: impl FnOnce() -> Option<T>,
) -> Option<T> {
    pose_expires.filter(|expires| now < *expires)?;
    read()
}

// ---------------------------------------------------------------------------
// Official SteamOS TB-1d-3 Calibration Concentric Deadzone & Slider Tokens
// (1353.5 × 761.5 CSS px @ DPR 1.42 → 1920 × 1080 px)
// ---------------------------------------------------------------------------

/// Outer full-deflection ring radius: `91.5 CSS px` (`130 px` @ `1.42×`).
pub(crate) const CALIBRATION_OUTER_RADIUS_CSS: f32 = 91.5;
/// Default (`10000 / 32768`) inner deadzone ring radius: `28.9 CSS px` (`41 px` @ `1.42×`).
pub(crate) const CALIBRATION_DEFAULT_DEADZONE_RADIUS_CSS: f32 = 28.9;
/// Live stick position indicator dot diameter: `10.0 CSS px` (`14.2 px` @ `1.42×`).
pub(crate) const CALIBRATION_CENTER_DOT_DIAMETER_CSS: f32 = 10.0;

pub(crate) const CALIBRATION_OUTER_FILL: Color32 = Color32::from_rgb(0x3A, 0x40, 0x4C);
pub(crate) const CALIBRATION_OUTER_STROKE: Color32 = Color32::from_rgb(0x5E, 0x67, 0x71);
pub(crate) const CALIBRATION_INNER_FILL: Color32 = Color32::from_rgb(0x57, 0x78, 0x89);
pub(crate) const CALIBRATION_INNER_STROKE: Color32 = Color32::from_rgb(0x62, 0x6B, 0x76);
pub(crate) const CALIBRATION_DOT_FILL: Color32 = Color32::from_rgb(0xE0, 0xE6, 0xEA);
pub(crate) const CALIBRATION_DOT_HALO: Color32 = Color32::from_rgb(0xB6, 0xC4, 0xCC);

pub(crate) const CALIBRATION_STAGE_X_CSS: f32 = 360.5;
pub(crate) const CALIBRATION_LEFT_STAGE_X_CSS: f32 = 341.0;
pub(crate) const CALIBRATION_RIGHT_STAGE_X_CSS: f32 = CALIBRATION_STAGE_X_CSS;
pub(crate) const CALIBRATION_STAGE_Y_CSS: f32 = 71.0;
pub(crate) const CALIBRATION_STAGE_W_CSS: f32 = 428.0;
pub(crate) const CALIBRATION_STAGE_H_CSS: f32 = 309.0;
/// Left stick center `(533.0, 182.7)` relative to Left stage `(341.0, 71.0)`.
pub(crate) const CALIBRATION_LEFT_CENTER_OFFSET_CSS: (f32, f32) = (192.0, 111.7);
/// Right stick center `(592.8, 182.7)` relative to Right stage `(360.5, 71.0)`.
pub(crate) const CALIBRATION_RIGHT_CENTER_OFFSET_CSS: (f32, f32) = (232.3, 111.7);
pub(crate) const CALIBRATION_FOOTER_H_CSS: f32 = 40.5;

pub(crate) const CALIBRATION_SLIDER_CARD_Y_CSS: f32 = 312.0;
pub(crate) const CALIBRATION_SLIDER_CARD_W_CSS: f32 = 1007.0;
pub(crate) const CALIBRATION_SLIDER_CARD_H_CSS: f32 = 100.0;
pub(crate) const CALIBRATION_SLIDER_TRACK_W_CSS: f32 = 983.0;
pub(crate) const CALIBRATION_SLIDER_TRACK_H_CSS: f32 = 6.0;
pub(crate) const CALIBRATION_SLIDER_TRACK_R_CSS: f32 = 3.0;
pub(crate) const CALIBRATION_SLIDER_THUMB_D_CSS: f32 = 24.0;
pub(crate) const CALIBRATION_DEFAULT_TRIANGLE_W_CSS: f32 = 13.4;
pub(crate) const CALIBRATION_DEFAULT_TRIANGLE_H_CSS: f32 = 5.0;
pub(crate) const CALIBRATION_DEFAULT_TRIANGLE_COLOR: Color32 = Color32::from_rgb(0x8B, 0x92, 0x9A);
pub(crate) const CALIBRATION_DEFAULT_DEADZONE_RAW: u16 = 10_000;
pub(crate) const CALIBRATION_MAX_DEADZONE_RAW: u16 = 32_768;
// The reference has a 20,000-unit rail, but Aurora's actual PadCalibration
// backend accepts 0..=0.5 (16,384 raw). This shared limit drives both the
// production pointer mapping and the painted rail: no inactive final 18%.
pub(crate) const CALIBRATION_SLIDER_MAX_RAW: u16 = CALIBRATION_MAX_DEADZONE_RAW / 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum StickCalibrationSide {
    Left,
    Right,
}

/// Convert raw Steam deadzone (`0..=32768`, default `10000`) to inner circle radius in CSS px.
/// Matches official `tb1d3.controller.cal.{linputs,rinputs}` (`10000 -> 28.9 CSS` inside `91.5 CSS`).
pub(crate) fn calibration_deadzone_radius_css(deadzone_raw: u16) -> f32 {
    if deadzone_raw == 0 {
        return 0.0;
    }
    let frac = (f32::from(deadzone_raw) / f32::from(CALIBRATION_MAX_DEADZONE_RAW)).clamp(0.0, 1.0);
    let base = frac * CALIBRATION_OUTER_RADIUS_CSS;
    const DEFAULT_BIAS: f32 = CALIBRATION_DEFAULT_DEADZONE_RADIUS_CSS
        - (CALIBRATION_DEFAULT_DEADZONE_RAW as f32 / CALIBRATION_MAX_DEADZONE_RAW as f32)
            * CALIBRATION_OUTER_RADIUS_CSS;
    (base + DEFAULT_BIAS * (frac * 4.0).min(1.0)).min(CALIBRATION_OUTER_RADIUS_CSS)
}

/// Convert normalized `PadCalibration` deadzone (`0.0..=0.50`) into raw Steam deadzone units (`0..=32768`).
pub(crate) fn calibration_deadzone_raw_from_fraction(fraction: f32) -> u16 {
    if !fraction.is_finite() || fraction <= 0.0 {
        return 0;
    }
    (fraction.clamp(0.0, 1.0) * f32::from(CALIBRATION_MAX_DEADZONE_RAW)).round() as u16
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct StickDeadzoneGaugeLayout {
    pub(crate) stage: Rect,
    pub(crate) center: Pos2,
    pub(crate) outer_radius: f32,
    pub(crate) dot_radius: f32,
    pub(crate) scale: f32,
}

impl StickDeadzoneGaugeLayout {
    pub(crate) fn compute(stage: Rect, side: StickCalibrationSide, scale: f32) -> Self {
        let s = primitives::sanitize_scale(scale);
        let (ox, oy) = match side {
            StickCalibrationSide::Left => CALIBRATION_LEFT_CENTER_OFFSET_CSS,
            StickCalibrationSide::Right => CALIBRATION_RIGHT_CENTER_OFFSET_CSS,
        };
        let fit = if stage.is_finite() && stage.is_positive() {
            (stage.width() / CALIBRATION_STAGE_W_CSS)
                .min(stage.height() / CALIBRATION_STAGE_H_CSS).min(s).max(0.0)
        } else { 0.0 };
        let center = pos2(stage.left() + ox * fit, stage.top() + oy * fit);
        Self {
            stage,
            center,
            outer_radius: CALIBRATION_OUTER_RADIUS_CSS * fit,
            dot_radius: (CALIBRATION_CENTER_DOT_DIAMETER_CSS * 0.5) * fit,
            scale: fit,
        }
    }

    pub(crate) fn inner_radius(&self, deadzone_raw: u16) -> f32 {
        calibration_deadzone_radius_css(deadzone_raw) * self.scale
    }
}

/// Paint a horizontal gradient strip using a vertex-colored `egui::Mesh`.
fn paint_h_grad_rect(p: &Painter, rect: Rect, left_col: Color32, right_col: Color32) {
    if !rect.is_positive() {
        return;
    }
    let mut mesh = Mesh::default();
    mesh.vertices = vec![
        Vertex { pos: rect.left_top(), uv: WHITE_UV, color: left_col },
        Vertex { pos: rect.right_top(), uv: WHITE_UV, color: right_col },
        Vertex { pos: rect.right_bottom(), uv: WHITE_UV, color: right_col },
        Vertex { pos: rect.left_bottom(), uv: WHITE_UV, color: left_col },
    ];
    mesh.indices = vec![0, 1, 2, 0, 2, 3];
    p.add(Shape::mesh(mesh));
}

/// Paint the translucent 40 CSS context header with the smooth `#151619 -> #0D0E10`
/// transition across `x = 135..401 CSS` matching SteamOS `PagedSettingsDialog`.
fn paint_calibration_header_bar(p: &Painter, view: Rect, header: Rect, title: &str, s: f32) {
    let left_col = Color32::from_rgb(0x15, 0x16, 0x19);
    let right_col = Color32::from_rgb(0x0D, 0x0E, 0x10);
    let x_a = (view.left() + 135.0 * s).clamp(header.left(), header.right());
    let x_b = (view.left() + 401.0 * s).clamp(x_a, header.right());
    p.rect_filled(Rect::from_min_max(header.min, pos2(x_a, header.bottom())), CornerRadius::ZERO, left_col);
    paint_h_grad_rect(p, Rect::from_min_max(pos2(x_a, header.top()), pos2(x_b, header.bottom())), left_col, right_col);
    p.rect_filled(Rect::from_min_max(pos2(x_b, header.top()), header.max), CornerRadius::ZERO, right_col);
    let pad = (38.0 * s).min(header.width() * 0.15);
    let width = (header.width() - 2.0 * pad).max(1.0);
    let x = header.left() + pad;
    let font = w::font_medium(16.0 * s);
    let ink = SpPalette::FIELD_LABEL;
    if paint::text_width(p, title, font.clone()) <= width {
        paint::line(p, pos2(x, header.center().y - 0.8 * s), Align2::LEFT_CENTER, title, font, ink, width);
    } else {
        // Narrow translated titles may need two rows at higher UI scales.
        // Keep the original single line on the reference geometry.
        let slot = Rect::from_min_max(pos2(x, header.top() + 3.0 * s),
            pos2(header.right() - pad, header.bottom() - 3.0 * s));
        paint_cal_text_box(p, slot, Align2::LEFT_CENTER, title, font, ink);
    }
}

/// Paint the smooth `#151619 -> #0D0E10` translucent 40.5 CSS footer backdrop across
/// `x = 135..401 CSS` with its 1px `rgba(255,255,255,0.05)` top separator hairline,
/// matching SteamOS `PagedSettingsDialog` footer blur transition.
fn paint_calibration_footer_backdrop(p: &Painter, view: Rect, s: f32) {
    let ftr = Rect::from_min_max(pos2(view.left(), view.bottom() - CALIBRATION_FOOTER_H_CSS * s), view.max);
    let left_col = Color32::from_rgb(0x15, 0x16, 0x19);
    let right_col = Color32::from_rgb(0x0D, 0x0E, 0x10);
    let x_a = (view.left() + 135.0 * s).clamp(ftr.left(), ftr.right());
    let x_b = (view.left() + 401.0 * s).clamp(x_a, ftr.right());
    p.rect_filled(Rect::from_min_max(ftr.min, pos2(x_a, ftr.bottom())), CornerRadius::ZERO, left_col);
    paint_h_grad_rect(p, Rect::from_min_max(pos2(x_a, ftr.top()), pos2(x_b, ftr.bottom())), left_col, right_col);
    p.rect_filled(Rect::from_min_max(pos2(x_b, ftr.top()), ftr.max), CornerRadius::ZERO, right_col);
    let top_line = Rect::from_min_size(ftr.min, vec2(ftr.width(), (0.71 * s).max(0.7)));
    p.rect_filled(top_line, CornerRadius::ZERO, Color32::from_rgba_unmultiplied(255, 255, 255, 13));
}

/// Paint a crisp circular face/guide footer badge respecting dynamic `GlyphFamily`.
fn paint_cal_footer_glyph(
    p: &Painter,
    rect: Rect,
    glyph: glyphs::SteamGlyph,
    family: paint::GlyphFamily,
    s: f32,
) {
    let c = rect.center();
    let r = rect.width().min(rect.height()) * 0.435;
    match (family, glyph) {
        (paint::GlyphFamily::SteamDeck, glyphs::SteamGlyph::XboxGuide | glyphs::SteamGlyph::Steam) => {
            let _ = glyphs::paint_home_deck_badge(p, rect, glyphs::SteamGlyph::XboxGuide, s);
        }
        (paint::GlyphFamily::SteamDeck, glyphs::SteamGlyph::FaceConfirm | glyphs::SteamGlyph::FaceBack) => {
            let _ = glyphs::paint_home_deck_badge(p, rect, glyph, s);
        }
        (paint::GlyphFamily::Xbox, glyphs::SteamGlyph::FaceConfirm | glyphs::SteamGlyph::FaceBack) => {
            let (fill, ch) = if glyph == glyphs::SteamGlyph::FaceConfirm {
                (SpPalette::PLAY_GREEN, "A")
            } else {
                (SpPalette::DANGER, "B")
            };
            p.circle_filled(c, r, fill);
            paint::line(p, c, Align2::CENTER_CENTER, ch, w::font_bold(12.5 * s), SpPalette::FOCUS_INK, rect.width());
        }
        _ => {
            let style = if family == paint::GlyphFamily::Xbox {
                glyphs::GlyphStyle::OdinFooterLight
            } else {
                glyphs::GlyphStyle::FooterLight
            };
            glyphs::paint_glyph(p, rect, glyph, family, style, s);
        }
    }
}

/// Paint the shared dynamic `GlyphFamily` prompts inside the `40.5 CSS` footer bar.
pub(crate) fn paint_calibration_footer_prompts(
    p: &Painter,
    view: Rect,
    scale: f32,
    family: paint::GlyphFamily,
    menu_label: &str,
    select_label: &str,
    back_label: &str,
) {
    if !primitives::rect_is_finite(view) || !view.is_positive() { return; }
    let s = primitives::sanitize_scale(scale);
    let bar_h = (CALIBRATION_FOOTER_H_CSS * s).min(view.height());
    let bar = Rect::from_min_max(pos2(view.left(), view.bottom() - bar_h), view.max);

    let clipped = p.with_clip_rect(p.clip_rect().intersect(bar));
    let p = &clipped;
    let g_size = 25.0 * s;
    let cy = bar.top() + 20.5 * s;
    let label_job = |text: &str| {
        let mut job = LayoutJob::default();
        job.append(
            &text.to_uppercase(),
            0.0,
            TextFormat {
                font_id: w::font_bold(12.0 * s),
                extra_letter_spacing: 0.5 * s,
                color: SpPalette::HIGH_EMPHASIS,
                ..Default::default()
            },
        );
        p.layout_job(job)
    };

    let guide = match family {
        paint::GlyphFamily::Keyboard => glyphs::SteamGlyph::KeyCap("Tab"),
        paint::GlyphFamily::PlayStation | paint::GlyphFamily::Nintendo => glyphs::SteamGlyph::Steam,
        paint::GlyphFamily::SteamDeck | paint::GlyphFamily::Xbox => glyphs::SteamGlyph::XboxGuide,
    };
    let entries=[(guide,menu_label),(glyphs::SteamGlyph::FaceConfirm,select_label),
        (glyphs::SteamGlyph::FaceBack,back_label)];
    let count=entries.iter().filter(|(_,label)|!label.is_empty()).count();
    let required=entries.iter().filter(|(_,label)|!label.is_empty())
        .map(|(_,label)|g_size+8.0*s+label_job(label).size().x).sum::<f32>()
        +16.0*s*count.saturating_sub(1) as f32+62.0*s;
    if (required > bar.width() || bar.height() < CALIBRATION_FOOTER_H_CSS * s) && count > 0 {
        // Each glyph and its translated text stay inside one nonoverlapping
        // footer slot, rather than left and right groups crossing at 150%.
        let pad=(8.0*s).min(bar.width()*0.04);
        let width=((bar.width()-2.0*pad)/count as f32).max(0.0);
        let mut index=0;
        for (glyph,label) in entries {
            if label.is_empty(){continue;}
            let slot=Rect::from_min_size(pos2(bar.left()+pad+width*index as f32,bar.top()),vec2(width,bar.height()));
            index+=1;
            let g=g_size.min(slot.width()*0.26).min(slot.height());
            if g<=0.0{continue;}
            let rect=Rect::from_center_size(pos2(slot.left()+g*0.5,slot.center().y),vec2(g,g));
            let bounded=p.with_clip_rect(p.clip_rect().intersect(slot));
            paint_cal_footer_glyph(&bounded,rect,glyph,family,s);
            let label_rect=Rect::from_min_max(pos2(rect.right()+3.0*s,slot.top()+2.0*s),
                pos2(slot.right()-3.0*s,slot.bottom()-2.0*s));
            paint_cal_text_box(&bounded,label_rect,Align2::LEFT_CENTER,&label.to_uppercase(),
                w::font_bold(12.0*s),SpPalette::HIGH_EMPHASIS);
        }
        return;
    }
    if !menu_label.is_empty() {
        let g_rect = Rect::from_center_size(pos2(view.left() + 31.0 * s + g_size * 0.5, cy), vec2(g_size, g_size));
        paint_cal_footer_glyph(p, g_rect, guide, family, s);
        let gal = label_job(menu_label);
        let pos = Align2::LEFT_CENTER.anchor_size(pos2(g_rect.right() + 8.0 * s, cy), gal.size()).min;
        p.galley(pos, gal, SpPalette::HIGH_EMPHASIS);
    }

    let mut rx = view.right() - 31.0 * s;
    for (glyph, label) in [
        (glyphs::SteamGlyph::FaceBack, back_label),
        (glyphs::SteamGlyph::FaceConfirm, select_label),
    ] {
        if label.is_empty() {
            continue;
        }
        let gal = label_job(label);
        let tw = gal.size().x;
        let pos = Align2::RIGHT_CENTER.anchor_size(pos2(rx, cy), gal.size()).min;
        p.galley(pos, gal, SpPalette::HIGH_EMPHASIS);
        rx -= tw + 8.0 * s + g_size;
        let g_rect = Rect::from_min_size(pos2(rx, cy - g_size * 0.5), vec2(g_size, g_size));
        paint_cal_footer_glyph(p, g_rect, glyph, family, s);
        rx -= 16.0 * s;
    }
}

/// Paint the official SteamOS Calibration concentric deadzone visualizer:
/// partial controller dark-body silhouette + wireframe backdrop + outer `R=91.5 CSS #3A404C`
/// (`#5E6771` stroke) + inner `R=28.9 CSS #577889` (`#606E7A` stroke) + live `10 CSS #E0E6EA` dot.
pub(crate) fn paint_stick_deadzone_gauge(
    p: &Painter,
    gauge: &StickDeadzoneGaugeLayout,
    side: StickCalibrationSide,
    deadzone_raw: u16,
    stick_xy: (f32, f32),
) {
    if !primitives::rect_is_finite(gauge.stage) || !gauge.stage.is_positive()
        || gauge.scale<=0.0 {
        return;
    }
    let s = gauge.scale;
    let p = p.with_clip_rect(p.clip_rect().intersect(gauge.stage));

    // Partial top-half controller silhouette with `#0E141B` dark interior smoothly fading into
    // `#1A1C21` toward the bottom and inner edge (pure vector mesh, zero external textures).
    let cx = gauge.center.x;
    let cy = gauge.center.y;
    let sign = match side {
        StickCalibrationSide::Left => 1.0_f32,
        StickCalibrationSide::Right => -1.0_f32,
    };
    let pt = |dx_css: f32, dy_css: f32| pos2(cx + sign * dx_css * s, cy + dy_css * s);

    // Outer edge of the partial controller body (measured from SteamOS LInputs/RInputs)
    let outer_edge: [(f32, f32); 18] = [
        (-183.0, 82.1),
        (-180.2, 65.2),
        (-176.0, 48.3),
        (-171.7, 31.4),
        (-166.8, 14.5),
        (-161.9, -2.4),
        (-156.9, -19.3),
        (-151.3, -36.2),
        (-145.7, -53.1),
        (-137.9, -70.0),
        (-132.3, -78.5),
        (-123.1, -86.9),
        (-118.2, -95.4),
        (-102.0, -104.9),
        (-85.1, -110.2),
        (-68.2, -111.2),
        (-34.4, -109.1),
        (215.0, -109.1),
    ];
    let body_dark = Color32::from_rgb(0x0D, 0x13, 0x1B); // exact measured #0D131B interior

    // Smooth vertically + horizontally fading dark controller body fill (matches full dark
    // interior down to dy=+45, smooth vertical fade dy=+45..+94, and horizontal fade dx=+100..+232).
    let rows_y: [(f32, u8); 9] = [
        (-109.1, 255),
        (-95.4, 255),
        (-70.0, 255),
        (-19.3, 255),
        (45.0, 245),
        (60.0, 185),
        (72.0, 115),
        (84.0, 38),
        (94.0, 0),
    ];
    let left_x_at_y = |y: f32| -> f32 {
        if y <= -95.4 {
            -90.0 + (y + 109.1) * (-28.2 / 13.7)
        } else if y <= -86.9 {
            -118.2 + (y + 95.4) * (-4.9 / 8.5)
        } else if y <= -70.0 {
            -123.1 + (y + 86.9) * (-14.8 / 16.9)
        } else if y <= 14.5 {
            -137.9 + (y + 70.0) * (-28.9 / 84.5)
        } else {
            -166.8 + (y - 14.5) * (-19.0 / 79.5)
        }
    };
    let mut body_mesh = Mesh::default();
    let cols_x: [(f32, f32); 7] = [
        (0.0, 1.0),
        (0.36, 1.0),
        (0.62, 0.96),
        (0.74, 0.72),
        (0.84, 0.36),
        (0.93, 0.08),
        (1.0, 0.0),
    ];
    let right_x_far = 232.0_f32;
    for &(y_css, row_a) in &rows_y {
        let lx = left_x_at_y(y_css);
        for &(t, col_a) in &cols_x {
            let x_css = lx + (right_x_far - lx) * t;
            let a = (f32::from(row_a) * col_a).round().clamp(0.0, 255.0) as u8;
            let col = Color32::from_rgba_unmultiplied(body_dark.r(), body_dark.g(), body_dark.b(), a);
            body_mesh.vertices.push(Vertex { pos: pt(x_css, y_css), uv: WHITE_UV, color: col });
        }
    }
    let nc = cols_x.len() as u32;
    for r in 0..(rows_y.len() - 1) as u32 {
        for c in 0..(nc - 1) {
            let i0 = r * nc + c;
            let i1 = i0 + 1;
            let i2 = i0 + nc;
            let i3 = i2 + 1;
            body_mesh.indices.extend_from_slice(&[i0, i1, i3, i0, i3, i2]);
        }
    }
    p.add(Shape::mesh(body_mesh));

    // Crisp fading controller wireframe contours (`#5E6771` outer, softer inside)
    let wire_main = Stroke::new((1.6 * s).clamp(1.0, 2.5), Color32::from_rgba_unmultiplied(0x6B, 0x74, 0x7E, 210));
    let wire_mid = Stroke::new((1.3 * s).clamp(1.0, 2.1), Color32::from_rgba_unmultiplied(0x5E, 0x67, 0x71, 155));
    let wire_soft = Stroke::new((1.15 * s).clamp(1.0, 1.9), Color32::from_rgba_unmultiplied(0x56, 0x5E, 0x68, 95));

    // Top shoulder bumper & main outer curve
    let contour_pts: Vec<Pos2> = outer_edge.iter().map(|&(dx, dy)| pt(dx, dy)).collect();
    p.add(Shape::line(contour_pts, wire_main));
    let bumper_pts = vec![
        pt(-118.9, -91.6),
        pt(-102.0, -96.4),
        pt(-85.1, -101.4),
        pt(-68.2, -104.2),
        pt(-51.3, -107.7),
    ];
    p.add(Shape::line(bumper_pts, wire_mid));

    // Exact measured hardware details (12-vertex D-pad cross / ABXY, center Guide circle, LED,
    // Menu/View pill, and opposite analog stick concentric rings).
    match side {
        StickCalibrationSide::Left => {
            let (dx, dy) = (-113.5_f32, -39.0_f32);
            let ax = 34.5_f32;
            let ay = 40.5_f32;
            let t = 14.2_f32;
            let cross = vec![
                pt(dx - t, dy - ay), pt(dx + t, dy - ay),
                pt(dx + t, dy - t), pt(dx + ax, dy - t),
                pt(dx + ax, dy + t), pt(dx + t, dy + t),
                pt(dx + t, dy + ay), pt(dx - t, dy + ay),
                pt(dx - t, dy + t), pt(dx - ax, dy + t),
                pt(dx - ax, dy - t), pt(dx - t, dy - t),
            ];
            p.add(Shape::closed_line(cross, wire_mid));
            p.circle_stroke(pt(81.4, -38.7), 21.0 * s, wire_mid);
            p.circle_stroke(pt(81.4, -76.7), 3.1 * s, wire_mid);
            let menu_pill = Rect::from_center_size(pt(181.1, -76.7), vec2(38.0 * s, 14.8 * s));
            p.rect_stroke(menu_pill, primitives::corner_radius(7.4 * s), wire_mid, StrokeKind::Inside);
            let opp = pt(158.5, 0.4);
            p.circle_stroke(opp, 33.8 * s, wire_soft);
            p.circle_stroke(opp, 25.7 * s, wire_mid);
        }
        StickCalibrationSide::Right => {
            let fr = 16.0 * s;
            for &(dx, dy) in &[(-97.0, -61.2), (-129.7, -35.9), (-94.2, -1.7), (-71.6, -31.6)] {
                p.circle_stroke(pt(dx, dy), fr, wire_mid);
            }
            p.circle_stroke(pt(81.2, -38.7), 21.0 * s, wire_mid);
            p.circle_stroke(pt(81.9, -76.7), 3.1 * s, wire_mid);
            let view_pill = Rect::from_center_size(pt(180.5, -76.4), vec2(36.0 * s, 15.5 * s));
            p.rect_stroke(view_pill, primitives::corner_radius(7.7 * s), wire_mid, StrokeKind::Inside);
            let opp = pt(156.5, 0.4);
            p.circle_stroke(opp, 33.8 * s, wire_soft);
            p.circle_stroke(opp, 25.7 * s, wire_mid);
        }
    }

    // Outer full-range ring (`R = 91.5 CSS`, fill `#3A404C`, `2.55 CSS / 3.6px #5E6771` border at r=126..129px)
    let outer_sw = (2.55 * s).clamp(1.8, 3.8);
    p.circle_filled(gauge.center, gauge.outer_radius, CALIBRATION_OUTER_FILL);
    p.circle_stroke(
        gauge.center,
        (gauge.outer_radius - 1.7 * s).max(1.0),
        Stroke::new(outer_sw, CALIBRATION_OUTER_STROKE),
    );

    // Inner deadzone ring (`R = 28.9 CSS` at `10000`, fill `#577889`, `2.0 CSS #626B76` edge at r=38..40px)
    let inner_r = gauge.inner_radius(deadzone_raw);
    if inner_r > 0.5 {
        let inner_sw = (2.0 * s).clamp(1.5, 3.0);
        p.circle_filled(gauge.center, inner_r, CALIBRATION_INNER_FILL);
        p.circle_stroke(
            gauge.center,
            (inner_r - 1.5 * s).max(0.5),
            Stroke::new(inner_sw, CALIBRATION_INNER_STROKE),
        );
    }

    // Live stick bull's-eye dot (`10 CSS` diameter = `5.0 CSS` radius, `#E0E6EA` outer/core + `#B6C4CC` mid ring)
    let (mut sx, mut sy) = stick_xy;
    // A partial/nonfinite sample has no valid position. Keep measured
    // deadzone rings, not a manufactured centered stick.
    if !sx.is_finite() || !sy.is_finite() { return; }
    // Even finite sensor faults can overflow hypot and project to (0, 0).
    // Scale both components together first to preserve their direction.
    let peak = sx.abs().max(sy.abs()).max(1.0);
    sx /= peak;
    sy /= peak;
    let mag = sx.hypot(sy);
    if mag > 1.0 {
        sx /= mag;
        sy /= mag;
    }
    let travel = (gauge.outer_radius - gauge.dot_radius).max(0.0);
    let dot_pos = gauge.center + vec2(sx * travel, sy * travel);
    let dot_bounds = Rect::from_center_size(dot_pos, vec2(gauge.dot_radius * 2.0, gauge.dot_radius * 2.0));
    // A clipped marker must not look like a different measured position.
    // Do not relocate it into the clip; the backdrop remains visible.
    if !p.clip_rect().contains_rect(dot_bounds) {
        return;
    }
    p.circle_filled(dot_pos, gauge.dot_radius, CALIBRATION_DOT_FILL);
    p.circle_filled(dot_pos, gauge.dot_radius * 0.70, CALIBRATION_DOT_HALO);
    p.circle_filled(dot_pos, gauge.dot_radius * 0.42, CALIBRATION_DOT_FILL);
}

// Shape localized text into its allotted slot rather than silently cutting
// the only instruction/readback to one line. Typography stays unchanged
// when it fits; narrow boxes may wrap and only then reduce the font.
fn paint_cal_text_box(p:&Painter, rect:Rect, align:Align2, text:&str, font:egui::FontId, ink:Color32) {
    if !rect.is_finite() || !rect.is_positive() || text.is_empty(){return;}
    let shape=|size, max_rows| {
        let mut job=LayoutJob::simple(text.to_owned(),egui::FontId::new(size,font.family.clone()),ink,rect.width());
        job.halign=align.x();
        job.wrap.break_anywhere=true;
        job.wrap.max_rows=max_rows;
        job.wrap.overflow_character=Some('…');
        p.layout_job(job)
    };
    let fits=|g:&egui::Galley| g.size().y<=rect.height() && g.size().x<=rect.width()+0.5;
    let mut size=font.size;
    let mut galley=shape(size,usize::MAX);
    for _ in 0..4 {
        if fits(&galley) {break;}
        let ratio=(rect.height()/galley.size().y.max(1.0)).min(rect.width()/galley.size().x.max(1.0));
        let next=(size*ratio.sqrt()*0.96).max(font.size*0.65);
        if next>=size {break;}
        size=next;
        galley=shape(size,usize::MAX);
    }
    if !fits(&galley) {
        // Lay out only complete rows. Clipping a taller galley could
        // hide its first rows or leave a partial last row with no cue.
        let rows=galley.rows.iter().take_while(|row| row.max_y()-galley.rect.top()<=rect.height()).count();
        if rows==0 {return;}
        galley=shape(size,rows);
        if !fits(&galley) {return;}
    }
    // Anchor explicitly to each side of the same measured box.
    let at=pos2(match align.x(){egui::Align::Min=>rect.left(),egui::Align::Center=>rect.center().x,egui::Align::Max=>rect.right()},
        match align.y(){egui::Align::Min=>rect.top(),egui::Align::Center=>rect.center().y,egui::Align::Max=>rect.bottom()});
    paint::line_galley(&p.with_clip_rect(rect.intersect(p.clip_rect())),at,align,text,galley,ink);
}

fn slider_adaptive_css(width:f32,s:f32)->(f32,f32) {
    let css=width/s;
    if css < 240.0 { (48.0, 104.0) }
    else if css<300.0 { (20.0,72.0) }
    else if css<550.0 { (12.0,48.0) }
    else if css<720.0 { (0.0,24.0) }
    else { (0.0,0.0) }
}

/// Shared layout in logical points. Input must not treat the label and
/// description rows of the calibration card as part of this control.
#[derive(Clone, Copy)]
pub(crate) struct CalibrationSliderRail {
    pub(crate) track: Rect,
    pub(crate) thumb_radius: f32,
    pad: f32,
    extra_track: f32,
}

impl CalibrationSliderRail {
    pub(crate) fn new(card: Rect, scale: f32) -> Option<Self> {
        if !card.is_finite() || !card.is_positive() { return None; }
        let s = primitives::sanitize_scale(scale);
        let pad = (12.0 * s).min(card.width() * 0.25);
        let inner_w = ((card.right() - pad) - (card.left() + pad)).max(0.0);
        let (extra_track, _) = slider_adaptive_css(card.width(), s);
        let track = Rect::from_min_size(
            pos2(card.left() + pad, card.top() + (51.0 + extra_track) * s),
            vec2((CALIBRATION_SLIDER_TRACK_W_CSS * s).min(inner_w), CALIBRATION_SLIDER_TRACK_H_CSS * s),
        );
        if !track.is_finite() || !track.is_positive() { return None; }
        Some(Self { track, thumb_radius: (CALIBRATION_SLIDER_THUMB_D_CSS * 0.5 * s).min(pad), pad, extra_track })
    }

    pub(crate) fn thumb(self, raw: u16, max: u16) -> Pos2 {
        let value = (f32::from(raw) / f32::from(max.max(1))).clamp(0.0, 1.0);
        pos2(self.track.left() + self.track.width() * value, self.track.center().y)
    }

    // A horizontal target as tall as the visible thumb. Only the current
    // thumb can extend it beyond the track endpoints.
    fn band(self) -> Rect {
        Rect::from_min_max(
            pos2(self.track.left(), self.track.center().y - self.thumb_radius),
            pos2(self.track.right(), self.track.center().y + self.thumb_radius),
        )
    }

    pub(crate) fn hit_rect(self, raw: u16, max: u16) -> Rect {
        self.band().union(Rect::from_center_size(self.thumb(raw, max), vec2(2.0*self.thumb_radius, 2.0*self.thumb_radius)))
    }

    pub(crate) fn contains(self, pos: Pos2, raw: u16, max: u16, display: egui::emath::TSTransform) -> bool {
        (display * self.band()).contains(pos)
            || pos.distance(display * self.thumb(raw, max)) <= self.thumb_radius * display.scaling
    }

    pub(crate) fn raw_at(self, x: f32, max: u16) -> u16 {
        (((x - self.track.left()) / self.track.width()).clamp(0.0, 1.0) * f32::from(max)).round() as u16
    }
}

/// Paint the official `1007 × 100 CSS` Calibration deadzone slider card
/// (`983 × 6 CSS r=3` track, `24 × 24 CSS` circular thumb, `#8B929A` default triangle,
/// top-right numeric readout, and `12/16 CSS #B8BCBF` description).
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_calibration_slider_card(
    p: &Painter,
    card: Rect,
    scale: f32,
    title: &str,
    description: &str,
    deadzone_raw: u16,
    default_raw: u16,
    max_slider_raw: u16,
    focused: bool,
) -> Rect {
    let s = primitives::sanitize_scale(scale);
    let Some(rail) = CalibrationSliderRail::new(card, s) else { return Rect::NOTHING; };
    let extra_track = rail.extra_track;
    let p=p.with_clip_rect(p.clip_rect().intersect(card));
    let p=&p;
    let bg = if focused { SpPalette::SETTINGS_FOCUS_END } else { SpPalette::GREYNEUTRAL_6 };
    p.rect_filled(card, primitives::corner_radius(2.0 * s), bg);

    let pad = rail.pad;
    let inner_left = card.left() + pad;
    let inner_right = card.right() - pad;
    let label_ink = if focused { SpPalette::HIGH_EMPHASIS } else { SpPalette::FIELD_LABEL };

    // Top header row: label left, numeric readout right (`y = card.top + 12 CSS`)
    let readout = deadzone_raw.to_string();
    // The host can cover the top-right 132 CSS with an unavailable badge.
    // On very narrow panes keep the entire heading below that row.
    let stacked = card.width() < 240.0 * s;
    let title_rect = Rect::from_min_max(
        pos2(inner_left, card.top() + if stacked { 37.0 } else { 10.8 } * s),
        pos2(if stacked { inner_right } else { inner_right - 124.0 * s },
            card.top() + (35.0 + extra_track) * s),
    );
    let value_rect = Rect::from_min_max(
        pos2((inner_right - 72.0 * s).max(inner_left), card.top() + 12.5 * s),
        pos2(inner_right, card.top() + 35.0 * s),
    );
    paint_cal_text_box(p, title_rect, Align2::LEFT_TOP, title, w::font(16.0 * s), label_ink);
    paint_cal_text_box(p, value_rect, Align2::RIGHT_TOP, &readout, w::font(16.0 * s), label_ink);

    // Full-width slider track (`983 × 6 CSS`, `r = 3 CSS`, `y = card.top + 51 CSS`)
    let track = rail.track;
    let track_h = track.height();
    let track_cr = primitives::corner_radius(CALIBRATION_SLIDER_TRACK_R_CSS * s);
    let max_raw = f32::from(max_slider_raw.max(1));
    let frac = (f32::from(deadzone_raw) / max_raw).clamp(0.0, 1.0);
    let default_frac = (f32::from(default_raw) / max_raw).clamp(0.0, 1.0);

    p.rect_filled(track, track_cr, SpPalette::SLIDER_TRACK_UNFILLED);
    let fill_w = track.width() * frac;
    if fill_w > 0.5 {
        p.rect_filled(Rect::from_min_size(track.min, vec2(fill_w, track_h)), track_cr, SpPalette::BLUE_8);
    }

    // Default-value inverted triangle (`13.4 × 5.0 CSS #8B929A`) directly above default tick
    let tri_w = (CALIBRATION_DEFAULT_TRIANGLE_W_CSS * s).min(2.0 * pad);
    let tri_h = CALIBRATION_DEFAULT_TRIANGLE_H_CSS * s;
    let def_x = track.left() + track.width() * default_frac;
    let tri_tip_y = track.center().y - 13.2 * s;
    let triangle = vec![
        pos2(def_x - tri_w * 0.5, tri_tip_y - tri_h),
        pos2(def_x + tri_w * 0.5, tri_tip_y - tri_h),
        pos2(def_x, tri_tip_y),
    ];
    p.add(Shape::convex_polygon(triangle, CALIBRATION_DEFAULT_TRIANGLE_COLOR, Stroke::NONE));

    // Circular handle (`24 × 24 CSS`, `#FFFFFF`, `0 0 5px rgba(0,0,0,0.35)` rim)
    let thumb_r = rail.thumb_radius;
    let thumb_center = rail.thumb(deadzone_raw, max_slider_raw);
    p.circle_filled(thumb_center, thumb_r + 0.6 * s, SpPalette::SHADOW_SUBTLE);
    p.circle_filled(thumb_center, thumb_r, SpPalette::FOCUS_BG);

    // Description text (`12/16 CSS #B8BCBF` at `y = card.top + 71.25 CSS`, lands on exact golden y=547..563px)
    if !description.is_empty() {
        let slot=Rect::from_min_max(pos2(inner_left,card.top()+(71.25+extra_track)*s),
            pos2(inner_right,card.bottom()-5.0*s));
        paint_cal_text_box(p,slot,Align2::LEFT_TOP,description,w::font(12.0*s),SpPalette::GREYNEUTRAL_12);
    }
    track
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CalibrationPageLayout {
    pub(crate) view: Rect,
    pub(crate) scale: f32,
    pub(crate) header: Rect,
    pub(crate) rail: Rect,
    pub(crate) pane: Rect,
    pub(crate) stage: Rect,
    pub(crate) slider_card: Rect,
}

impl CalibrationPageLayout {
    pub(crate) fn compute(view: Rect, scale: f32) -> Self {
        Self::compute_for_side(view, StickCalibrationSide::Right, scale)
    }

    pub(crate) fn compute_for_side(view: Rect, side: StickCalibrationSide, scale: f32) -> Self {
        let s = primitives::sanitize_scale(scale);
        if !view.is_finite() || !view.is_positive() {
            return Self{view,scale:s,header:Rect::ZERO,rail:Rect::ZERO,pane:Rect::ZERO,
                stage:Rect::ZERO,slider_card:Rect::ZERO};
        }
        let rail_w = (view.width() * 0.20)
            .max(240.0 * s)
            .min(270.5 * s)
            .min(view.width() * 0.34);
        let split_x = view.left() + rail_w;
        let rail = Rect::from_min_max(view.min, pos2(split_x, view.bottom()));
        let pane = Rect::from_min_max(pos2(split_x, view.top()), view.max);
        let pad_x = (38.0 * s).min(pane.width() * 0.15);
        let max_fit_w = (pane.width() - pad_x - (pad_x - 1.5 * s).max(0.0)).max(0.0);
        let card_w = (CALIBRATION_SLIDER_CARD_W_CSS * s).min(max_fit_w);
        let content_x = pane.left() + pad_x;
        let stage_x_css = match side {
            StickCalibrationSide::Left => CALIBRATION_LEFT_STAGE_X_CSS,
            StickCalibrationSide::Right => CALIBRATION_RIGHT_STAGE_X_CSS,
        };
        // Constrain the *origin and extent*, not just the extent. At 150%
        // with a narrow pane, fixed reference x can otherwise put the entire
        // right stick circle outside the viewport despite its own clip.
        let stage_pad=(12.0*s).min(pane.width()*0.12);
        let stage_w=(CALIBRATION_STAGE_W_CSS*s).min((pane.width()-2.0*stage_pad).max(0.0));
        let min_x=pane.left()+stage_pad;
        let max_x=(pane.right()-stage_pad-stage_w).max(min_x);
        let stage_x=(view.left()+stage_x_css*s).clamp(min_x,max_x);
        let stage=Rect::from_min_size(pos2(stage_x,view.top()+CALIBRATION_STAGE_Y_CSS*s),
            vec2(stage_w,CALIBRATION_STAGE_H_CSS*s));
        let (_,extra_card)=slider_adaptive_css(card_w,s);
        let slider_card = Rect::from_min_size(
            pos2(content_x, view.top() + CALIBRATION_SLIDER_CARD_Y_CSS * s),
            vec2(card_w, (CALIBRATION_SLIDER_CARD_H_CSS+extra_card)*s),
        );
        Self {
            view,
            scale: s,
            header: Rect::from_min_size(view.min, vec2(view.width(), 40.0 * s)),
            rail,
            pane,
            stage,
            slider_card,
        }
    }

    pub(crate) fn tab_rect(&self, index: usize) -> Rect {
        let s = self.scale;
        let h = 42.0 * s;
        Rect::from_min_size(
            pos2(self.rail.left(), self.view.top() + 40.0 * s + index as f32 * h),
            vec2(self.rail.width(), h),
        )
    }
}

/// Paint the full 1:1 SteamOS Calibration page (`LInputs` / `RInputs`) matching
/// `tb1d3.controller.cal.{linputs,rinputs}.png`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_calibration_page(
    p: &Painter,
    view: Rect,
    scale: f32,
    header_title: &str,
    active_side: StickCalibrationSide,
    rail_focused: bool,
    slider_focused: bool,
    tab_labels: &[&str],
    deadzone_raw: u16,
    stick_xy: (f32, f32),
    slider_title: &str,
    slider_desc: &str,
) -> (CalibrationPageLayout, StickDeadzoneGaugeLayout) {
    let layout = if active_side == StickCalibrationSide::Right {
        CalibrationPageLayout::compute(view, scale)
    } else {
        CalibrationPageLayout::compute_for_side(view, active_side, scale)
    };
    let s = layout.scale;
    let gauge = StickDeadzoneGaugeLayout::compute(layout.stage, active_side, s);
    if !primitives::rect_is_finite(view) {
        return (layout, gauge);
    }
    let p = p.with_clip_rect(p.clip_rect().intersect(view));
    p.rect_filled(layout.rail, CornerRadius::ZERO, SpPalette::PROPERTIES_NAV_BG);
    p.rect_filled(layout.pane, CornerRadius::ZERO, SpPalette::PROPERTIES_CONTENT_BG);

    // 40 CSS translucent header overlay with smooth `#151619 -> #0D0E10` transition
    paint_calibration_header_bar(&p, view, layout.header, header_title, s);

    let active_idx = match active_side {
        StickCalibrationSide::Left => 0,
        StickCalibrationSide::Right => 1,
    };
    let bar_w = (1.41 * s).max(1.0);
    for (idx, &label) in tab_labels.iter().enumerate() {
        let row = layout.tab_rect(idx);
        let active = idx == active_idx;
        if active {
            let grad_start = if rail_focused {
                SpPalette::ACTIVE_TAB_BLUE_40
            } else {
                SpPalette::ACTIVE_TAB_BLUE_22
            };
            let grad_area = Rect::from_min_max(row.min + vec2(if rail_focused { bar_w } else { 0.0 }, 0.0), row.max);
            w::gradient(&p, grad_area, grad_start, Color32::TRANSPARENT, true);
            if rail_focused {
                p.rect_filled(
                    Rect::from_min_size(row.min, vec2(bar_w, row.height())),
                    CornerRadius::ZERO,
                    SpPalette::BLUE_8,
                );
            }
        }
        let ink = if active { SpPalette::HIGH_EMPHASIS } else { SpPalette::GREYNEUTRAL_12 };
        let inset = (if active { 30.0 } else { 32.5 } * s).min(row.width() * 0.15);
        let label_x = row.left() + inset;
        let tab_font = if active { w::font(17.4 * s) } else { w::font(16.0 * s) };
        let label_rect = Rect::from_min_max(
            pos2(label_x, row.top()),
            pos2(row.right() - (16.0 * s).min(row.width() * 0.08), row.bottom() - 2.8 * s),
        );
        paint_cal_text_box(&p, label_rect, Align2::LEFT_CENTER, label, tab_font, ink);
    }

    paint_stick_deadzone_gauge(&p, &gauge, active_side, deadzone_raw, stick_xy);
    if !stick_xy.0.is_finite() || !stick_xy.1.is_finite() {
        paint_missing_stick_notice(&p, &layout, &gauge, i18n::t!("No live stick sample"));
    }
    paint_calibration_slider_card(
        &p,
        layout.slider_card,
        s,
        slider_title,
        slider_desc,
        deadzone_raw,
        // The official screenshot's marker documents its own 10,000 raw
        // default. Production marks Aurora's actual reset/default fraction.
        calibration_deadzone_raw_from_fraction(match active_side {
            StickCalibrationSide::Left => client::PadCalibration::default().left_deadzone,
            StickCalibrationSide::Right => client::PadCalibration::default().right_deadzone,
        }),
        CALIBRATION_SLIDER_MAX_RAW,
        slider_focused,
    );

    // 41.5 CSS translucent footer strip with smooth `#151619 -> #0D0E10` transition
    paint_calibration_footer_backdrop(&p, view, s);

    (layout, gauge)
}

// Keep the no-sample explanation after the real rings and before the slider.
// A wider localized label may wrap in this slot without masking either.
fn paint_missing_stick_notice(
    p: &Painter, layout: &CalibrationPageLayout, gauge: &StickDeadzoneGaugeLayout, text: &str,
) {
    let s = layout.scale;
    let pad = (11.0 * s).min(gauge.stage.width() * 0.08);
    let top = gauge.center.y + gauge.outer_radius + 4.0 * s;
    let bottom = (top + 42.0 * s).min(gauge.stage.bottom()).min(layout.slider_card.top() - 6.0 * s);
    let slot = Rect::from_min_max(pos2(gauge.stage.left() + pad, top),
        pos2(gauge.stage.right() - pad, bottom));
    paint_cal_text_box(p, slot, Align2::CENTER_CENTER, text, w::font_medium(14.0 * s), SpPalette::GREYNEUTRAL_12);
}

// The existing global readback remains distinct. TC-7 deep screens share
// this paint-only bridge after their host proves the provider scope.
#[path = "controller_deep_bridge.rs"]
pub(crate) mod controller_deep_bridge;

pub(crate) struct CalibrationReadbackLayout {
    pub(crate) back: Rect,
    view: Rect,
    left: f32,
    width: f32,
    top: f32,
    scale: f32,
    rows_top: f32,
    row_h: f32,
    compact: bool,
}

impl CalibrationReadbackLayout {
    pub(crate) fn new(view: Rect, top: f32, scale: f32) -> Self {
        let width = (view.width() * 0.90).min(800.0 * scale);
        let left = view.center().x - width * 0.5;
        let back = Rect::from_min_size(
            pos2(left, top + 78.0 * scale),
            vec2(
                width.min(220.0 * scale),
                (40.0 * scale).max(paint::MIN_HIT_TARGET_PX),
            ),
        );
        let compact = width < 450.0 * scale;
        Self {
            back,
            view,
            left,
            width,
            top,
            scale,
            rows_top: back.bottom() + 10.0 * scale,
            row_h: if compact { 72.0 } else { 42.0 } * scale,
            compact,
        }
    }

    /// Passive row-only section positioned inside an existing Steam controller page,
    /// sharing the exact same row geometry, separator stroke, and compact breakpoint.
    pub(crate) fn for_section(view: Rect, left: f32, width: f32, rows_top: f32, scale: f32) -> Self {
        let compact = width < 450.0 * scale;
        Self {
            back: Rect::NOTHING,
            view,
            left,
            width,
            top: rows_top,
            scale,
            rows_top,
            row_h: if compact { 72.0 } else { 42.0 } * scale,
            compact,
        }
    }

    /// Continue painting a passive readback section directly below `row_count`
    /// already-painted rows in the same column.
    pub(crate) fn after_rows(&self, row_count: usize) -> Self {
        Self {
            back: Rect::NOTHING,
            view: self.view,
            left: self.left,
            width: self.width,
            top: self.top,
            scale: self.scale,
            rows_top: self.rows_top + row_count as f32 * self.row_h,
            row_h: self.row_h,
            compact: self.compact,
        }
    }

    pub(crate) fn paint_header(&self, p: &Painter, title: &str, scope: &str) {
        let s = self.scale;
        let p = p.with_clip_rect(p.clip_rect().intersect(self.view));
        p.rect_filled(self.view, CornerRadius::ZERO, SpPalette::PROPERTIES_CONTENT_BG);
        paint::line(
            &p,
            pos2(self.left, self.top + 16.0 * s),
            Align2::LEFT_TOP,
            title,
            w::font_bold(22.0 * s),
            SpPalette::HIGH_EMPHASIS,
            self.width,
        );
        paint::line(
            &p,
            pos2(self.left, self.top + 48.0 * s),
            Align2::LEFT_TOP,
            scope,
            w::font(14.0 * s),
            SpPalette::GREYNEUTRAL_12,
            self.width,
        );
    }

    fn row_rect(&self, index: usize) -> Rect {
        Rect::from_min_size(
            pos2(self.left, self.rows_top + index as f32 * self.row_h),
            vec2(self.width, self.row_h),
        )
    }

    /// Deep-page adapter; the host supplies current scope and immutable
    /// evidence, never an input action. Only the same shared rows painter
    /// draws a confirmed or unavailable panel. No route is opened here.
    pub(crate) fn paint_deep_rows<'a>(
        &self,
        p: &Painter,
        page: controller_deep_bridge::DeepPage,
        current: controller_deep_bridge::ReadbackScope,
        readback: Option<&'a controller_deep_bridge::PageReadback<'a>>,
        labels: &controller_deep_bridge::PanelLabels<'a>,
    ) -> f32 {
        let rows = controller_deep_bridge::project(page, current, readback);
        self.paint_rows(p, &labels.display_rows(rows))
    }

    /// The saved configuration adapter intentionally cannot paint a live
    /// calibration result or open a configurator. Share the ordinary passive
    /// row geometry, with the saved-only source qualifier in the first row.
    pub(crate) fn paint_saved_summary(
        &self,
        p: &Painter,
        summary: controller_deep_bridge::SavedSummary<'_>,
        labels: &controller_deep_bridge::SavedSummaryLabels<'_>,
    ) -> f32 {
        self.paint_rows(p, &labels.display_rows(summary))
    }

    pub(crate) fn paint_rows(&self, p: &Painter, rows: &[(&str, impl AsRef<str>)]) -> f32 {
        let s = self.scale;
        let clip = p.clip_rect().intersect(self.view);
        for (index, (name, value)) in rows.iter().enumerate() {
            let rect = self.row_rect(index);
            let row_clip = rect.intersect(clip);
            if !row_clip.is_positive() {
                continue;
            }
            let row = p.with_clip_rect(row_clip);
            let card = Rect::from_min_max(
                pos2(rect.left(), rect.top() + 1.5 * s),
                pos2(rect.right(), (rect.bottom() - 1.5 * s).max(rect.top() + 1.5 * s)),
            );
            row.rect_filled(card, primitives::corner_radius(2.0 * s), SpPalette::GREYNEUTRAL_6);
            row.line_segment(
                [rect.left_bottom(), rect.right_bottom()],
                Stroke::new(s.max(1.0), SpPalette::FIELD_SEPARATOR),
            );
            let inner=rect.shrink2(vec2((12.0*s).min(rect.width()*0.06),3.0*s));
            let (name_rect,value_rect,name_align,value_align)=if self.compact {
                (Rect::from_min_max(inner.min,pos2(inner.right(),inner.center().y)),
                 Rect::from_min_max(pos2(inner.left(),inner.center().y),inner.max),
                 Align2::LEFT_CENTER,Align2::RIGHT_CENTER)
            }else{
                let split=inner.left()+inner.width()*0.6;
                (Rect::from_min_max(inner.min,pos2(split-2.0*s,inner.bottom())),
                 Rect::from_min_max(pos2(split+2.0*s,inner.top()),inner.max),
                 Align2::LEFT_CENTER,Align2::RIGHT_CENTER)
            };
            paint_cal_text_box(&row,name_rect,name_align,name,w::font(16.0*s),SpPalette::FIELD_LABEL);
            paint_cal_text_box(&row,value_rect,value_align,value.as_ref(),w::font(16.0*s),SpPalette::GREYNEUTRAL_12);
        }

        self.rows_top + rows.len() as f32 * self.row_h - self.top + 18.0 * s
    }
}

#[cfg(test)]
mod tests {
    use crate::test_textures::FrameTextures;
    use super::*;

    #[test]
    fn deep_panel_stale_scope_paints_status_not_the_old_binding() {
        use controller_deep_bridge as bridge;
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 600.0));
        let layout = CalibrationReadbackLayout::new(view, 0.0, 1.0);
        let page = bridge::DeepPage::Configurator(bridge::ConfiguratorPage::Summary);
        let scope = bridge::ReadbackScope::Configuration {
            owner: 1, app: 42, visit: 7, revision: 8,
        };
        let current = bridge::ReadbackScope::Configuration {
            owner: 1, app: 42, visit: 7, revision: 9,
        };
        let rows = [bridge::ReadbackRow { label: "Fixture", value: bridge::ReadbackValue::Observed("Fixture entry") }];
        let snapshot = bridge::PageReadback { page, scope, rows: &rows };
        let labels = bridge::PanelLabels {
            status: "Status", empty: "Empty", missing: "Unavailable",
            stale: "Stale", unknown: "Unknown", unsupported: "Unsupported",
        };
        for (bound, expected, rejected) in [(scope, "Fixture entry", "Stale"), (current, "Stale", "Fixture entry")] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), ..Default::default()
            }, |ui| {
                layout.paint_deep_rows(ui.painter(), page, bound, Some(&snapshot), &labels);
            });
            textures.finish(&mut out);
            let text: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text()),
                _ => None,
            }).collect();
            assert!(text.contains(&expected));
            assert!(!text.contains(&rejected));
        }
    }

    fn painted_deep_rows<'a>(
        ctx: &egui::Context,
        textures: &mut FrameTextures,
        page: controller_deep_bridge::DeepPage,
        scope: controller_deep_bridge::ReadbackScope,
        snapshot: Option<&'a controller_deep_bridge::PageReadback<'a>>,
    ) -> (f32, Vec<String>) {
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 600.0));
        let layout = CalibrationReadbackLayout::new(view, 0.0, 1.0);
        let labels = controller_deep_bridge::PanelLabels {
            status: "Status",
            empty: "Empty",
            missing: "Unavailable",
            stale: "Stale",
            unknown: "Unknown",
            unsupported: "Unsupported",
        };
        let mut height = 0.0;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(view),
                ..Default::default()
            },
            |ui| height = layout.paint_deep_rows(ui.painter(), page, scope, snapshot, &labels),
        );
        textures.finish(&mut out);
        let text = out
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        (height, text)
    }

    #[test]
    fn controller_deep_readback_all_nineteen_paint_unavailable_without_provider() {
        use controller_deep_bridge::{
            CalibrationPage as K, ConfiguratorPage as C, DeepPage, ReadbackScope,
        };
        let cfg = ReadbackScope::Configuration {
            owner: 1,
            app: 42,
            visit: 7,
            revision: 9,
        };
        let pad = ReadbackScope::Device {
            owner: 1,
            app: 42,
            visit: 7,
            instance: 3,
            observation: 9,
        };
        let configurations = [
            C::Summary, C::Preview, C::ActionSets, C::Buttons, C::Dpad, C::Triggers,
            C::Sticks, C::Touchpads, C::Gyroscopes, C::VirtualMenus,
            C::ChooseConfiguration, C::ChooseCommunity,
        ];
        let calibrations = [
            K::LeftInputs, K::RightInputs, K::Trackpads, K::Gyro, K::Sensors, K::Outputs, K::Leds,
        ];
        let pages = configurations
            .into_iter()
            .map(|p| (DeepPage::Configurator(p), cfg, pad))
            .chain(
                calibrations
                    .into_iter()
                    .map(|p| (DeepPage::Calibration(p), pad, cfg)),
            );
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        for (page, valid, wrong_kind) in pages {
            let (missing_h, missing) = painted_deep_rows(&ctx, &mut textures, page, valid, None);
            assert_eq!(missing, ["Status", "Unavailable"], "{}", page.route_id());
            let rows = [controller_deep_bridge::ReadbackRow {
                label: "Do not display",
                value: controller_deep_bridge::ReadbackValue::Observed("not current"),
            }];
            let snapshot = controller_deep_bridge::PageReadback { page, scope: wrong_kind, rows: &rows };
            let (invalid_h, invalid) = painted_deep_rows(&ctx, &mut textures, page, wrong_kind, Some(&snapshot));
            assert_eq!(invalid, missing, "{}", page.route_id());
            assert_eq!(invalid_h, missing_h);
        }
    }

    #[test]
    fn m24l_gyro_readback_expires_before_looking_up_an_offset() {
        use std::time::{Duration, Instant};

        let start = Instant::now();
        let deadline = start + Duration::from_millis(150);
        let read = |pose, now, value| gyro_calibration_readback_for_frame(pose, now, || Some(value));
        assert_eq!(read(Some(deadline), start, "old offset"), Some("old offset"));
        assert_eq!(gyro_calibration_readback_for_frame(None, start, || -> Option<&str> {
            panic!("a missing or mismatched pose must not look up calibration")
        }), None);
        assert_eq!(read(Some(deadline), deadline, "old offset"), None);
        assert_eq!(
            read(Some(deadline + Duration::from_millis(150)), deadline, "current offset"),
            Some("current offset"),
        );

        let t = |ms| start + Duration::from_millis(ms);
        let mut floor = None;
        let mut pose = |observed: Option<u64>, ms| {
            gyro_calibration_pose_expiry(&mut floor, observed.map(|stamp| (t(stamp), t(stamp + 150))), t(ms))
        };
        assert_eq!(pose(Some(1), 2), Some(t(151)));
        assert_eq!(pose(None, 3), None);
        assert_eq!(pose(Some(1), 4), None);
        assert_eq!(pose(Some(3), 4), None);
        assert_eq!(pose(Some(4), 4), Some(t(154)));
        assert_eq!(pose(Some(1), 5), None);
        assert_eq!(pose(Some(4), 154), None);
    }

    #[test]
    fn w53_m42h_gyro_pose_rejects_late_report_after_recovery_without_extending_repeats() {
        use std::time::{Duration, Instant};

        let start = Instant::now();
        let ms = |n| start + Duration::from_millis(n);
        let report = |n| Some((ms(n), ms(n + 150)));
        let mut floor = None;

        assert_eq!(gyro_calibration_pose_expiry(&mut floor, report(10), ms(11)), Some(ms(160)));
        assert_eq!(gyro_calibration_pose_expiry(&mut floor, None, ms(12)), None);
        assert_eq!(gyro_calibration_pose_expiry(&mut floor, report(12), ms(13)), None);
        assert_eq!(gyro_calibration_pose_expiry(&mut floor, report(20), ms(21)), Some(ms(170)));

        let retrograde = gyro_calibration_pose_expiry(&mut floor, report(19), ms(22));
        assert_eq!(retrograde, None, "a fresh-looking older packet cannot revive a stale offset");
        assert_eq!(gyro_calibration_readback_for_frame(retrograde, ms(22), || Some("old")), None);

        let repaint = gyro_calibration_pose_expiry(&mut floor, report(20), ms(169));
        assert_eq!(repaint, Some(ms(170)), "same packet does not move the deadline");
        assert_eq!(gyro_calibration_readback_for_frame(repaint, ms(170), || Some("old")), None);
        assert_eq!(gyro_calibration_pose_expiry(&mut floor, report(20), ms(170)), None);
        assert_eq!(gyro_calibration_pose_expiry(&mut floor, report(170), ms(171)), None);
        assert_eq!(gyro_calibration_pose_expiry(&mut floor, report(171), ms(171)), Some(ms(321)));
    }

    #[test]
    fn w53_m42h_live_stick_marker_keeps_measured_position_or_stays_unpainted() {
        for scale in [1.0, 1.42, 1.5] {
            for side in [StickCalibrationSide::Left, StickCalibrationSide::Right] {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                let view = Rect::from_min_size(pos2(17.0, 11.0), vec2(680.0, 700.0));
                let page = CalibrationPageLayout::compute_for_side(view, side, scale);
                let gauge = StickDeadzoneGaugeLayout::compute(page.stage, side, scale);
                let cutoff = gauge.center.y + (gauge.outer_radius - gauge.dot_radius) * std::f32::consts::FRAC_1_SQRT_2;
                let cropped = Rect::from_min_max(view.min, pos2(view.right(), cutoff));
                let sample = (f32::MAX, f32::MAX);
                let frames = [(view, sample, true), (cropped, sample, false),
                    (view, (f32::NAN, 0.25), false), (view, sample, true)];
                let mut first = None;
                for (clip, input, live) in frames {
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                        let painter = ui.painter().with_clip_rect(clip);
                        paint_stick_deadzone_gauge(&painter, &gauge, side, 10_000, input);
                    });
                    textures.finish(&mut out);
                    let marker = out.shapes.iter().find_map(|shape| match &shape.shape {
                        Shape::Circle(c) if c.fill == CALIBRATION_DOT_FILL => Some((c, shape.clip_rect)),
                        _ => None,
                    });
                    assert!(out.shapes.iter().any(|s| matches!(&s.shape, Shape::Circle(c)
                        if c.fill == CALIBRATION_OUTER_FILL)));
                    assert_eq!(marker.is_some(), live, "scale {scale}, side {side:?}");
                    if let Some((circle, marker_clip)) = marker {
                        let diameter = circle.radius * 2.0;
                        assert!(marker_clip.contains_rect(Rect::from_center_size(circle.center, vec2(diameter, diameter))));
                        let displacement = circle.center - gauge.center;
                        assert!(displacement.x > 0.0 && displacement.y > 0.0);
                        assert!((displacement.length() + circle.radius - gauge.outer_radius).abs() < 0.01);
                        if let Some(first) = first {
                            assert_eq!(first, circle.center, "reopening the clip does not relocate the data");
                        }
                        first = Some(circle.center);
                    }
                }
            }
        }
    }

    #[test]
    fn w53_m43q_calibration_painter_repaints_live_missing_and_resumed_samples() {
        use egui::{FontData, FontDefinitions};
        use std::time::{Duration, Instant};

        let view = Rect::from_min_size(pos2(17.0, 11.0), vec2(480.0, 960.0));
        let description = "Adjust the deadzone, then save. Back discards unsaved changes.";
        let no_sample = i18n::t!("No live stick sample");
        let start = Instant::now();
        let ms = |n| start + Duration::from_millis(n);
        let unavailable = (f32::NAN, f32::NAN);

        for scale in [1.42, 1.5] {
            for side in [StickCalibrationSide::Left, StickCalibrationSide::Right] {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                let mut fonts = FontDefinitions::default();
                let mut fallback = fonts.families[&egui::FontFamily::Proportional].clone();
                fonts.font_data.insert("test-inter".into(), FontData::from_static(include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-Medium.ttf",
                ))).into());
                fallback.insert(0, "test-inter".into());
                for family in [w::font(1.0).family, w::font_medium(1.0).family, w::font_bold(1.0).family] {
                    fonts.families.insert(family, fallback.clone());
                }
                ctx.set_fonts(fonts);
                let mut floor = None;

                // Separate gyro and stick inputs: a rejected gyro report must not
                // erase a newer genuine stick reading or manufacture a center dot.
                let cases = [
                    (11, Some(10), (0.5, -0.25), Some(160), Some(vec2(0.5, -0.25))),
                    (12, None, unavailable, None, None),
                    (14, Some(12), (f32::INFINITY, 0.25), None, None),
                    (22, Some(21), (-0.25, 0.5), Some(171), Some(vec2(-0.25, 0.5))),
                    (23, Some(20), (0.0, 0.0), None, Some(vec2(0.0, 0.0))),
                    (171, Some(21), unavailable, None, None),
                    (173, Some(171), unavailable, None, None),
                    (174, Some(174), (0.25, 0.5), Some(324), Some(vec2(0.25, 0.5))),
                ];
                for (at, gyro, stick, deadline, expected_marker) in cases {
                    let pose = gyro_calibration_pose_expiry(
                        &mut floor, gyro.map(|stamp| (ms(stamp), ms(stamp + 150))), ms(at),
                    );
                    let mut called = false;
                    let readback = gyro_calibration_readback_for_frame(pose, ms(at), || {
                        called = true;
                        gyro
                    });
                    let mut painted = None;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                        painted = Some(paint_calibration_page(
                            ui.painter(), view, scale, "Calibration & Advanced Settings", side,
                            false, false, &["Left Stick", "Right Stick"], 4915, stick,
                            "Joystick Deadzone", description,
                        ));
                    });
                    textures.finish(&mut out);
                    assert_eq!(pose, deadline.map(ms), "gyro expiry at {at} ms");
                    assert_eq!(called, deadline.is_some(), "stale gyro readback queried at {at} ms");
                    assert_eq!(readback, if deadline.is_some() { gyro } else { None });

                    let (layout, gauge) = painted.expect("production painter did not run");
                    assert!(out.shapes.iter().any(|s| matches!(&s.shape, Shape::Circle(c)
                        if c.fill == CALIBRATION_OUTER_FILL && c.center == gauge.center)));
                    let marker = out.shapes.iter().find_map(|s| match &s.shape {
                        Shape::Circle(c) if c.fill == CALIBRATION_DOT_FILL && c.radius == gauge.dot_radius =>
                            Some((c.center, s.clip_rect)),
                        _ => None,
                    });
                    assert_eq!(marker.is_some(), expected_marker.is_some(), "{side:?}, {scale}, {at} ms");
                    if let Some(expected) = expected_marker {
                        let (center, clip) = marker.unwrap();
                        let expected = gauge.center + expected * (gauge.outer_radius - gauge.dot_radius);
                        assert!((center - expected).length() < 0.02);
                        let size = 2.0 * gauge.dot_radius;
                        assert!(clip.contains_rect(Rect::from_center_size(center, vec2(size, size))));
                    }

                    let text_box = |label: &str| out.shapes.iter().find_map(|s| match &s.shape {
                        Shape::Text(t) if t.galley.text() == label =>
                            Some((t.galley.rect.translate(t.pos.to_vec2()), s.clip_rect)),
                        _ => None,
                    });
                    let (hint_rect, hint_clip) = text_box(description).expect("missing slider instruction");
                    assert!(layout.slider_card.expand(0.5).contains_rect(hint_rect));
                    assert!(hint_clip.expand(0.5).contains_rect(hint_rect));
                    let notice = text_box(no_sample);
                    assert_eq!(notice.is_some(), expected_marker.is_none(), "{side:?}, {scale}, {at} ms");
                    if let Some((notice, clip)) = notice {
                        assert!(clip.expand(0.5).contains_rect(notice));
                        assert!(notice.top() > gauge.center.y + gauge.outer_radius);
                        assert!(notice.bottom() < layout.slider_card.top());
                        assert!(!notice.intersects(hint_rect));
                    }
                }
            }
        }
    }

    #[test]
    fn controller_deep_readback_repaints_device_changes_without_old_values() {
        use controller_deep_bridge::{
            CalibrationPage, DeepPage, PageReadback, ReadbackRow, ReadbackScope, ReadbackValue,
        };
        let page = DeepPage::Calibration(CalibrationPage::Gyro);
        let scope = ReadbackScope::Device {
            owner: 1,
            app: 42,
            visit: 7,
            instance: 3,
            observation: 9,
        };
        let rows = [
            ReadbackRow { label: "Sample", value: ReadbackValue::Observed("0.000 dps") },
            ReadbackRow { label: "Sensor", value: ReadbackValue::Unknown },
            ReadbackRow { label: "Output", value: ReadbackValue::Unsupported },
        ];
        let snap = PageReadback { page, scope, rows: &rows };
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let (observed_h, observed) = painted_deep_rows(&ctx, &mut textures, page, scope, Some(&snap));
        assert_eq!(observed, ["Sample", "0.000 dps", "Sensor", "Unknown", "Output", "Unsupported"]);
        for next in [
            ReadbackScope::Device { owner: 2, app: 42, visit: 7, instance: 3, observation: 9 },
            ReadbackScope::Device { owner: 1, app: 43, visit: 7, instance: 3, observation: 9 },
            ReadbackScope::Device { owner: 1, app: 42, visit: 8, instance: 3, observation: 9 },
            ReadbackScope::Device { owner: 1, app: 42, visit: 7, instance: 4, observation: 9 },
            ReadbackScope::Device { owner: 1, app: 42, visit: 7, instance: 3, observation: 10 },
        ] {
            let (stale_h, stale) = painted_deep_rows(&ctx, &mut textures, page, next, Some(&snap));
            assert_eq!(stale, ["Status", "Stale"]);
            assert!(stale_h < observed_h);
        }

        // Keep the same painter/context through a temporary report gap and a
        // new device/visit. A missing frame is not a zero bias or a replay.
        let (_, missing) = painted_deep_rows(&ctx, &mut textures, page, scope, None);
        assert_eq!(missing, ["Status", "Unavailable"]);
        let replacement = ReadbackScope::Device {
            owner: 1, app: 42, visit: 8, instance: 4, observation: 11,
        };
        assert_eq!(
            painted_deep_rows(&ctx, &mut textures, page, replacement, Some(&snap)).1,
            ["Status", "Stale"],
        );
        let replacement_rows = [
            ReadbackRow { label: "Sample", value: ReadbackValue::Observed("1.250 dps") },
        ];
        let replacement_snap = PageReadback { page, scope: replacement, rows: &replacement_rows };
        assert_eq!(
            painted_deep_rows(&ctx, &mut textures, page, replacement, Some(&replacement_snap)).1,
            ["Sample", "1.250 dps"],
        );
    }

    #[test]
    fn saved_summary_paints_actual_counts_and_never_stale_rows() {
        use controller_deep_bridge::{SavedSummary, SavedSummaryFacts, SavedSummaryLabels};
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 600.0));
        let layout = CalibrationReadbackLayout::new(rect, 0.0, 1.0);
        let labels = SavedSummaryLabels {
            status: "Status", saved_only: "Saved layout",
            runtime_status: "Runtime bindings", runtime_unverified: "Not verified",
            title: "Title", native_action_pairs: "Native action pairs", legacy_mapped_controls: "Legacy controls",
            unknown: "Unknown", missing: "Unavailable", stale: "Stale", unsupported: "Unsupported",
        };
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        for (summary, expected) in [
            (SavedSummary::Ready(SavedSummaryFacts { title: Some("Selected local document"),
                native_action_pairs: 2, legacy_mapped_controls: 3 }),
                vec!["Status", labels.saved_only, labels.runtime_status, labels.runtime_unverified, "Title",
                    "Selected local document", "Native action pairs", "2", "Legacy controls", "3"]),
            (SavedSummary::Stale, vec!["Status", "Stale"]),
            (SavedSummary::Missing, vec!["Status", "Unavailable"]),
        ] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() },
                |ui| { layout.paint_saved_summary(ui.painter(), summary, &labels); });
            textures.finish(&mut out);
            let actual: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(t) => Some(t.galley.text()),
                _ => None,
            }).collect();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn w44_stick_calibration_stage_and_action_card_fit_150_percent_narrow_view() {
        let view=Rect::from_min_size(pos2(25.0,10.0),vec2(720.0,480.0));
        for side in [StickCalibrationSide::Left,StickCalibrationSide::Right] {
            let layout=CalibrationPageLayout::compute_for_side(view,side,1.5);
            assert!(layout.stage.left()>=layout.pane.left());
            assert!(layout.stage.right()<=layout.pane.right()+0.05);
            assert!(layout.slider_card.left()>=layout.pane.left());
            assert!(layout.slider_card.right()<=layout.pane.right()+0.05);
            assert!(layout.slider_card.height()>CALIBRATION_SLIDER_CARD_H_CSS*1.5);
            let gauge=StickDeadzoneGaugeLayout::compute(layout.stage,side,layout.scale);
            assert!(gauge.stage.contains_rect(Rect::from_center_size(gauge.center,
                vec2(gauge.outer_radius*2.0,gauge.outer_radius*2.0))));
        }
    }

    #[test]
    fn w51_narrow_calibration_title_clears_unavailable_badge_at_each_scale() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        for s in [0.75, 1.0, 1.25, 1.5, 2.0] {
            let view = Rect::from_min_size(pos2(17.0, 11.0), vec2(480.0, 1450.0));
            let card = CalibrationPageLayout::compute(view, s).slider_card;
            let badge = Rect::from_min_max(
                pos2(card.right() - 132.0 * s, card.top() + 8.0 * s),
                pos2(card.right() - 10.0 * s, card.top() + 36.0 * s),
            );
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                let track = paint_calibration_slider_card(ui.painter(), card, s, "Deadzone heading",
                    "Adjust the deadzone", 16384, 4915, CALIBRATION_SLIDER_MAX_RAW, true);
                assert!(card.contains_rect(track));
                assert!((track.left() - card.left() - 12.0 * s).abs() < 0.01);
                assert!((track.right() - card.right() + 12.0 * s).abs() < 0.01);
            });
            textures.finish(&mut out);
            let title = out.shapes.iter().find(|sh| matches!(&sh.shape, Shape::Text(t)
                if t.galley.text() == "Deadzone heading")).expect("painted heading");
            assert!(!title.clip_rect.intersects(badge));
            assert!(card.contains_rect(title.clip_rect));
        }
    }

    #[test]
    fn w52_slider_instruction_ends_on_a_visible_whole_line_when_wrapping_overflows() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let instruction = "Adjust the deadzone, then save. Back discards unsaved changes. ".repeat(24);
        for scale in [0.85, 1.0, 1.5] {
            let view = Rect::from_min_size(pos2(17.0, 11.0), vec2(480.0, 960.0));
            let card = CalibrationPageLayout::compute(view, scale).slider_card;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                paint_calibration_slider_card(ui.painter(), card, scale, "Left Joystick Deadzone",
                    &instruction, 16384, 4915, CALIBRATION_SLIDER_MAX_RAW, true);
            });
            textures.finish(&mut out);
            let (text, clip) = out.shapes.iter().find_map(|s| match &s.shape {
                Shape::Text(t) if t.galley.text() == instruction.as_str() => Some((t, s.clip_rect)),
                _ => None,
            }).expect("bounded slider instruction");
            assert!(text.galley.elided && text.galley.rows.len() > 1);
            assert!(clip.expand(0.5).contains_rect(text.galley.rect.translate(text.pos.to_vec2())));
        }
    }

    #[test]
    fn w53_m48j_slider_help_and_back_repaint_across_sample_gap() {
        use egui::{FontData, FontDefinitions};

        let help_ready = "Adjust the deadzone, then save. Back discards unsaved changes.";
        let help_missing = "Select an available controller with a unique calibration profile.";
        let missing = i18n::t!("No live stick sample");

        for (width, scale, dpr) in [(1353.5, 1.0, 1.0), (640.0, 1.25, 1.25),
                                    (480.0, 1.42, 1.42), (390.0, 1.5, 1.5)] {
            let view = Rect::from_min_size(pos2(17.0, 11.0), vec2(width, 960.0));
            for (side, title) in [(StickCalibrationSide::Left, "Left Joystick Deadzone"),
                                  (StickCalibrationSide::Right, "Right Joystick Deadzone")] {
                let ctx = egui::Context::default();
                let mut fonts = FontDefinitions::default();
                for (name, bytes, family) in [
                    ("cal-regular", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-Regular.ttf")).as_slice(), w::font(1.0).family),
                    ("cal-medium", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-Medium.ttf")).as_slice(), w::font_medium(1.0).family),
                    ("cal-bold", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-Bold.ttf")).as_slice(), w::font_bold(1.0).family),
                ] {
                    let mut fallback = fonts.families[&egui::FontFamily::Proportional].clone();
                    fonts.font_data.insert(name.into(), FontData::from_static(bytes).into());
                    fallback.insert(0, name.into());
                    fonts.families.insert(family, fallback);
                }
                ctx.set_fonts(fonts);

                let mut previous_position = None;
                let mut previous_raw: Option<u16> = None;
                for (raw, sample, help) in [
                    (4915, Some((0.4, -0.3)), help_ready),
                    (0, None, help_missing),
                    (13_107, Some((-0.3, 0.5)), help_ready),
                    (13_107, Some((0.0, 0.0)), help_ready),
                ] {
                    let mut input = egui::RawInput { screen_rect: Some(view), ..Default::default() };
                    input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(dpr);
                    let mut result = None;
                    let mut output = ctx.run_ui(input, |ui| {
                        result = Some(paint_calibration_page(
                            ui.painter(), view, scale, "Calibration & Advanced Settings", side,
                            false, sample.is_some(), &["Left Stick", "Right Stick"], raw,
                            sample.unwrap_or((f32::NAN, f32::NAN)), title, help,
                        ));
                        paint_calibration_footer_prompts(
                            ui.painter(), view, scale, paint::GlyphFamily::Xbox, "Menu", "Select", "Back",
                        );
                    });
                    crate::test_textures::finish_frame(&ctx, &mut output);
                    assert!((output.pixels_per_point - dpr).abs() < 0.01);
                    let (layout, gauge) = result.expect("page did not paint");
                    let slider = CalibrationSliderRail::new(layout.slider_card, scale).expect("slider rail");
                    let expected_thumb = slider.thumb(raw, CALIBRATION_SLIDER_MAX_RAW);
                    let text = |label: &str| {
                        output.shapes.iter().find_map(|s| match &s.shape {
                            Shape::Text(t) if t.galley.text() == label =>
                                Some((t.galley.rect.translate(t.pos.to_vec2()), s.clip_rect, t.galley.elided)),
                            _ => None,
                        })
                    };
                    let checked = |label: &str, slot: Rect| {
                        let (r, clip, elided) = text(label).unwrap_or_else(|| panic!("missing {label}, {width} @ {scale}"));
                        assert!(!elided, "truncated {label}, {width} @ {scale}");
                        assert!(slot.expand(0.5).contains_rect(r), "{label} outside its slot: {r:?}");
                        assert!(clip.expand(0.5).contains_rect(r), "clipped {label}: {r:?}");
                        r
                    };
                    let readout = checked(&raw.to_string(), layout.slider_card);
                    if let Some(old) = previous_raw.filter(|old| *old != raw) {
                        assert!(text(&old.to_string()).is_none(), "stale slider value: {old}");
                    }
                    previous_raw = Some(raw);
                    let hint = checked(help, layout.slider_card);
                    assert!(text(if sample.is_some() { help_missing } else { help_ready }).is_none());
                    assert!(readout.bottom() < slider.track.top());
                    assert!(hint.top() > slider.track.bottom());
                    let footer = Rect::from_min_max(pos2(view.left(), view.bottom() - CALIBRATION_FOOTER_H_CSS * scale), view.max);
                    let menu = checked("MENU", footer);
                    let select = checked("SELECT", footer);
                    let back = checked("BACK", footer);
                    assert!(menu.right() < select.left() && select.right() < back.left());
                    assert!(hint.bottom() < back.top());
                    let has_circle = |fill, center, radius: f32| output.shapes.iter().any(|s|
                        matches!(&s.shape, Shape::Circle(c)
                            if c.fill == fill && c.center.distance(center) < 0.02 && (c.radius-radius).abs() < 0.02));
                    assert!(has_circle(SpPalette::FOCUS_BG, expected_thumb, slider.thumb_radius));
                    assert!(has_circle(CALIBRATION_OUTER_FILL, gauge.center, gauge.outer_radius));
                    if sample.is_some() {
                        let (x, y) = sample.unwrap();
                        let position = gauge.center + vec2(x, y) * (gauge.outer_radius - gauge.dot_radius);
                        assert!(has_circle(CALIBRATION_DOT_FILL, position, gauge.dot_radius));
                        if let Some(old) = previous_position {
                            assert!(!has_circle(CALIBRATION_DOT_FILL, old, gauge.dot_radius));
                        }
                        previous_position = Some(position);
                        assert!(text(missing).is_none());
                    } else {
                        assert!(!output.shapes.iter().any(|s| matches!(&s.shape,
                            Shape::Circle(c) if c.fill == CALIBRATION_DOT_FILL)));
                        let notice = checked(missing, gauge.stage);
                        assert!(notice.top() > gauge.center.y + gauge.outer_radius);
                        assert!(notice.bottom() < layout.slider_card.top());
                    }
                }
            }
        }
    }

    #[test]
    fn w52_nearby_localized_calibration_header_instructions_and_footer_stay_separate() {
        use egui::{FontData, FontDefinitions};
        let view = Rect::from_min_size(pos2(17.0, 11.0), vec2(480.0, 960.0));
        let cases = [
            ("Calibration & Advanced Settings", ["Left Stick", "Right Stick"], "Left Joystick Deadzone",
                "Adjust the deadzone, then save. Back discards unsaved changes.",
                ["Menu", "Select", "Back"], "No live stick sample"),
            ("校准与高级设置", ["左摇杆", "右摇杆"], "左摇杆死区",
                "调整死区后保存。返回将丢弃未保存的更改。", ["菜单", "选择", "后退"], "暂无实时摇杆采样"),
            ("Калибровка и расширенные настройки", ["Левый стик", "Правый стик"], "Мёртвая зона левого стика",
                "Настройте мёртвую зону и сохраните. При возврате несохранённые изменения будут отменены.",
                ["Меню", "Выбрать", "Назад"], "Нет текущих данных стика"),
        ];
        for scale in [1.0, 1.25, 1.42, 1.5] {
            for (header, tabs, title, desc, footer, no_sample) in cases {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                let mut fonts = FontDefinitions::default();
                let mut fallback = fonts.families[&egui::FontFamily::Proportional].clone();
                fonts.font_data.insert("test-inter".into(), FontData::from_static(include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-Medium.ttf",
                ))).into());
                fallback.insert(0, "test-inter".into());
                for family in [w::font(1.0).family, w::font_medium(1.0).family, w::font_bold(1.0).family] {
                    fonts.families.insert(family, fallback.clone());
                }
                ctx.set_fonts(fonts);
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                    paint_calibration_page(ui.painter(), view, scale, header, StickCalibrationSide::Left,
                        true, false, &tabs, 4915, (f32::NAN, f32::NAN), title, desc);
                    paint_calibration_footer_prompts(ui.painter(), view, scale, paint::GlyphFamily::Xbox,
                        footer[0], footer[1], footer[2]);
                });
                let layout = CalibrationPageLayout::compute_for_side(view, StickCalibrationSide::Left, scale);
                let gauge = StickDeadzoneGaugeLayout::compute(layout.stage, StickCalibrationSide::Left, scale);
                textures.with_frame(&mut output, |_, frame| {
                    assert!(!frame.textures_delta.set.is_empty());
                });
                assert!(!output.shapes.iter().any(|s| matches!(&s.shape, Shape::Circle(c)
                    if c.fill == CALIBRATION_DOT_FILL && c.center == gauge.center)));
                let footer_box = Rect::from_min_max(pos2(view.left(),
                    view.bottom() - CALIBRATION_FOOTER_H_CSS * scale), view.max);
                let bounds = |label: &str, slot: Rect| {
                    let (shape, clip) = output.shapes.iter().find_map(|s| match &s.shape {
                        Shape::Text(t) if t.galley.text() == label => Some((t, s.clip_rect)),
                        _ => None,
                    }).unwrap_or_else(|| panic!("missing {label}, scale {scale}"));
                    assert!(!shape.galley.elided, "truncated {label}, scale {scale}");
                    let measured = shape.galley.rect.translate(shape.pos.to_vec2());
                    assert!(slot.expand(0.5).contains_rect(measured), "out of slot: {label}, {measured:?}");
                    assert!(clip.expand(0.5).contains_rect(measured), "clipped {label}, scale {scale}");
                    measured
                };
                let header_rect = bounds(header, layout.header);
                let left_tab = bounds(tabs[0], layout.tab_rect(0));
                let right_tab = bounds(tabs[1], layout.tab_rect(1));
                assert!(!header_rect.intersects(left_tab) && !left_tab.intersects(right_tab));
                let heading = bounds(title, layout.slider_card);
                let explanation = bounds(desc, layout.slider_card);
                assert!(heading.bottom() < explanation.top());
                let [menu, select, back] = footer.map(|label| bounds(&label.to_uppercase(), footer_box));
                assert!(menu.right() < select.left() && select.right() < back.left());

                // Exact translated explanation in the same production slot,
                // without switching the process-wide language during tests.
                let mut notice = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                    paint_missing_stick_notice(ui.painter(), &layout, &gauge, no_sample);
                });
                textures.finish(&mut notice);
                let (shape, clip) = notice.shapes.iter().find_map(|s| match &s.shape {
                    Shape::Text(t) if t.galley.text() == no_sample => Some((t, s.clip_rect)),
                    _ => None,
                }).expect("missing bounded no-sample explanation");
                let measured = shape.galley.rect.translate(shape.pos.to_vec2());
                assert!(!shape.galley.elided && clip.expand(0.5).contains_rect(measured));
                assert!(measured.top() > gauge.center.y + gauge.outer_radius);
                assert!(measured.bottom() < layout.slider_card.top());
            }
        }
    }

    #[test]
    fn w51_extreme_finite_diagonal_stays_on_the_outer_ring() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let stage = Rect::from_min_size(Pos2::ZERO, vec2(428.0, 309.0));
        let gauge = StickDeadzoneGaugeLayout::compute(stage, StickCalibrationSide::Left, 1.0);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(stage), ..Default::default() }, |ui| {
            paint_stick_deadzone_gauge(ui.painter(), &gauge, StickCalibrationSide::Left, 0, (f32::MAX, -f32::MAX));
        });
        textures.finish(&mut out);
        let dot = out.shapes.iter().find_map(|sh| match &sh.shape {
            Shape::Circle(c) if c.fill == CALIBRATION_DOT_FILL => Some(c.center - gauge.center),
            _ => None,
        }).expect("live marker");
        assert!(dot.x > 0.0 && dot.y < 0.0);
        assert!((dot.length() + gauge.dot_radius - gauge.outer_radius).abs() < 0.01);
    }

    #[test]
    fn w44_nonfinite_axis_has_rings_but_no_fabricated_center_dot() {
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        let stage=Rect::from_min_size(pos2(0.0,0.0),vec2(428.0,309.0));
        let gauge=StickDeadzoneGaugeLayout::compute(stage,StickCalibrationSide::Left,1.0);
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(stage),..Default::default()},|ui|{
            paint_stick_deadzone_gauge(ui.painter(),&gauge,StickCalibrationSide::Left,10000,(f32::NAN,0.25));
        });
        textures.finish(&mut out);
        assert!(out.shapes.iter().any(|sh|matches!(&sh.shape,Shape::Circle(c) if c.fill==CALIBRATION_OUTER_FILL)));
        assert!(!out.shapes.iter().any(|sh|matches!(&sh.shape,Shape::Circle(c) if c.fill==CALIBRATION_DOT_FILL)));
    }

    #[test]
    fn w44_localized_slider_instruction_and_readback_have_nonoverlapping_slots() {
        let ctx=egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(720.0,960.0));
        let layout=CalibrationPageLayout::compute(screen,1.5);
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
            let track=paint_calibration_slider_card(ui.painter(),layout.slider_card,1.5,
                "Synthetic long translated deadzone heading",
                "Adjust the deadzone, then save. Back discards unsaved changes.",
                10000,10000,20000,true);
            assert!(layout.slider_card.contains_rect(track));
            let read=CalibrationReadbackLayout::for_section(screen,layout.pane.left(),layout.pane.width(),
                100.0,1.5);
            let height=read.paint_rows(ui.painter(),&[("Long translated calibration status","previous verified bias retained"),
                ("Another long translated action label","unavailable")]);
            assert!(height>2.0*42.0*1.5);
            assert_eq!(read.after_rows(2).row_rect(0).top(),read.row_rect(1).bottom());
            paint_calibration_footer_prompts(ui.painter(),screen,1.5,paint::GlyphFamily::SteamDeck,
                "Localised menu action title","Long translated action for selection","Long translated back action");
        });
        textures.finish(&mut out);
        assert!(!out.shapes.is_empty());
    }

    #[test]
    fn compact_calibration_rows_do_not_change_back_hit_or_overlap() {
        let view = Rect::from_min_size(pos2(25.0, 10.0), vec2(250.0, 500.0));
        let narrow = CalibrationReadbackLayout::new(view, 20.0, 1.0);
        assert!(narrow.compact);
        assert_eq!(narrow.back.top(), 98.0);
        assert_eq!(narrow.back.height(), 44.0);
        assert_eq!(narrow.row_rect(0).top(), narrow.back.bottom() + 10.0);
        assert_eq!(narrow.row_rect(0).height(), 72.0);
        assert_eq!(narrow.row_rect(0).bottom(), narrow.row_rect(1).top());
        assert!(view.contains_rect(narrow.row_rect(3)));
        assert_eq!(narrow.after_rows(7).row_rect(0).top(),narrow.row_rect(6).bottom());

        let wide = CalibrationReadbackLayout::new(
            Rect::from_min_size(view.min, vec2(900.0, 700.0)),
            30.0,
            1.25,
        );
        assert!(!wide.compact);
        assert_eq!(wide.row_rect(0).height(), 52.5);
        assert_eq!(wide.back.height(), 50.0);
        assert_eq!(wide.row_rect(0).width(), 810.0);
    }

    #[test]
    fn w48_calibration_stage_fits_narrow_pane_and_rail_matches_backend() {
        assert_eq!(CALIBRATION_SLIDER_MAX_RAW, 16_384);
        assert_eq!(calibration_deadzone_raw_from_fraction(0.5), CALIBRATION_SLIDER_MAX_RAW);
        let defaults = client::PadCalibration::default();
        assert_eq!(calibration_deadzone_raw_from_fraction(defaults.left_deadzone), 4_915);
        assert_eq!(calibration_deadzone_raw_from_fraction(defaults.right_deadzone), 4_915);
        for width in [640.0, 800.0, 1280.0, 1920.0] {
            for scale in [1.0, 1.25, 1.5] {
                let view = Rect::from_min_size(pos2(21.0, 17.0), vec2(width, 800.0));
                for side in [StickCalibrationSide::Left, StickCalibrationSide::Right] {
                    let page = CalibrationPageLayout::compute_for_side(view, side, scale);
                    let gauge = StickDeadzoneGaugeLayout::compute(page.stage, side, page.scale);
                    assert!(page.stage.left() >= page.pane.left() - 0.01);
                    assert!(page.stage.right() <= page.pane.right() + 0.01);
                    assert!(gauge.center.x - gauge.outer_radius >= page.pane.left() - 0.01);
                    assert!(gauge.center.x + gauge.outer_radius <= page.pane.right() + 0.01);
                    assert!(gauge.center.y + gauge.outer_radius < page.slider_card.top());
                }
            }
        }
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 480.0));
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut track = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            track = Some(paint_calibration_slider_card(
                ui.painter(), Rect::from_min_size(pos2(20.0, 20.0), vec2(760.0, 150.0)),
                1.5, "Left Stick", "", CALIBRATION_SLIDER_MAX_RAW,
                calibration_deadzone_raw_from_fraction(defaults.left_deadzone),
                CALIBRATION_SLIDER_MAX_RAW, true,
            ));
        });
        textures.finish(&mut out);
        let track = track.expect("painted track");
        let thumb = out.shapes.iter().find_map(|shape| match &shape.shape {
            Shape::Circle(c) if c.fill == SpPalette::FOCUS_BG => Some(c),
            _ => None,
        }).expect("painted thumb");
        assert!((thumb.center.x - track.right()).abs() < 0.01);
    }

    #[test]
    fn tb1d3_calibration_concentric_rings_and_slider_match_91_5_28_9_10_spec() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let s = 1.42_f32;
        assert!((calibration_deadzone_radius_css(0) - 0.0).abs() < 0.001);
        assert!((calibration_deadzone_radius_css(10_000) - 28.9).abs() < 0.01);
        assert!((calibration_deadzone_radius_css(32_768) - 91.5).abs() < 0.01);

        // Exact CSS reference (1353.5 x 761.5 @ 1.0x)
        let css_page = CalibrationPageLayout::compute(
            Rect::from_min_size(pos2(0.0, 0.0), vec2(1353.5, 761.5)),
            1.0,
        );
        assert!((css_page.rail.width() - 270.5).abs() < 0.05);
        assert!((css_page.slider_card.left() - 308.5).abs() < 0.05);
        assert!((css_page.slider_card.top() - 312.0).abs() < 0.05);
        assert!((css_page.slider_card.width() - 1007.0).abs() < 0.05);
        assert!((css_page.slider_card.height() - 100.0).abs() < 0.05);

        for (side, expected_cx_css) in [
            (StickCalibrationSide::Left, 533.0_f32),
            (StickCalibrationSide::Right, 592.8_f32),
        ] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut captured = None;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    captured = Some(paint_calibration_page(
                        ui.painter(),
                        screen,
                        s,
                        "Calibration & Advanced Settings",
                        side,
                        true,
                        false,
                        &["Left Stick", "Right Stick"],
                        CALIBRATION_DEFAULT_DEADZONE_RAW,
                        (0.0, 0.0),
                        "Left Stick Deadzone",
                        "Adjust the deadzone to fix stick drift.",
                    ));
                },
            );
            textures.finish(&mut out);
            let (page, gauge) = captured.expect("calibration layout");
            assert!((page.rail.width() - 270.5 * s).abs() < 0.5);
            assert!((page.slider_card.width() - 1007.0 * s).abs() < 2.0, "got {}", page.slider_card.width());
            assert!((page.slider_card.height() - 100.0 * s).abs() < 0.5);
            assert!((page.slider_card.top() - 312.0 * s).abs() < 0.5);
            assert!((gauge.center.x - expected_cx_css * s).abs() < 0.5);
            assert!((gauge.center.y - 182.7 * s).abs() < 0.5);
            assert!((gauge.outer_radius - 91.5 * s).abs() < 0.05);
            assert!((gauge.inner_radius(10_000) - 28.9 * s).abs() < 0.05);
            assert!((gauge.dot_radius * 2.0 - 10.0 * s).abs() < 0.05);

            // Verify exact emitted circle shapes and fills (#3A404C, #577889, #E0E6EA, #B6C4CC)
            let find_circle = |fill: Color32| {
                out.shapes.iter().find_map(|sh| match &sh.shape {
                    Shape::Circle(c) if c.fill == fill => Some(c),
                    _ => None,
                })
            };
            let outer = find_circle(Color32::from_rgb(0x3A, 0x40, 0x4C)).expect("outer #3A404C");
            assert!((outer.radius - 91.5 * s).abs() < 0.05);
            let inner = find_circle(Color32::from_rgb(0x57, 0x78, 0x89)).expect("inner #577889");
            assert!((inner.radius - 28.9 * s).abs() < 0.05);
            let dot = find_circle(Color32::from_rgb(0xE0, 0xE6, 0xEA)).expect("center dot #E0E6EA");
            assert!((dot.radius * 2.0 - 10.0 * s).abs() < 0.05);
            assert!(find_circle(Color32::from_rgb(0xB6, 0xC4, 0xCC)).is_some());
            // Verify default inverted triangle (#8B929A) and slider thumb (#FFFFFF, 24 CSS)
            let thumb = find_circle(SpPalette::FOCUS_BG).expect("slider thumb #FFFFFF");
            assert!((thumb.radius * 2.0 - 24.0 * s).abs() < 0.05);
            assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, Shape::Path(path) if path.fill == CALIBRATION_DEFAULT_TRIANGLE_COLOR)));
        }

        // Verify distinct LInputs (341 CSS) vs RInputs (360.5 CSS) stage horizontal anchors
        let left_layout = CalibrationPageLayout::compute_for_side(screen, StickCalibrationSide::Left, s);
        let right_layout = CalibrationPageLayout::compute_for_side(screen, StickCalibrationSide::Right, s);
        assert!((left_layout.stage.left() - CALIBRATION_LEFT_STAGE_X_CSS * s).abs() < 0.1);
        assert!((right_layout.stage.left() - CALIBRATION_RIGHT_STAGE_X_CSS * s).abs() < 0.1);
        assert!((left_layout.slider_card.width() - 1007.0 * s).abs() < 0.2);
    }

    #[test]
    fn tb1d3_calibration_2page_lane_c_verify() {
        use egui::epaint::{ClippedPrimitive, Primitive, Vertex, WHITE_UV};
        use egui::{FontData, FontDefinitions, FontFamily};

        const W: usize = 1920;
        const H: usize = 1080;
        const DPR: f32 = 1.42;

        struct Atlas {
            w: usize,
            h: usize,
            rgba: Vec<u8>,
        }
        impl Atlas {
            fn from_image(image: Option<&egui::ColorImage>) -> Self {
                let Some(image) = image else {
                    return Self { w: 0, h: 0, rgba: Vec::new() };
                };
                Self {
                    w: image.size[0],
                    h: image.size[1],
                    rgba: image.pixels.iter().flat_map(|p| p.to_array()).collect(),
                }
            }
            fn sample(&self, uv: Pos2) -> [f64; 4] {
                if self.w == 0 || self.h == 0 {
                    return [255.0; 4];
                }
                let fx = (f64::from(uv.x) * self.w as f64 - 0.5).clamp(0.0, (self.w - 1) as f64);
                let fy = (f64::from(uv.y) * self.h as f64 - 0.5).clamp(0.0, (self.h - 1) as f64);
                let x0 = fx.floor() as usize;
                let y0 = fy.floor() as usize;
                let x1 = (x0 + 1).min(self.w - 1);
                let y1 = (y0 + 1).min(self.h - 1);
                let (tx, ty) = (fx - x0 as f64, fy - y0 as f64);
                let px = |x, y| {
                    let i = (y * self.w + x) * 4;
                    [
                        f64::from(self.rgba[i]),
                        f64::from(self.rgba[i + 1]),
                        f64::from(self.rgba[i + 2]),
                        f64::from(self.rgba[i + 3]),
                    ]
                };
                let (c00, c10, c01, c11) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
                let mut out = [0.0; 4];
                for ch in 0..4 {
                    out[ch] = (c00[ch] * (1.0 - tx) + c10[ch] * tx) * (1.0 - ty)
                        + (c01[ch] * (1.0 - tx) + c11[ch] * tx) * ty;
                }
                out
            }
        }
        fn edge(a: Pos2, b: Pos2, x: f64, y: f64) -> f64 {
            (f64::from(b.x) - f64::from(a.x)) * (y - f64::from(a.y))
                - (f64::from(b.y) - f64::from(a.y)) * (x - f64::from(a.x))
        }
        fn inside(w: f64, a: Pos2, b: Pos2) -> bool {
            w > 0.0 || (w == 0.0 && (b.y < a.y || (b.y == a.y && b.x > a.x)))
        }
        fn rasterize(rgba: &mut [u8], primitives: &[ClippedPrimitive], atlas: &Atlas, dpr: f32) {
            let screen = Rect::from_min_max(Pos2::ZERO, pos2(W as f32, H as f32));
            for ClippedPrimitive { clip_rect, primitive } in primitives {
                let Primitive::Mesh(mesh) = primitive else { continue };
                let to_px = |p: Pos2| pos2(p.x * dpr, p.y * dpr);
                let clip = Rect::from_min_max(to_px(clip_rect.min), to_px(clip_rect.max)).intersect(screen);
                if !clip.is_positive() {
                    continue;
                }
                for tri in mesh.triangles() {
                    let mut v: [Vertex; 3] = tri.map(|i| {
                        let mut vx = mesh.vertices[i as usize];
                        vx.pos = to_px(vx.pos);
                        vx
                    });
                    let mut area = edge(v[0].pos, v[1].pos, f64::from(v[2].pos.x), f64::from(v[2].pos.y));
                    if area == 0.0 {
                        continue;
                    }
                    if area < 0.0 {
                        v.swap(1, 2);
                        area = -area;
                    }
                    let [a, b, c] = v.map(|vx| vx.pos);
                    let min_x = clip.min.x.max(a.x.min(b.x).min(c.x));
                    let max_x = clip.max.x.min(a.x.max(b.x).max(c.x));
                    let min_y = clip.min.y.max(a.y.min(b.y).min(c.y));
                    let max_y = clip.max.y.min(a.y.max(b.y).max(c.y));
                    let lo = |coord: f32| ((f64::from(coord) - 0.5).ceil().max(0.0)) as usize;
                    let colors = v.map(|vx| vx.color.to_array().map(f64::from));
                    let uv = v.map(|vx| vx.uv);
                    let untextured = uv.iter().all(|p| *p == WHITE_UV);
                    for py in lo(min_y)..lo(max_y).min(H) {
                        let y = py as f64 + 0.5;
                        for px in lo(min_x)..lo(max_x).min(W) {
                            let x = px as f64 + 0.5;
                            let w = [edge(b, c, x, y), edge(c, a, x, y), edge(a, b, x, y)];
                            if !inside(w[0], b, c) || !inside(w[1], c, a) || !inside(w[2], a, b) {
                                continue;
                            }
                            let wts = w.map(|val| val / area);
                            let tex = if untextured {
                                [255.0; 4]
                            } else {
                                let ux = wts[0] * f64::from(uv[0].x) + wts[1] * f64::from(uv[1].x) + wts[2] * f64::from(uv[2].x);
                                let uy = wts[0] * f64::from(uv[0].y) + wts[1] * f64::from(uv[1].y) + wts[2] * f64::from(uv[2].y);
                                atlas.sample(pos2(ux as f32, uy as f32))
                            };
                            let src = |ch: usize| {
                                (wts[0] * colors[0][ch] + wts[1] * colors[1][ch] + wts[2] * colors[2][ch])
                                    * tex[ch]
                                    / 255.0
                            };
                            let dst_w = 1.0 - src(3) / 255.0;
                            let off = (py * W + px) * 4;
                            for ch in 0..3 {
                                rgba[off + ch] = (src(ch) + dst_w * f64::from(rgba[off + ch])).round().clamp(0.0, 255.0) as u8;
                            }
                            rgba[off + 3] = 255;
                        }
                    }
                }
            }
        }
        fn write_ppm(path: &std::path::Path, rgba: &[u8]) {
            use std::io::Write;
            let mut f = std::fs::File::create(path).expect("create ppm");
            write!(f, "P6\n{W} {H}\n255\n").expect("ppm header");
            let mut rgb = Vec::with_capacity(W * H * 3);
            for p in rgba.chunks_exact(4) {
                rgb.extend_from_slice(&p[..3]);
            }
            f.write_all(&rgb).expect("ppm data");
        }

        // Fast CI-safe in-memory pixel check for LInputs outer/inner/dot & rail/pane.
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(W as f32 / DPR, H as f32 / DPR));
        let quick_ctx = egui::Context::default();
        let mut quick_textures = FrameTextures::default();
        let mut inp = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        inp.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(DPR);
        let mut q_out = quick_ctx.run_ui(inp.clone(), |ui| {
            paint_calibration_page(
                ui.painter(),
                screen,
                1.0,
                "Calibration",
                StickCalibrationSide::Left,
                true,
                false,
                &["Left Stick", "Right Stick"],
                CALIBRATION_DEFAULT_DEADZONE_RAW,
                (0.0, 0.0),
                "Left Stick Deadzone",
                "",
            );
        });
        let q_atlas = quick_textures.with_frame(&mut q_out, |frame, _| {
            Atlas::from_image(frame.image(egui::TextureId::Managed(0)))
        });
        let q_prims = quick_ctx.tessellate(q_out.shapes, q_out.pixels_per_point);
        let mut q_rgba = vec![14u8; W * H * 4];
        for p in q_rgba.chunks_exact_mut(4) {
            p[3] = 255;
        }
        rasterize(&mut q_rgba, &q_prims, &q_atlas, DPR);
        let qpx = |x: usize, y: usize| [q_rgba[(y * W + x) * 4], q_rgba[(y * W + x) * 4 + 1], q_rgba[(y * W + x) * 4 + 2]];
        assert_eq!(qpx(200, 540), [43, 45, 51]);
        assert_eq!(qpx(960, 700), [26, 28, 33]);

        // Optional Lane C 2-page visual parity dump when AURORA_CONTROLLER_VERIFY_OUT_DIR is set.
        let Ok(out_dir) = std::env::var("AURORA_CONTROLLER_VERIFY_OUT_DIR") else {
            return;
        };
        let out_dir = std::path::PathBuf::from(out_dir);
        std::fs::create_dir_all(&out_dir).expect("create calibration verify dir");

        let mut defs = FontDefinitions::default();
        for (key, path, idx) in [
            ("inter-reg", concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-Regular.ttf"), 0u32),
            ("inter-med", concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-Medium.ttf"), 0u32),
            ("inter-bold", concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-Bold.ttf"), 0u32),
            ("cjk-reg", r"D:\Aurora-Tools\win-ui-fixture\fonts\NotoSansCJK-Regular.ttc", 2u32),
            ("cjk-med", r"D:\Aurora-Tools\win-ui-fixture\fonts\NotoSansCJK-Medium.ttc", 2u32),
            ("cjk-bold", r"D:\Aurora-Tools\win-ui-fixture\fonts\NotoSansCJK-Bold.ttc", 2u32),
        ] {
            if let Ok(bytes) = std::fs::read(path) {
                let mut fd = FontData::from_owned(bytes);
                fd.index = idx;
                defs.font_data.insert(key.to_owned(), fd.into());
            }
        }
        let has_cjk = defs.font_data.contains_key("cjk-reg");
        let build_family = |latin: &str, cjk: &str| {
            let mut v = Vec::new();
            if defs.font_data.contains_key(latin) { v.push(latin.to_owned()); }
            if has_cjk && defs.font_data.contains_key(cjk) { v.push(cjk.to_owned()); }
            else if has_cjk { v.push("cjk-reg".to_owned()); }
            v
        };
        defs.families.insert(FontFamily::Proportional, build_family("inter-reg", "cjk-reg"));
        defs.families.insert(FontFamily::Name("medium".into()), build_family("inter-med", "cjk-med"));
        defs.families.insert(FontFamily::Name("semibold".into()), build_family("inter-med", "cjk-med"));
        defs.families.insert(FontFamily::Name("bold".into()), build_family("inter-bold", "cjk-bold"));

        let desc = "调整摇杆死区以修复无法准确回中的摇杆的“漂移”问题。若想针对每款游戏单独覆盖此死区偏好设置，请在对应游戏的 Steam 输入配置摇杆设置中，更改“死区来源”下拉菜单中的设置。";
        for (name, side, slider_title) in [
            ("tb1d3.controller.cal.linputs", StickCalibrationSide::Left, "左摇杆死区"),
            ("tb1d3.controller.cal.rinputs", StickCalibrationSide::Right, "右摇杆死区"),
        ] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            ctx.set_fonts(defs.clone());
            let mut out = ctx.run_ui(inp.clone(), |ui| {
                paint_calibration_page(
                    ui.painter(),
                    screen,
                    1.0,
                    "校准及高级设置",
                    side,
                    true,
                    false,
                    &["左摇杆", "右摇杆"],
                    CALIBRATION_DEFAULT_DEADZONE_RAW,
                    (0.0, 0.0),
                    slider_title,
                    desc,
                );
                paint_calibration_footer_prompts(
                    ui.painter(),
                    screen,
                    1.0,
                    paint::GlyphFamily::Xbox,
                    "菜单",
                    "选择",
                    "返回",
                );
            });
            let atlas = textures.with_frame(&mut out, |frame, _| {
                Atlas::from_image(frame.image(egui::TextureId::Managed(0)))
            });
            let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
            let mut rgba = vec![26u8; W * H * 4];
            for px in rgba.chunks_exact_mut(4) {
                px[0] = 26;
                px[1] = 28;
                px[2] = 33;
                px[3] = 255;
            }
            rasterize(&mut rgba, &prims, &atlas, DPR);
            write_ppm(&out_dir.join(format!("{name}.ppm")), &rgba);
        }
    }

    #[test]
    fn w53_m49s_localized_reverse_axis_marker_and_back_cue_stay_in_own_lanes() {
        let mut fonts = egui::FontDefinitions::default();
        let mut fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts.font_data.insert("m49s-inter-bold".into(), egui::FontData::from_static(include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"), "/../../crates/ui/assets/fonts/Inter-Bold.ttf",
        ))).into());
        fallback.insert(0, "m49s-inter-bold".into());
        fonts.families.insert(w::font_bold(1.0).family, fallback);
        let ctx = egui::Context::default();
        ctx.set_fonts(fonts);
        let mut textures = FrameTextures::default();
        let locales=[
            ("Calibration & Advanced Settings", ["Left Stick", "Right Stick"],
                "Joystick Deadzone", "Adjust the deadzone, then save. Back discards unsaved changes.",
                ["Menu", "Select", "Back"]),
            ("Калибровка и расширенные настройки", ["Левый стик", "Правый стик"],
                "Мёртвая зона стика",
                "Настройте мёртвую зону и сохраните. При возврате несохранённые изменения будут отменены.",
                ["Меню", "Выбрать", "Назад"]),
        ];
        for (width, scale, dpr) in [(1280.0,0.85,1.0), (600.0,1.42,1.42), (456.0,1.5,1.0)] {
            let view=Rect::from_min_size(pos2(41.0,13.0),vec2(width,920.0));
            for (title,tabs,subject,hint,footer) in locales {
                for (side,raw) in [(StickCalibrationSide::Left,0),(StickCalibrationSide::Right,CALIBRATION_SLIDER_MAX_RAW)] {
                    for sample in [Some((0.62,-0.45)),Some((-0.62,0.45)),None] {
                        let mut page=None;
                        let mut input=egui::RawInput {screen_rect:Some(view),..Default::default()};
                        input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point=Some(dpr);
                        let mut out=ctx.run_ui(input, |ui| {
                            page=Some(paint_calibration_page(ui.painter(),view,scale,title,side,false,
                                sample.is_some(),&tabs,raw,sample.unwrap_or((f32::NAN,f32::NAN)),subject,hint));
                            paint_calibration_footer_prompts(ui.painter(),view,scale,paint::GlyphFamily::Xbox,
                                footer[0],footer[1],footer[2]);
                        });
                        textures.finish(&mut out);
                        let (layout,gauge)=page.expect("painted page");
                        let slider=CalibrationSliderRail::new(layout.slider_card,scale).expect("slider");
                        let text_box=|label:&str| out.shapes.iter().find_map(|item| match &item.shape {
                            Shape::Text(t) if t.galley.text()==label => {
                                let placed=t.galley.rect.translate(t.pos.to_vec2());
                                assert!(!t.galley.elided && item.clip_rect.expand(0.5).contains_rect(placed),
                                    "{label:?} at {width}/{scale}: {placed:?}");
                                Some(placed)
                            }
                            _ => None,
                        }).expect("painted localized label");
                        let footer_text=text_box(&footer[2].to_uppercase());
                        let hint=text_box(hint);
                        assert!(layout.slider_card.contains_rect(hint));
                        assert!(hint.top()>slider.track.bottom() && hint.bottom()<footer_text.top());
                        let red_back=out.shapes.iter().find_map(|item| match &item.shape {
                            Shape::Circle(c) if c.fill==SpPalette::DANGER => Some(c.visual_bounding_rect()),
                            _=>None,
                        }).expect("visible red Back badge");
                        assert!(red_back.right()<footer_text.left() && red_back.top()>layout.slider_card.bottom());
                        let dots=out.shapes.iter().filter_map(|item| match &item.shape {
                            Shape::Circle(c) if c.fill==CALIBRATION_DOT_FILL &&
                                (c.radius-gauge.dot_radius).abs()<0.02=>Some(c),
                            _=>None,
                        }).collect::<Vec<_>>();
                        if let Some((x,y))=sample {
                            let [dot]=dots[..] else {panic!("one principal axis marker")};
                            let travel=gauge.outer_radius-gauge.dot_radius;
                            assert!(dot.center.distance(gauge.center+vec2(x,y)*travel)<0.02,
                                "marker direction changed for {side:?}: {sample:?}");
                            assert!(gauge.stage.contains_rect(dot.visual_bounding_rect()));
                        } else {
                            assert!(dots.is_empty(),"unavailable axis fabricated a marker");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn m56d_asymmetric_extreme_cardinal_rebound_and_deadzone_do_not_cross() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        for scale in [1.0, 1.5] {
            for side in [StickCalibrationSide::Left, StickCalibrationSide::Right] {
                let stage = Rect::from_min_size(pos2(27.0, 19.0), vec2(428.0, 309.0)*scale);
                let gauge = StickDeadzoneGaugeLayout::compute(stage, side, scale);
                for (raw, sample, expected) in [
                    (0, (f32::MAX, f32::MAX*0.5), Some((2.0_f32/5.0_f32.sqrt(), 1.0_f32/5.0_f32.sqrt()))),
                    (10_000, (-f32::MAX*0.5, -f32::MAX), Some((-1.0_f32/5.0_f32.sqrt(), -2.0_f32/5.0_f32.sqrt()))),
                    (16_384, (0.0, 0.0), Some((0.0, 0.0))),
                    (10_000, (0.125, -0.375), Some((0.125, -0.375))),
                    (10_000, (-0.0, f32::INFINITY), None),
                    (0, (0.0, 0.0), Some((0.0, 0.0))),
                ] {
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(stage), ..Default::default() }, |ui| {
                        paint_stick_deadzone_gauge(&ui.ctx().layer_painter(egui::LayerId::background()).with_clip_rect(stage),
                            &gauge, side, raw, sample);
                    });
                    textures.finish(&mut out);
                    let circles = |fill| out.shapes.iter().filter_map(move |s| match &s.shape {
                        Shape::Circle(c) if c.fill == fill => Some((c.center, c.radius, s.clip_rect)),
                        _ => None,
                    }).collect::<Vec<_>>();
                    let outer = circles(CALIBRATION_OUTER_FILL);
                    assert_eq!(outer.len(), 1);
                    assert!((outer[0].1 - 91.5*scale).abs() < 0.01);
                    let inner = circles(CALIBRATION_INNER_FILL);
                    if raw == 0 { assert!(inner.is_empty()); }
                    else {
                        assert_eq!(inner.len(), 1);
                        let expected_r = if raw == 10_000 { 28.9 } else { 28.9 + (16_384.0 - 10_000.0)/32_768.0*91.5 };
                        assert!((inner[0].1 - expected_r*scale).abs() < 0.01);
                    }
                    let dots = circles(CALIBRATION_DOT_FILL);
                    let halo = circles(CALIBRATION_DOT_HALO);
                    if let Some((x, y)) = expected {
                        let center = gauge.center + vec2(x,y)*(86.5*scale);
                        assert_eq!((dots.len(),halo.len()), (2,1));
                        for (point, radius, clip) in dots.iter().chain(&halo) {
                            assert!(point.distance(center) < 0.02, "{point:?} != {center:?}");
                            assert!(clip.contains_rect(Rect::from_center_size(*point,vec2(*radius,*radius)*2.0)));
                            assert!(point.distance(gauge.center)+radius <= gauge.outer_radius+0.02);
                        }
                    } else { assert!(dots.is_empty() && halo.is_empty()); }
                }
            }
        }
    }

    #[test]
    fn m56d_large_text_boundary_readout_and_slider_endpoints_stay_owned() {
        let ctx=egui::Context::default();
        let mut textures=FrameTextures::default();
        let title="Left Joystick Deadzone";
        let instruction="Adjust the deadzone, then save. Back discards unsaved changes.";
        for (scale,width) in [(1.0,320.0),(1.5,312.0),(1.5,456.0)] {
            let (_,extra_card)=slider_adaptive_css(width,scale);
            let card=Rect::from_min_size(pos2(17.0,11.0),
                vec2(width,(CALIBRATION_SLIDER_CARD_H_CSS+extra_card)*scale));
            let rail=CalibrationSliderRail::new(card,scale).unwrap();
            for raw in [0,CALIBRATION_SLIDER_MAX_RAW] {
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(card),..Default::default()},|ui|{
                    paint_calibration_slider_card(&ui.ctx().layer_painter(egui::LayerId::background()).with_clip_rect(card),
                        card,scale,title,instruction,raw,4915,CALIBRATION_SLIDER_MAX_RAW,true);
                });
                textures.finish(&mut out);
                let text_box=|needle:&str| out.shapes.iter().find_map(|s| match &s.shape {
                    Shape::Text(t) if t.galley.text()==needle=>{
                        let r=t.galley.rect.translate(t.pos.to_vec2());
                        assert!(!t.galley.elided && s.clip_rect.expand(0.5).contains_rect(r));
                        Some(r)
                    }
                    _=>None,
                }).expect("expected full label");
                let value=text_box(&raw.to_string());
                let subject=text_box(title);
                let help=text_box(instruction);
                assert!(!value.intersects(subject));
                assert!(value.bottom()<rail.track.top() && subject.bottom()<rail.track.top());
                assert!(help.top()>rail.track.bottom() && card.contains_rect(help));
                let thumb=out.shapes.iter().find_map(|s|match &s.shape{
                    Shape::Circle(c) if c.fill==SpPalette::FOCUS_BG=>Some(c),
                    _=>None,
                }).expect("visible thumb");
                let expected=if raw==0{rail.track.left()}else{rail.track.right()};
                assert!((thumb.center.x-expected).abs()<0.01);
                assert_eq!(rail.raw_at(thumb.center.x,CALIBRATION_SLIDER_MAX_RAW),raw);
                assert!(card.contains_rect(thumb.visual_bounding_rect()));
            }
        }
    }
}
