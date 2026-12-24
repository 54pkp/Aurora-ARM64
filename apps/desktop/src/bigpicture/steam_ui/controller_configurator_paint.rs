//! 1:1 SteamOS Game Mode Controller Configurator (12-page `TB-1d-3` spec) pure shared painter.
//!
//! Shared directly between desktop `apps/desktop/src/bigpicture/steam_ui/` and headless
//! `tools/steam-ui-headless/` (`HL_DRIFT = 0`). All coordinates follow the single `1.42×`
//! viewport CSS ruler (`1353.5 × 761.5 CSS px → 1920 × 1080 px`). No input handling,
//! device probing, or config writes live here.

#![allow(dead_code)]

use egui::text::{LayoutJob, TextFormat};
use egui::{
    Align2, Color32, CornerRadius, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, pos2, vec2,
};

use super::{SpPalette, glyphs, icons, paint, primitives, w};

// ---------------------------------------------------------------------------
// Canonical TB-1d-3 CSS Geometry & Palette Tokens (single truth @ 1.42× DPR)
// ---------------------------------------------------------------------------

pub(crate) const REF_VIEWPORT_W_CSS: f32 = 1353.5;
pub(crate) const REF_VIEWPORT_H_CSS: f32 = 761.5;
pub(crate) const HEADER_HEIGHT_CSS: f32 = 40.0;
pub(crate) const FOOTER_HEIGHT_CSS: f32 = 41.5;
pub(crate) const HEADER_TITLE_X_CSS: f32 = 38.0;
pub(crate) const HEADER_TITLE_Y_CSS: f32 = 8.0;

// Summary / Preview stage (`tb1d3.controller.cfg.{summary,preview}.layout.json`)
pub(crate) const SUMMARY_STAGE_W_CSS: f32 = 833.0;
pub(crate) const SUMMARY_STAGE_H_CSS: f32 = 468.5;
pub(crate) const SUMMARY_ROW_W_CSS: f32 = 226.5;
pub(crate) const SUMMARY_ROW_H_CSS: f32 = 25.0;
pub(crate) const SUMMARY_ROW_TALL_H_CSS: f32 = 29.5;
pub(crate) const SUMMARY_ROW_PAD_CSS: f32 = 4.0;
pub(crate) const SUMMARY_ROW_RADIUS_CSS: f32 = 2.0;
pub(crate) const SUMMARY_GLYPH_W_CSS: f32 = 15.0;
pub(crate) const SUMMARY_GLYPH_H_CSS: f32 = 17.0;
pub(crate) const SUMMARY_DEVICE_X_CSS: f32 = 231.5;
pub(crate) const SUMMARY_DEVICE_Y_CSS: f32 = 25.5;
pub(crate) const SUMMARY_DEVICE_W_CSS: f32 = 370.5;
pub(crate) const SUMMARY_DEVICE_H_CSS: f32 = 298.0;
pub(crate) const SUMMARY_BOTTOM_Y_CSS: f32 = 323.5;
pub(crate) const SUMMARY_BOTTOM_ROW_STEP_CSS: f32 = 19.0;

// Editor two-column shell (`tb1d3.controller.cfg.{buttons,dpad,triggers,sticks,touchpads,gyroscopes,virtualmenus,actionsets}`)
pub(crate) const EDITOR_RAIL_W_CSS: f32 = 270.5;
pub(crate) const EDITOR_RAIL_ROW_H_CSS: f32 = 42.0;
pub(crate) const EDITOR_RAIL_PAD_X_CSS: f32 = 31.0;
pub(crate) const EDITOR_RAIL_ICON_IDLE_CSS: f32 = 20.0;
pub(crate) const EDITOR_RAIL_ICON_ACTIVE_CSS: f32 = 22.0;
pub(crate) const EDITOR_RAIL_ICON_GAP_CSS: f32 = 16.0;
pub(crate) const EDITOR_RAIL_ACTIVE_BAR_W_CSS: f32 = 1.41;
pub(crate) const EDITOR_RAIL_DIVIDER_GAP_CSS: f32 = 9.0;
pub(crate) const EDITOR_RAIL_PINNED_BOTTOM_Y_CSS: f32 = 619.5;
pub(crate) const EDITOR_PANE_PAD_TOP_CSS: f32 = 64.0;
pub(crate) const EDITOR_PANE_PAD_X_CSS: f32 = 38.0;
pub(crate) const EDITOR_PANE_PAD_BOTTOM_CSS: f32 = 62.0;
pub(crate) const EDITOR_CARD_MAX_W_CSS: f32 = 1007.0;
pub(crate) const EDITOR_CARD_H_CSS: f32 = 64.0;
pub(crate) const EDITOR_CARD_PAD_CSS: f32 = 12.0;
pub(crate) const EDITOR_CARD_GAP_CSS: f32 = 6.0;
pub(crate) const EDITOR_CARD_RADIUS_CSS: f32 = 2.0;
pub(crate) const EDITOR_TITLE_H_CSS: f32 = 28.0;
pub(crate) const EDITOR_TITLE_TO_FIRST_GAP_CSS: f32 = 10.0;
pub(crate) const EDITOR_SECTION_HEADING_H_CSS: f32 = 36.0;
pub(crate) const EDITOR_SECTION_TOP_GAP_CSS: f32 = 24.0;

// Binding + Gear inline control group (`200 + 10 + 40 = 250 CSS`)
pub(crate) const BINDING_BTN_W_CSS: f32 = 200.0;
pub(crate) const BINDING_GEAR_GAP_CSS: f32 = 10.0;
pub(crate) const GEAR_BTN_SIZE_CSS: f32 = 40.0;
pub(crate) const CONTROL_H_CSS: f32 = 40.0;
pub(crate) const STANDALONE_DROPDOWN_W_CSS: f32 = 250.0;
pub(crate) const INLINE_ACTION_BTN_W_CSS: f32 = 160.0;
pub(crate) const HELP_BTN_W_CSS: f32 = 40.0;
pub(crate) const HELP_BTN_H_CSS: f32 = 30.0;
pub(crate) const ACTIONSET_DUAL_BTN_GAP_CSS: f32 = 20.0;
pub(crate) const ROW_GLYPH_SIZE_CSS: f32 = 25.0;
pub(crate) const ROW_GLYPH_LABEL_GAP_CSS: f32 = 8.0;

// ChooseConfiguration pill bar (`tb1d3.controller.cfg.chooseconfiguration*.layout.json`)
pub(crate) const CHOOSE_PILL_Y_CSS: f32 = 52.0;
pub(crate) const CHOOSE_PILL_H_CSS: f32 = 34.0;
pub(crate) const CHOOSE_PILL_RADIUS_CSS: f32 = 64.0;
pub(crate) const CHOOSE_PILL_PAD_X_CSS: f32 = 16.0;
pub(crate) const CHOOSE_PILL_PAD_Y_CSS: f32 = 6.0;
pub(crate) const CHOOSE_PILL_GAP_CSS: f32 = 2.0;
pub(crate) const CHOOSE_BUMPER_SIZE_CSS: f32 = 32.0;
pub(crate) const CHOOSE_BUMPER_Y_CSS: f32 = 53.0;
pub(crate) const CHOOSE_LB_X_CSS: f32 = 164.5;
pub(crate) const CHOOSE_RB_X_CSS: f32 = 1157.0;
pub(crate) const CHOOSE_CONTENT_MAX_W_CSS: f32 = 564.0;
pub(crate) const CHOOSE_HEADING_Y_CSS: f32 = 108.5;
pub(crate) const CHOOSE_BODY_Y_CSS: f32 = 138.5;

// Exact sRGB / alpha colors from TB-1d-3 DOM & pixel measurements
pub(crate) const SUMMARY_FOCUS_BG: Color32 = Color32::from_rgb(0x3D, 0x44, 0x50);
pub(crate) const WIREFRAME_STROKE_COLOR: Color32 = Color32::from_rgb(0x56, 0x5E, 0x68);
pub(crate) const CARD_IDLE_BG: Color32 = SpPalette::GREYNEUTRAL_6; // #23262E
pub(crate) const CARD_FOCUSED_BG: Color32 = SpPalette::SETTINGS_FOCUS_END; // #383A41
pub(crate) const CONTROL_IDLE_BG: Color32 = SpPalette::SURFACE_TRANSLUCENT_15; // rgba(255,255,255,0.15) -> #44464D on #23262E
pub(crate) const CONTROL_FOCUSED_BG: Color32 = SpPalette::FOCUS_BG; // #FFFFFF
pub(crate) const CONTROL_FOCUSED_INK: Color32 = SpPalette::GREYNEUTRAL_6; // #23262E
pub(crate) const CONTROL_FOCUS_SHADOW: Color32 = Color32::from_rgba_unmultiplied_const(0, 0, 0, 64); // 0 4px 4px rgba(0,0,0,0.25)
pub(crate) const CONTROL_UNBOUND_BG: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 19); // 0.15 * 0.50 -> #33363E on #23262E
pub(crate) const CONTROL_UNBOUND_INK: Color32 = Color32::from_rgba_unmultiplied_const(0xDC, 0xDE, 0xDF, 128); // #DCDEDF @ 0.50
pub(crate) const CONTROL_DISABLED_BG: Color32 = Color32::from_rgba_unmultiplied_const(0x13, 0x14, 0x18, 102); // #131418 @ 0.40 -> #1D1F26
pub(crate) const CONTROL_DISABLED_INK: Color32 = Color32::from_rgba_unmultiplied_const(0xFF, 0xFF, 0xFF, 102); // #FFFFFF @ 0.40

// ---------------------------------------------------------------------------
// 1. Summary & Preview Page (`summary` & `preview`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SummaryDeviceKind {
    SteamDeck,
    Xbox,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SummaryCalloutRow<'a> {
    pub(crate) label: &'a str,
    pub(crate) glyph: glyphs::SteamGlyph,
    pub(crate) secondary_glyph: Option<glyphs::SteamGlyph>,
    pub(crate) focused: bool,
    pub(crate) tall: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SummaryCalloutGroup<'a> {
    pub(crate) heading: &'a str,
    pub(crate) mode_label: Option<&'a str>,
    pub(crate) rows: &'a [SummaryCalloutRow<'a>],
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SummaryLayout {
    pub(crate) view: Rect,
    pub(crate) header: Rect,
    pub(crate) stage_origin: Pos2,
    pub(crate) stage_scale: f32,
    pub(crate) device_rect: Rect,
    pub(crate) left_col_x: f32,
    pub(crate) right_col_x: f32,
    pub(crate) row_w: f32,
    pub(crate) bottom_y: f32,
}

impl SummaryLayout {
    pub(crate) fn compute(view: Rect, scale: f32) -> Self {
        let s = primitives::sanitize_scale(scale);
        let stage_scale = if primitives::rect_is_finite(view) && view.is_positive() {
            (view.width() / SUMMARY_STAGE_W_CSS).min(view.height() / SUMMARY_STAGE_H_CSS)
        } else {
            s
        };
        let stage_w = SUMMARY_STAGE_W_CSS * stage_scale;
        let stage_h = SUMMARY_STAGE_H_CSS * stage_scale;
        let stage_origin = pos2(
            view.center().x - stage_w * 0.5,
            view.top() + ((view.height() - stage_h) * 0.5).max(0.0),
        );
        let stage_rect = |x: f32, y: f32, w: f32, h: f32| {
            Rect::from_min_size(
                stage_origin + vec2(x * stage_scale, y * stage_scale),
                vec2(w * stage_scale, h * stage_scale),
            )
        };
        Self {
            view,
            header: Rect::from_min_size(view.min, vec2(view.width(), HEADER_HEIGHT_CSS * s)),
            stage_origin,
            stage_scale,
            device_rect: stage_rect(
                SUMMARY_DEVICE_X_CSS,
                SUMMARY_DEVICE_Y_CSS,
                SUMMARY_DEVICE_W_CSS,
                SUMMARY_DEVICE_H_CSS,
            ),
            left_col_x: stage_origin.x + 5.0 * stage_scale,
            right_col_x: stage_origin.x + 601.5 * stage_scale,
            row_w: SUMMARY_ROW_W_CSS * stage_scale,
            bottom_y: stage_origin.y + SUMMARY_BOTTOM_Y_CSS * stage_scale,
        }
    }

    pub(crate) fn side_row_rect(&self, is_left: bool, stage_y: f32, tall: bool) -> Rect {
        let x = if is_left {
            self.left_col_x
        } else {
            self.right_col_x
        };
        let h = if tall {
            SUMMARY_ROW_TALL_H_CSS
        } else {
            SUMMARY_ROW_H_CSS
        };
        Rect::from_min_size(
            pos2(x, self.stage_origin.y + stage_y * self.stage_scale),
            vec2(self.row_w, h * self.stage_scale),
        )
    }
}

pub(crate) fn paint_summary_callout_row(
    p: &Painter,
    rect: Rect,
    row: SummaryCalloutRow<'_>,
    is_left: bool,
    family: paint::GlyphFamily,
    stage_scale: f32,
) {
    if !primitives::rect_is_finite(rect) {
        return;
    }
    let cr = primitives::corner_radius(SUMMARY_ROW_RADIUS_CSS * stage_scale);
    if row.focused {
        p.rect_filled(rect, cr, SUMMARY_FOCUS_BG);
    }
    let pad = SUMMARY_ROW_PAD_CSS * stage_scale;
    let glyph_w = SUMMARY_GLYPH_W_CSS * stage_scale;
    let glyph_h = SUMMARY_GLYPH_H_CSS * stage_scale;
    let glyph_gap = 8.0 * stage_scale;
    let ink = if row.focused {
        SpPalette::HIGH_EMPHASIS
    } else {
        SpPalette::FIELD_LABEL
    };
    let font = w::font(10.0 * stage_scale);
    let cy = rect.center().y;

    let glyph_style = if family == paint::GlyphFamily::Xbox {
        glyphs::GlyphStyle::OdinFooterLight
    } else {
        glyphs::GlyphStyle::FooterLight
    };

    if is_left {
        let primary_rect = Rect::from_center_size(
            pos2(rect.right() - pad - glyph_w * 0.5, cy),
            vec2(glyph_w, glyph_h),
        );
        glyphs::paint_glyph(p, primary_rect, row.glyph, family, glyph_style, stage_scale);
        let mut text_right = primary_rect.left() - glyph_gap;
        if let Some(sec) = row.secondary_glyph {
            let sec_rect = Rect::from_center_size(
                pos2(text_right - glyph_w * 0.5, cy),
                vec2(glyph_w, glyph_h),
            );
            glyphs::paint_glyph(p, sec_rect, sec, family, glyph_style, stage_scale);
            text_right = sec_rect.left() - glyph_gap;
        }
        let max_w = (text_right - (rect.left() + pad)).max(1.0);
        if !row.label.is_empty() {
            paint::line(p, pos2(text_right, cy), Align2::RIGHT_CENTER, row.label, font, ink, max_w);
        }
    } else {
        let primary_rect = Rect::from_center_size(
            pos2(rect.left() + pad + glyph_w * 0.5, cy),
            vec2(glyph_w, glyph_h),
        );
        glyphs::paint_glyph(p, primary_rect, row.glyph, family, glyph_style, stage_scale);
        let mut text_left = primary_rect.right() + glyph_gap;
        if let Some(sec) = row.secondary_glyph {
            let sec_rect = Rect::from_center_size(
                pos2(text_left + glyph_w * 0.5, cy),
                vec2(glyph_w, glyph_h),
            );
            glyphs::paint_glyph(p, sec_rect, sec, family, glyph_style, stage_scale);
            text_left = sec_rect.right() + glyph_gap;
        }
        let max_w = ((rect.right() - pad) - text_left).max(1.0);
        if !row.label.is_empty() {
            paint::line(p, pos2(text_left, cy), Align2::LEFT_CENTER, row.label, font, ink, max_w);
        }
    }
}

/// Paint a side-column trackpad callout group (e.g., Steam Deck Left Trackpad / Right Trackpad
/// block below Select/Start in `tb1d3.controller.cfg.summary.png`).
pub(crate) fn paint_summary_side_group(
    p: &Painter,
    layout: &SummaryLayout,
    is_left: bool,
    stage_y: f32,
    group: SummaryCalloutGroup<'_>,
    focused: bool,
    family: paint::GlyphFamily,
) -> Rect {
    let s = layout.stage_scale;
    let pad = SUMMARY_ROW_PAD_CSS * s;
    let header_h = 20.0 * s;
    let mode_h = if group.mode_label.is_some() { 16.0 * s } else { 0.0 };
    let row_step = 17.0 * s;
    let total_h = pad * 2.0 + header_h + mode_h + group.rows.len() as f32 * row_step;
    let x = if is_left { layout.left_col_x } else { layout.right_col_x };
    let rect = Rect::from_min_size(
        pos2(x, layout.stage_origin.y + stage_y * s),
        vec2(layout.row_w, total_h),
    );
    if focused {
        p.rect_filled(rect, primitives::corner_radius(SUMMARY_ROW_RADIUS_CSS * s), SUMMARY_FOCUS_BG);
    }
    let align_x = if is_left { rect.right() - pad } else { rect.left() + pad };
    let align = if is_left { Align2::RIGHT_TOP } else { Align2::LEFT_TOP };
    let max_w = (rect.width() - pad * 2.0).max(1.0);
    let mut y = rect.top() + pad;
    paint::line(p, pos2(align_x, y), align, group.heading, w::font_bold(10.0 * s), SpPalette::GREYNEUTRAL_11, max_w);
    y += header_h;
    if let Some(mode) = group.mode_label {
        paint::line(p, pos2(align_x, y), align, mode, w::font(10.0 * s), SpPalette::FIELD_LABEL, max_w);
        y += mode_h;
    }
    for &row in group.rows {
        let row_rect = Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), row_step));
        paint_summary_callout_row(p, row_rect, row, is_left, family, s);
        y += row_step;
    }
    rect
}

/// Structural Steam Deck or Xbox controller wireframe diagram matching SteamOS
/// `controllerconfigurator/{summary,preview}` (`~1.5px #565E68` linework).
pub(crate) fn paint_device_wireframe(
    p: &Painter,
    rect: Rect,
    device: SummaryDeviceKind,
    scale: f32,
) {
    if !primitives::rect_is_finite(rect) {
        return;
    }
    let sw = (1.5 * (scale / 1.42).max(0.75)).clamp(1.0, 2.5);
    let stroke = Stroke::new(sw, WIREFRAME_STROKE_COLOR);
    let subtle = Stroke::new((sw * 0.85).max(1.0), WIREFRAME_STROKE_COLOR.gamma_multiply(0.8));

    match device {
        SummaryDeviceKind::SteamDeck => {
            let body = Rect::from_center_size(
                rect.center(),
                vec2(rect.width() * 0.98, rect.height() * 0.52),
            );
            let outer_r = primitives::corner_radius(body.height() * 0.24);
            p.rect_stroke(body, outer_r, stroke, StrokeKind::Inside);
            p.rect_stroke(
                body.shrink(sw * 2.4),
                primitives::corner_radius((body.height() * 0.20).max(2.0)),
                subtle,
                StrokeKind::Inside,
            );
            // Center 16:10 display bezel
            let screen = Rect::from_center_size(
                pos2(body.center().x, body.center().y + body.height() * 0.02),
                vec2(body.width() * 0.52, body.height() * 0.80),
            );
            p.rect_stroke(screen, CornerRadius::ZERO, stroke, StrokeKind::Inside);
            // Left & right square trackpads
            let pad_side = body.height() * 0.25;
            for side in [-1.0_f32, 1.0] {
                let pad_c = pos2(
                    body.center().x + side * body.width() * 0.355,
                    body.center().y + body.height() * 0.02,
                );
                let pad = Rect::from_center_size(pad_c, vec2(pad_side, pad_side));
                p.rect_stroke(pad, primitives::corner_radius(pad_side * 0.16), stroke, StrokeKind::Inside);
                // Analog sticks
                let stick_c = pos2(
                    body.center().x + side * body.width() * 0.34,
                    body.top() + body.height() * 0.24,
                );
                p.circle_stroke(stick_c, body.height() * 0.085, stroke);
                p.circle_stroke(stick_c, body.height() * 0.055, subtle);
                // STEAM / QAM pill outlines
                let pill_c = pos2(
                    body.center().x + side * body.width() * 0.32,
                    body.bottom() - body.height() * 0.28,
                );
                let pill = Rect::from_center_size(pill_c, vec2(body.width() * 0.06, body.height() * 0.06));
                p.rect_stroke(pill, primitives::corner_radius(pill.height() * 0.5), subtle, StrokeKind::Inside);
            }
            // Left D-pad cross outline
            let dp = pos2(body.left() + body.width() * 0.075, body.top() + body.height() * 0.22);
            let arm = body.height() * 0.10;
            let thick = arm * 0.42;
            p.rect_stroke(Rect::from_center_size(dp, vec2(arm * 1.9, thick)), CornerRadius::ZERO, subtle, StrokeKind::Inside);
            p.rect_stroke(Rect::from_center_size(dp, vec2(thick, arm * 1.9)), CornerRadius::ZERO, subtle, StrokeKind::Inside);
            // Right ABXY cluster circles
            let face_c = pos2(body.right() - body.width() * 0.075, body.top() + body.height() * 0.22);
            let fr = body.height() * 0.032;
            let fo = body.height() * 0.072;
            for (dx, dy) in [(0.0, -fo), (fo, 0.0), (0.0, fo), (-fo, 0.0)] {
                p.circle_stroke(face_c + vec2(dx, dy), fr, subtle);
            }
        }
        SummaryDeviceKind::Xbox => {
            let cx = rect.center().x;
            let cy = rect.center().y;
            let w = rect.width() * 0.96;
            let h = rect.height() * 0.92;
            let xy = |nx: f32, ny: f32| pos2(cx + nx * w * 0.5, cy + ny * h * 0.5);
            let silhouette = vec![
                xy(-0.38, -0.82),
                xy(-0.18, -0.76),
                xy(0.18, -0.76),
                xy(0.38, -0.82),
                xy(0.58, -0.68),
                xy(0.76, -0.18),
                xy(0.92, 0.42),
                xy(0.88, 0.78),
                xy(0.68, 0.92),
                xy(0.46, 0.74),
                xy(0.32, 0.36),
                xy(-0.32, 0.36),
                xy(-0.46, 0.74),
                xy(-0.68, 0.92),
                xy(-0.88, 0.78),
                xy(-0.92, 0.42),
                xy(-0.76, -0.18),
                xy(-0.58, -0.68),
            ];
            p.add(Shape::closed_line(silhouette, stroke));
            // Guide mark
            p.circle_stroke(xy(0.0, -0.56), w * 0.055, stroke);
            // Left upper stick & right lower stick
            for center in [xy(-0.46, -0.34), xy(0.24, 0.04)] {
                p.circle_stroke(center, w * 0.09, stroke);
                p.circle_stroke(center, w * 0.06, subtle);
            }
            // Left lower D-pad
            let dp = xy(-0.24, 0.04);
            let arm = w * 0.075;
            p.circle_stroke(dp, arm * 1.15, subtle);
            p.rect_stroke(Rect::from_center_size(dp, vec2(arm * 1.6, arm * 0.48)), CornerRadius::ZERO, subtle, StrokeKind::Inside);
            p.rect_stroke(Rect::from_center_size(dp, vec2(arm * 0.48, arm * 1.6)), CornerRadius::ZERO, subtle, StrokeKind::Inside);
            // Right ABXY diamond
            let abxy = xy(0.48, -0.34);
            let fo = w * 0.09;
            let fr = w * 0.036;
            for (dx, dy) in [(0.0, -fo), (fo, 0.0), (0.0, fo), (-fo, 0.0)] {
                p.circle_stroke(abxy + vec2(dx, dy), fr, subtle);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_summary_page(
    p: &Painter,
    view: Rect,
    scale: f32,
    device: SummaryDeviceKind,
    header_title: Option<&str>,
    family: paint::GlyphFamily,
    left_rows: &[SummaryCalloutRow<'_>],
    right_rows: &[SummaryCalloutRow<'_>],
    bottom_columns: &[SummaryCalloutGroup<'_>],
) -> SummaryLayout {
    let s = primitives::sanitize_scale(scale);
    let layout = SummaryLayout::compute(view, s);
    if !primitives::rect_is_finite(view) {
        return layout;
    }
    let clip = p.clip_rect().intersect(view);
    let p = p.with_clip_rect(clip);
    p.rect_filled(view, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);

    if let Some(title) = header_title {
        p.rect_filled(layout.header, CornerRadius::ZERO, SpPalette::BAR_TRANSLUCENT_BG);
        paint::line(
            &p,
            pos2(view.left() + HEADER_TITLE_X_CSS * s, layout.header.center().y),
            Align2::LEFT_CENTER,
            title,
            w::font_medium(16.0 * s),
            SpPalette::FIELD_LABEL,
            (view.width() - HEADER_TITLE_X_CSS * 2.0 * s).max(1.0),
        );
    }

    paint_device_wireframe(&p, layout.device_rect, device, layout.stage_scale);

    let start_y = match device {
        SummaryDeviceKind::SteamDeck => 62.0,
        SummaryDeviceKind::Xbox => 134.5,
    };
    let mut ly = start_y;
    for &row in left_rows {
        let rect = layout.side_row_rect(true, ly, row.tall);
        paint_summary_callout_row(&p, rect, row, true, family, layout.stage_scale);
        ly += if row.tall { SUMMARY_ROW_TALL_H_CSS } else { SUMMARY_ROW_H_CSS };
    }
    let mut ry = if device == SummaryDeviceKind::SteamDeck { 79.0 } else { 134.5 };
    for &row in right_rows {
        let rect = layout.side_row_rect(false, ry, row.tall);
        paint_summary_callout_row(&p, rect, row, false, family, layout.stage_scale);
        ry += if row.tall { SUMMARY_ROW_TALL_H_CSS } else { SUMMARY_ROW_H_CSS };
    }

    if !bottom_columns.is_empty() {
        let count = bottom_columns.len() as f32;
        let span = (SUMMARY_STAGE_W_CSS - 160.0) * layout.stage_scale;
        let col_w = (span / count).max(1.0);
        let start_x = layout.stage_origin.x + 80.0 * layout.stage_scale;
        let glyph_w = SUMMARY_GLYPH_W_CSS * layout.stage_scale;
        let glyph_h = SUMMARY_GLYPH_H_CSS * layout.stage_scale;
        let step = SUMMARY_BOTTOM_ROW_STEP_CSS * layout.stage_scale;
        for (idx, col) in bottom_columns.iter().enumerate() {
            let x = start_x + idx as f32 * col_w;
            let mut y = layout.bottom_y;
            paint::line(
                &p,
                pos2(x, y),
                Align2::LEFT_TOP,
                col.heading,
                w::font_bold(10.0 * layout.stage_scale),
                SpPalette::GREYNEUTRAL_11,
                col_w,
            );
            y += 20.0 * layout.stage_scale;
            if let Some(mode) = col.mode_label {
                paint::line(
                    &p,
                    pos2(x, y),
                    Align2::LEFT_TOP,
                    mode,
                    w::font(10.0 * layout.stage_scale),
                    SpPalette::FIELD_LABEL,
                    col_w,
                );
                y += 18.0 * layout.stage_scale;
            }
            let glyph_style = if family == paint::GlyphFamily::Xbox {
                glyphs::GlyphStyle::OdinFooterLight
            } else {
                glyphs::GlyphStyle::FooterLight
            };
            for row in col.rows {
                let g_rect = Rect::from_min_size(pos2(x, y), vec2(glyph_w, glyph_h));
                glyphs::paint_glyph(&p, g_rect, row.glyph, family, glyph_style, layout.stage_scale);
                paint::line(
                    &p,
                    pos2(g_rect.right() + 5.0 * layout.stage_scale, g_rect.center().y),
                    Align2::LEFT_CENTER,
                    row.label,
                    w::font(10.0 * layout.stage_scale),
                    SpPalette::FIELD_LABEL,
                    (col_w - glyph_w - 8.0 * layout.stage_scale).max(1.0),
                );
                y += step;
            }
        }
    }

    layout
}

// ---------------------------------------------------------------------------
// 2. Editor Subpages (8 Left-Rail Sections + 200+10+40 Binding/Gear Groups)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfiguratorNavTab {
    Buttons,
    Dpad,
    Triggers,
    Joysticks,
    Trackpads,
    Gyro,
    VirtualMenus,
    ActionSets,
}

impl ConfiguratorNavTab {
    pub(crate) const TOP_GROUP: [Self; 6] = [
        Self::Buttons,
        Self::Dpad,
        Self::Triggers,
        Self::Joysticks,
        Self::Trackpads,
        Self::Gyro,
    ];

    pub(crate) const BOTTOM_PINNED: [Self; 2] = [Self::VirtualMenus, Self::ActionSets];

    pub(crate) const ALL: [Self; 8] = [
        Self::Buttons,
        Self::Dpad,
        Self::Triggers,
        Self::Joysticks,
        Self::Trackpads,
        Self::Gyro,
        Self::VirtualMenus,
        Self::ActionSets,
    ];

    pub(crate) const fn is_bottom_pinned(self) -> bool {
        matches!(self, Self::VirtualMenus | Self::ActionSets)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct EditorShellLayout {
    pub(crate) view: Rect,
    pub(crate) scale: f32,
    pub(crate) header: Rect,
    pub(crate) rail: Rect,
    pub(crate) pane: Rect,
    pub(crate) content_x: f32,
    pub(crate) card_w: f32,
    pub(crate) title_rect: Rect,
    pub(crate) help_btn_rect: Rect,
    pub(crate) rail_divider_y: f32,
}

impl EditorShellLayout {
    pub(crate) fn compute(view: Rect, scale: f32) -> Self {
        let s = primitives::sanitize_scale(scale);
        let rail_w = (view.width() * 0.20)
            .max(240.0 * s)
            .min(EDITOR_RAIL_W_CSS * s)
            .min(view.width() * 0.34);
        let split_x = view.left() + rail_w;
        let rail = Rect::from_min_max(view.min, pos2(split_x, view.bottom()));
        let pane = Rect::from_min_max(pos2(split_x, view.top()), view.max);
        let pad_x = (EDITOR_PANE_PAD_X_CSS * s).min(pane.width() * 0.15);
        let card_w = (pane.width() - 2.0 * pad_x).clamp(1.0, EDITOR_CARD_MAX_W_CSS * s);
        let content_x = pane.center().x - card_w * 0.5;
        let title_rect = Rect::from_min_size(
            pos2(content_x, view.top() + EDITOR_PANE_PAD_TOP_CSS * s),
            vec2(card_w, EDITOR_TITLE_H_CSS * s),
        );
        let help_btn_rect = Rect::from_min_size(
            pos2(
                content_x + card_w - HELP_BTN_W_CSS * s,
                title_rect.top(),
            ),
            vec2(HELP_BTN_W_CSS * s, HELP_BTN_H_CSS * s),
        );
        let pinned_top = (view.bottom()
            - FOOTER_HEIGHT_CSS * s
            - 2.0 * EDITOR_RAIL_ROW_H_CSS * s
            - 16.5 * s)
            .max(view.top() + (HEADER_HEIGHT_CSS + 6.0 * EDITOR_RAIL_ROW_H_CSS + 16.0) * s);
        let rail_divider_y = pinned_top - EDITOR_RAIL_DIVIDER_GAP_CSS * s;

        Self {
            view,
            scale: s,
            header: Rect::from_min_size(view.min, vec2(view.width(), HEADER_HEIGHT_CSS * s)),
            rail,
            pane,
            content_x,
            card_w,
            title_rect,
            help_btn_rect,
            rail_divider_y,
        }
    }

    pub(crate) fn rail_tab_rect(&self, tab: ConfiguratorNavTab) -> Rect {
        let s = self.scale;
        let h = EDITOR_RAIL_ROW_H_CSS * s;
        let y = match tab {
            ConfiguratorNavTab::Buttons => self.view.top() + HEADER_HEIGHT_CSS * s,
            ConfiguratorNavTab::Dpad => self.view.top() + (HEADER_HEIGHT_CSS + 1.0 * EDITOR_RAIL_ROW_H_CSS) * s,
            ConfiguratorNavTab::Triggers => self.view.top() + (HEADER_HEIGHT_CSS + 2.0 * EDITOR_RAIL_ROW_H_CSS) * s,
            ConfiguratorNavTab::Joysticks => self.view.top() + (HEADER_HEIGHT_CSS + 3.0 * EDITOR_RAIL_ROW_H_CSS) * s,
            ConfiguratorNavTab::Trackpads => self.view.top() + (HEADER_HEIGHT_CSS + 4.0 * EDITOR_RAIL_ROW_H_CSS) * s,
            ConfiguratorNavTab::Gyro => self.view.top() + (HEADER_HEIGHT_CSS + 5.0 * EDITOR_RAIL_ROW_H_CSS) * s,
            ConfiguratorNavTab::VirtualMenus => self.rail_divider_y + EDITOR_RAIL_DIVIDER_GAP_CSS * s,
            ConfiguratorNavTab::ActionSets => self.rail_divider_y + EDITOR_RAIL_DIVIDER_GAP_CSS * s + h,
        };
        Rect::from_min_size(pos2(self.rail.left(), y), vec2(self.rail.width(), h))
    }

    pub(crate) fn first_content_y(&self) -> f32 {
        self.title_rect.bottom() + EDITOR_TITLE_TO_FIRST_GAP_CSS * self.scale
    }

    pub(crate) fn card_rect(&self, y: f32, height_css: f32) -> Rect {
        Rect::from_min_size(
            pos2(self.content_x, y),
            vec2(self.card_w, height_css * self.scale),
        )
    }

    pub(crate) fn actionset_dual_button_rects(&self, y: f32) -> (Rect, Rect) {
        let s = self.scale;
        let gap = ACTIONSET_DUAL_BTN_GAP_CSS * s;
        let btn_w = ((self.card_w - gap) * 0.5).max(1.0);
        let h = CONTROL_H_CSS * s;
        let left = Rect::from_min_size(pos2(self.content_x, y), vec2(btn_w, h));
        let right = Rect::from_min_size(pos2(left.right() + gap, y), vec2(btn_w, h));
        (left, right)
    }
}

/// Exact `200 + 10 + 40 CSS` right-side binding + gear control geometry inside a `1007 × 64 CSS`
/// Field card, flush-aligned with standalone `250 × 40 CSS` dropdowns and `160 × 40 CSS` buttons.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BindingRowControlLayout {
    pub(crate) card: Rect,
    pub(crate) primary_btn: Rect,
    pub(crate) gear_btn: Rect,
    pub(crate) standalone_dropdown: Rect,
    pub(crate) inline_action_btn: Rect,
    pub(crate) label_max_right: f32,
}

impl BindingRowControlLayout {
    pub(crate) fn compute(card: Rect, scale: f32) -> Self {
        let s = primitives::sanitize_scale(scale);
        let pad = EDITOR_CARD_PAD_CSS * s;
        let control_h = (CONTROL_H_CSS * s).min((card.height() - 4.0 * s).max(1.0));
        let cy = card.center().y;
        let right_edge = card.right() - pad;

        let gear_w = GEAR_BTN_SIZE_CSS * s;
        let gap = BINDING_GEAR_GAP_CSS * s;
        let binding_w = BINDING_BTN_W_CSS * s;
        let dropdown_w = STANDALONE_DROPDOWN_W_CSS * s;
        let action_w = INLINE_ACTION_BTN_W_CSS * s;

        let gear_btn = Rect::from_min_size(
            pos2(right_edge - gear_w, cy - control_h * 0.5),
            vec2(gear_w, control_h),
        );
        let primary_btn = Rect::from_min_size(
            pos2(gear_btn.left() - gap - binding_w, cy - control_h * 0.5),
            vec2(binding_w, control_h),
        );
        let standalone_dropdown = Rect::from_min_size(
            pos2(right_edge - dropdown_w, cy - control_h * 0.5),
            vec2(dropdown_w, control_h),
        );
        let inline_action_btn = Rect::from_min_size(
            pos2(right_edge - action_w, cy - control_h * 0.5),
            vec2(action_w, control_h),
        );
        let label_max_right = (primary_btn.left() - pad).max(card.left() + pad);

        Self {
            card,
            primary_btn,
            gear_btn,
            standalone_dropdown,
            inline_action_btn,
            label_max_right,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlVisualState {
    Normal,
    Focused,
    Unbound,
    Disabled,
}

fn control_colors(state: ControlVisualState) -> (Color32, Color32) {
    match state {
        ControlVisualState::Normal => (CONTROL_IDLE_BG, SpPalette::FIELD_LABEL),
        ControlVisualState::Focused => (CONTROL_FOCUSED_BG, CONTROL_FOCUSED_INK),
        ControlVisualState::Unbound => (CONTROL_UNBOUND_BG, CONTROL_UNBOUND_INK),
        ControlVisualState::Disabled => (CONTROL_DISABLED_BG, CONTROL_DISABLED_INK),
    }
}

pub(crate) fn paint_control_plate(
    p: &Painter,
    rect: Rect,
    state: ControlVisualState,
    scale: f32,
) -> Color32 {
    let s = primitives::sanitize_scale(scale);
    let cr = primitives::corner_radius(EDITOR_CARD_RADIUS_CSS * s);
    let (fill, ink) = control_colors(state);
    if state == ControlVisualState::Focused {
        let shadow = rect.translate(vec2(0.0, 4.0 * s));
        p.rect_filled(shadow, cr, CONTROL_FOCUS_SHADOW);
    }
    p.rect_filled(rect, cr, fill);
    ink
}

fn paint_down_chevron(p: &Painter, rect: Rect, ink: Color32, scale: f32) {
    let s = primitives::sanitize_scale(scale);
    let w = 13.4 * s;
    let h = 7.0 * s;
    let cx = rect.right() - 18.3 * s - w * 0.5;
    let cy = rect.center().y;
    let pts = vec![
        pos2(cx - w * 0.5, cy - h * 0.5),
        pos2(cx + w * 0.5, cy - h * 0.5),
        pos2(cx, cy + h * 0.5),
    ];
    p.add(Shape::convex_polygon(pts, ink, Stroke::NONE));
}

pub(crate) fn paint_rail_tab_icon(
    p: &Painter,
    rect: Rect,
    tab: ConfiguratorNavTab,
    ink: Color32,
    family: paint::GlyphFamily,
    scale: f32,
) {
    let s = primitives::sanitize_scale(scale);
    match tab {
        ConfiguratorNavTab::Buttons => {
            glyphs::paint_glyph(p, rect, glyphs::SteamGlyph::FaceConfirm, family, glyphs::GlyphStyle::FooterLight, s);
        }
        ConfiguratorNavTab::Dpad => {
            glyphs::paint_glyph(p, rect, glyphs::SteamGlyph::DpadHoriz, family, glyphs::GlyphStyle::FooterLight, s);
        }
        ConfiguratorNavTab::Triggers => {
            glyphs::paint_glyph(p, rect, glyphs::SteamGlyph::Lt, family, glyphs::GlyphStyle::FooterLight, s);
        }
        ConfiguratorNavTab::Joysticks => {
            glyphs::paint_glyph(p, rect, glyphs::SteamGlyph::LStick, family, glyphs::GlyphStyle::FooterLight, s);
        }
        ConfiguratorNavTab::Trackpads => {
            let side = rect.width().min(rect.height()) * 0.80;
            let r = Rect::from_center_size(rect.center(), vec2(side, side));
            p.rect_stroke(r, primitives::corner_radius(3.0 * s), Stroke::new((1.6 * s).max(1.0), ink), StrokeKind::Inside);
            p.circle_filled(rect.center(), side * 0.16, ink);
        }
        ConfiguratorNavTab::Gyro => {
            let r = rect.width().min(rect.height()) * 0.36;
            let sw = (1.5 * s).max(1.0);
            p.circle_stroke(rect.center(), r, Stroke::new(sw, ink));
            p.line_segment(
                [rect.center() - vec2(r * 1.35, 0.0), rect.center() + vec2(r * 1.35, 0.0)],
                Stroke::new(sw, ink),
            );
            p.line_segment(
                [rect.center() - vec2(0.0, r * 1.35), rect.center() + vec2(0.0, r * 1.35)],
                Stroke::new(sw, ink),
            );
        }
        ConfiguratorNavTab::VirtualMenus => {
            let cell = rect.width().min(rect.height()) * 0.34;
            let gap = rect.width().min(rect.height()) * 0.10;
            for (dx, dy) in [(-0.5, -0.5), (0.5, -0.5), (-0.5, 0.5), (0.5, 0.5)] {
                let c = rect.center() + vec2(dx * (cell + gap), dy * (cell + gap));
                p.rect_filled(Rect::from_center_size(c, vec2(cell, cell)), CornerRadius::ZERO, ink);
            }
        }
        ConfiguratorNavTab::ActionSets => {
            let side = rect.width().min(rect.height()) * 0.72;
            let r = Rect::from_center_size(rect.center(), vec2(side, side));
            p.rect_stroke(r, primitives::corner_radius(2.0 * s), Stroke::new((1.5 * s).max(1.0), ink), StrokeKind::Inside);
            let arm = side * 0.28;
            p.line_segment([r.center() - vec2(arm, 0.0), r.center() + vec2(arm, 0.0)], Stroke::new((1.5 * s).max(1.0), ink));
            p.line_segment([r.center() - vec2(0.0, arm), r.center() + vec2(0.0, arm)], Stroke::new((1.5 * s).max(1.0), ink));
        }
    }
}

/// Paint the shared two-column Configurator shell (`#2B2D33` left rail + `#1A1C21` pane +
/// `40 CSS rgba(0,0,0,0.5)` context header + 6 top tabs + bottom divider + 2 bottom-pinned tabs).
pub(crate) fn paint_editor_shell(
    p: &Painter,
    layout: &EditorShellLayout,
    header_title: &str,
    active_tab: ConfiguratorNavTab,
    rail_focused: bool,
    tab_labels: [&str; 8],
    family: paint::GlyphFamily,
) {
    let s = layout.scale;
    let clip = p.clip_rect().intersect(layout.view);
    let p = p.with_clip_rect(clip);

    p.rect_filled(layout.rail, CornerRadius::ZERO, SpPalette::PROPERTIES_NAV_BG);
    p.rect_filled(layout.pane, CornerRadius::ZERO, SpPalette::PROPERTIES_CONTENT_BG);

    // Translucent 40 CSS header overlay (composites #151619 left / #0D0E10 right)
    p.rect_filled(layout.header, CornerRadius::ZERO, SpPalette::BAR_TRANSLUCENT_BG);
    paint::line(
        &p,
        pos2(layout.view.left() + HEADER_TITLE_X_CSS * s, layout.header.center().y),
        Align2::LEFT_CENTER,
        header_title,
        w::font_medium(16.0 * s),
        SpPalette::FIELD_LABEL,
        (layout.view.width() - HEADER_TITLE_X_CSS * 2.0 * s).max(1.0),
    );

    // Bottom-pinned separator hairline (`x = 31..238.7 CSS`, `y = 610.6 CSS`)
    let div_inset = EDITOR_RAIL_PAD_X_CSS * s;
    let div_h = (1.0 * s).max(1.0);
    p.rect_filled(
        Rect::from_min_max(
            pos2(layout.rail.left() + div_inset, layout.rail_divider_y - div_h * 0.5),
            pos2(layout.rail.right() - div_inset, layout.rail_divider_y + div_h * 0.5),
        ),
        CornerRadius::ZERO,
        SpPalette::FIELD_SEPARATOR,
    );

    let bar_w = (EDITOR_RAIL_ACTIVE_BAR_W_CSS * s).max(1.0);
    for (idx, tab) in ConfiguratorNavTab::ALL.into_iter().enumerate() {
        let row = layout.rail_tab_rect(tab);
        let active = tab == active_tab;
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
        let icon_side = if active {
            EDITOR_RAIL_ICON_ACTIVE_CSS * s
        } else {
            EDITOR_RAIL_ICON_IDLE_CSS * s
        };
        let icon_x = row.left() + if active { 30.0 * s } else { 32.5 * s };
        let icon_rect = Rect::from_min_size(
            pos2(icon_x, row.center().y - icon_side * 0.5),
            vec2(icon_side, icon_side),
        );
        let ink = if active {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::GREYNEUTRAL_12
        };
        paint_rail_tab_icon(&p, icon_rect, tab, ink, family, s);
        let label_x = row.left() + if active { 69.5 * s } else { 68.5 * s };
        let label_w = (row.right() - label_x - 12.0 * s).max(1.0);
        paint::line(
            &p,
            pos2(label_x, row.center().y),
            Align2::LEFT_CENTER,
            tab_labels[idx],
            w::font(16.0 * s),
            ink,
            label_w,
        );
    }
}

pub(crate) fn paint_editor_page_title(
    p: &Painter,
    layout: &EditorShellLayout,
    title: &str,
    show_help_button: bool,
    help_focused: bool,
) {
    let s = layout.scale;
    let max_w = if show_help_button {
        (layout.help_btn_rect.left() - layout.title_rect.left() - 12.0 * s).max(1.0)
    } else {
        layout.title_rect.width()
    };
    paint::line(
        p,
        layout.title_rect.left_center(),
        Align2::LEFT_CENTER,
        title,
        w::font_bold(22.0 * s),
        SpPalette::HIGH_EMPHASIS,
        max_w,
    );
    if show_help_button {
        let state = if help_focused {
            ControlVisualState::Focused
        } else {
            ControlVisualState::Normal
        };
        let ink = paint_control_plate(p, layout.help_btn_rect, state, s);
        paint::line(
            p,
            layout.help_btn_rect.center(),
            Align2::CENTER_CENTER,
            icons::QUESTION,
            w::font_bold(16.0 * s),
            ink,
            layout.help_btn_rect.width(),
        );
    }
}

pub(crate) fn paint_editor_section_heading(
    p: &Painter,
    layout: &EditorShellLayout,
    y: f32,
    heading: &str,
) -> f32 {
    let s = layout.scale;
    let h = EDITOR_SECTION_HEADING_H_CSS * s;
    paint::line(
        p,
        pos2(layout.content_x, y + h * 0.5),
        Align2::LEFT_CENTER,
        heading,
        w::font_medium(16.0 * s),
        SpPalette::FIELD_LABEL,
        layout.card_w,
    );
    y + h
}

/// Paint one standard `1007 × 64 CSS` Configurator binding row with the exact
/// `200 + 10 + 40 CSS` right-hand binding button/dropdown + gear button group.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_binding_row_card(
    p: &Painter,
    card: Rect,
    scale: f32,
    row_focused: bool,
    glyph: Option<glyphs::SteamGlyph>,
    family: paint::GlyphFamily,
    row_label: &str,
    primary_label: &str,
    is_dropdown: bool,
    primary_state: ControlVisualState,
    gear_state: ControlVisualState,
) -> BindingRowControlLayout {
    let s = primitives::sanitize_scale(scale);
    let controls = BindingRowControlLayout::compute(card, s);
    let card_bg = if row_focused { CARD_FOCUSED_BG } else { CARD_IDLE_BG };
    p.rect_filled(card, primitives::corner_radius(EDITOR_CARD_RADIUS_CSS * s), card_bg);

    let pad = EDITOR_CARD_PAD_CSS * s;
    let mut left_x = card.left() + pad;
    if let Some(g) = glyph {
        let g_side = ROW_GLYPH_SIZE_CSS * s;
        let g_rect = Rect::from_min_size(
            pos2(left_x, card.center().y - g_side * 0.5),
            vec2(g_side, g_side),
        );
        glyphs::paint_glyph(p, g_rect, g, family, glyphs::GlyphStyle::FooterLight, s);
        left_x = g_rect.right() + ROW_GLYPH_LABEL_GAP_CSS * s;
    }
    if !row_label.is_empty() {
        let label_w = (controls.label_max_right - left_x).max(1.0);
        let label_ink = if row_focused {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::FIELD_LABEL
        };
        paint::line(
            p,
            pos2(left_x, card.center().y),
            Align2::LEFT_CENTER,
            row_label,
            w::font(16.0 * s),
            label_ink,
            label_w,
        );
    }

    // Primary 200 × 40 CSS binding button or behavior dropdown
    let primary_ink = paint_control_plate(p, controls.primary_btn, primary_state, s);
    if is_dropdown {
        let text_pad = 16.0 * s;
        let text_w = (controls.primary_btn.width() - text_pad - 36.0 * s).max(1.0);
        paint::line(
            p,
            pos2(controls.primary_btn.left() + text_pad, controls.primary_btn.center().y),
            Align2::LEFT_CENTER,
            primary_label,
            w::font(16.0 * s),
            primary_ink,
            text_w,
        );
        paint_down_chevron(p, controls.primary_btn, primary_ink, s);
    } else {
        let text_w = (controls.primary_btn.width() - 24.0 * s).max(1.0);
        paint::line(
            p,
            controls.primary_btn.center(),
            Align2::CENTER_CENTER,
            primary_label,
            w::font(16.0 * s),
            primary_ink,
            text_w,
        );
    }

    // 40 × 40 CSS square gear button (10 CSS right of primary_btn)
    let gear_ink = paint_control_plate(p, controls.gear_btn, gear_state, s);
    paint::line(
        p,
        controls.gear_btn.center(),
        Align2::CENTER_CENTER,
        icons::GEAR,
        w::font(18.0 * s),
        gear_ink,
        controls.gear_btn.width(),
    );

    controls
}

/// Paint a `1007 × 64 CSS` row with a standalone `250 × 40 CSS` dropdown
/// (e.g. Triggers Analog Output / Gyro Behavior), right-flush with `200 + 10 + 40`.
pub(crate) fn paint_standalone_dropdown_row(
    p: &Painter,
    card: Rect,
    scale: f32,
    row_focused: bool,
    row_label: &str,
    dropdown_label: &str,
    dropdown_state: ControlVisualState,
) -> BindingRowControlLayout {
    let s = primitives::sanitize_scale(scale);
    let controls = BindingRowControlLayout::compute(card, s);
    let card_bg = if row_focused { CARD_FOCUSED_BG } else { CARD_IDLE_BG };
    p.rect_filled(card, primitives::corner_radius(EDITOR_CARD_RADIUS_CSS * s), card_bg);

    let pad = EDITOR_CARD_PAD_CSS * s;
    let label_ink = if row_focused {
        SpPalette::HIGH_EMPHASIS
    } else {
        SpPalette::FIELD_LABEL
    };
    paint::line(
        p,
        pos2(card.left() + pad, card.center().y),
        Align2::LEFT_CENTER,
        row_label,
        w::font(16.0 * s),
        label_ink,
        (controls.standalone_dropdown.left() - card.left() - 2.0 * pad).max(1.0),
    );

    let ink = paint_control_plate(p, controls.standalone_dropdown, dropdown_state, s);
    let text_pad = 16.0 * s;
    paint::line(
        p,
        pos2(controls.standalone_dropdown.left() + text_pad, controls.standalone_dropdown.center().y),
        Align2::LEFT_CENTER,
        dropdown_label,
        w::font(16.0 * s),
        ink,
        (controls.standalone_dropdown.width() - text_pad - 36.0 * s).max(1.0),
    );
    paint_down_chevron(p, controls.standalone_dropdown, ink, s);
    controls
}

/// Paint a `1007 × 64 CSS` row with an inline `160 × 40 CSS` action button
/// (e.g. Gyro Calibrate / Virtual Menus Add Virtual Menu).
pub(crate) fn paint_inline_action_row(
    p: &Painter,
    card: Rect,
    scale: f32,
    row_focused: bool,
    row_label: &str,
    button_label: &str,
    button_state: ControlVisualState,
) -> BindingRowControlLayout {
    let s = primitives::sanitize_scale(scale);
    let controls = BindingRowControlLayout::compute(card, s);
    let card_bg = if row_focused { CARD_FOCUSED_BG } else { CARD_IDLE_BG };
    p.rect_filled(card, primitives::corner_radius(EDITOR_CARD_RADIUS_CSS * s), card_bg);

    let pad = EDITOR_CARD_PAD_CSS * s;
    if !row_label.is_empty() {
        let label_ink = if row_focused {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::FIELD_LABEL
        };
        paint::line(
            p,
            pos2(card.left() + pad, card.center().y),
            Align2::LEFT_CENTER,
            row_label,
            w::font(16.0 * s),
            label_ink,
            (controls.inline_action_btn.left() - card.left() - 2.0 * pad).max(1.0),
        );
    }

    let ink = paint_control_plate(p, controls.inline_action_btn, button_state, s);
    paint::line(
        p,
        controls.inline_action_btn.center(),
        Align2::CENTER_CENTER,
        button_label,
        w::font(16.0 * s),
        ink,
        (controls.inline_action_btn.width() - 24.0 * s).max(1.0),
    );
    controls
}

/// Paint an Action Set card row (`1007 × 64 CSS`, left ActionSets icon + label + right-aligned
/// `40 × 40 CSS` gear button at `x = 1263.5`, matching `tb1d3.controller.cfg.actionsets.png`).
pub(crate) fn paint_actionset_row_card(
    p: &Painter,
    card: Rect,
    scale: f32,
    row_focused: bool,
    set_label: &str,
    gear_state: ControlVisualState,
) -> BindingRowControlLayout {
    let s = primitives::sanitize_scale(scale);
    let controls = BindingRowControlLayout::compute(card, s);
    let card_bg = if row_focused { CARD_FOCUSED_BG } else { CARD_IDLE_BG };
    p.rect_filled(card, primitives::corner_radius(EDITOR_CARD_RADIUS_CSS * s), card_bg);

    let pad = EDITOR_CARD_PAD_CSS * s;
    let icon_side = 20.0 * s;
    let icon_rect = Rect::from_min_size(
        pos2(card.left() + pad, card.center().y - icon_side * 0.5),
        vec2(icon_side, icon_side),
    );
    let label_ink = if row_focused {
        SpPalette::HIGH_EMPHASIS
    } else {
        SpPalette::FIELD_LABEL
    };
    paint_rail_tab_icon(
        p,
        icon_rect,
        ConfiguratorNavTab::ActionSets,
        label_ink,
        paint::GlyphFamily::SteamDeck,
        s,
    );
    paint::line(
        p,
        pos2(icon_rect.right() + 10.0 * s, card.center().y),
        Align2::LEFT_CENTER,
        set_label,
        w::font(16.0 * s),
        label_ink,
        (controls.gear_btn.left() - icon_rect.right() - 20.0 * s).max(1.0),
    );
    let gear_ink = paint_control_plate(p, controls.gear_btn, gear_state, s);
    paint::line(
        p,
        controls.gear_btn.center(),
        Align2::CENTER_CENTER,
        icons::GEAR,
        w::font(18.0 * s),
        gear_ink,
        controls.gear_btn.width(),
    );
    controls
}

/// Paint ActionSets dual-column buttons (`493.5 × 40 CSS` each, `20 CSS` gap).
pub(crate) fn paint_actionset_dual_buttons(
    p: &Painter,
    layout: &EditorShellLayout,
    y: f32,
    left_label: &str,
    left_state: ControlVisualState,
    right_label: &str,
    right_state: ControlVisualState,
) -> (Rect, Rect) {
    let s = layout.scale;
    let (left, right) = layout.actionset_dual_button_rects(y);
    for (rect, label, state) in [(left, left_label, left_state), (right, right_label, right_state)] {
        let ink = paint_control_plate(p, rect, state, s);
        paint::line(
            p,
            rect.center(),
            Align2::CENTER_CENTER,
            label,
            w::font(16.0 * s),
            ink,
            (rect.width() - 24.0 * s).max(1.0),
        );
    }
    (left, right)
}

// ---------------------------------------------------------------------------
// 3. ChooseConfiguration / ChooseCommunity Pill Bar (`r = 64, h = 34 CSS`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub(crate) struct ChooseConfigCard<'a> {
    pub(crate) title: &'a str,
    pub(crate) subtitle: &'a str,
    pub(crate) author: Option<&'a str>,
    pub(crate) selected: bool,
    pub(crate) focused: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ChooseConfigLayout {
    pub(crate) view: Rect,
    pub(crate) scale: f32,
    pub(crate) header: Rect,
    pub(crate) lb_rect: Rect,
    pub(crate) rb_rect: Rect,
    pub(crate) pill_rects: Vec<Rect>,
    pub(crate) content_x: f32,
    pub(crate) content_w: f32,
    pub(crate) heading_y: f32,
    pub(crate) body_y: f32,
}

impl ChooseConfigLayout {
    pub(crate) fn compute(view: Rect, scale: f32, pill_widths_css: &[f32]) -> Self {
        let s = primitives::sanitize_scale(scale);
        let pill_h = CHOOSE_PILL_H_CSS * s;
        let pill_y = view.top() + CHOOSE_PILL_Y_CSS * s;
        let gap = CHOOSE_PILL_GAP_CSS * s;
        let total_pills_w: f32 = pill_widths_css.iter().map(|w| w * s).sum::<f32>()
            + gap * pill_widths_css.len().saturating_sub(1) as f32;
        let mut cursor_x = view.center().x - total_pills_w * 0.5;
        let mut pill_rects = Vec::with_capacity(pill_widths_css.len());
        for &w_css in pill_widths_css {
            let w = (w_css * s).max(pill_h);
            pill_rects.push(Rect::from_min_size(pos2(cursor_x, pill_y), vec2(w, pill_h)));
            cursor_x += w + gap;
        }
        let bumper_side = CHOOSE_BUMPER_SIZE_CSS * s;
        let bumper_y = view.top() + CHOOSE_BUMPER_Y_CSS * s;
        let span_half = (view.width() * 0.5).min(512.0 * s);
        let lb_x = (view.left() + CHOOSE_LB_X_CSS * s)
            .max(view.center().x - span_half)
            .min(pill_rects.first().map_or(view.center().x, |r| r.left() - bumper_side - 12.0 * s));
        let rb_x = (view.left() + CHOOSE_RB_X_CSS * s)
            .min(view.center().x + span_half - bumper_side)
            .max(pill_rects.last().map_or(view.center().x, |r| r.right() + 12.0 * s));
        let content_w = (view.width() - 64.0 * s).clamp(1.0, CHOOSE_CONTENT_MAX_W_CSS * s);
        let content_x = view.center().x - content_w * 0.5;

        Self {
            view,
            scale: s,
            header: Rect::from_min_size(view.min, vec2(view.width(), HEADER_HEIGHT_CSS * s)),
            lb_rect: Rect::from_min_size(pos2(lb_x, bumper_y), vec2(bumper_side, bumper_side)),
            rb_rect: Rect::from_min_size(pos2(rb_x, bumper_y), vec2(bumper_side, bumper_side)),
            pill_rects,
            content_x,
            content_w,
            heading_y: view.top() + CHOOSE_HEADING_Y_CSS * s,
            body_y: view.top() + CHOOSE_BODY_Y_CSS * s,
        }
    }
}

/// Measure and paint the official SteamOS `r = 64, h = 34 CSS` centered capsule tab strip
/// flanked by dynamic `LB`/`RB` (`L1`/`R1` / `Q`/`E`) glyphs. Used on ChooseConfiguration
/// and Action Set selectors (Overview).
pub(crate) fn paint_choose_config_pill_bar(
    p: &Painter,
    view: Rect,
    scale: f32,
    tabs: &[&str],
    active_index: usize,
    focused_index: Option<usize>,
    family: paint::GlyphFamily,
) -> ChooseConfigLayout {
    let s = primitives::sanitize_scale(scale);
    let pad_x = CHOOSE_PILL_PAD_X_CSS;
    let font = w::font_bold(12.0 * s);
    let widths_css: Vec<f32> = tabs
        .iter()
        .map(|label| {
            let text_w = paint::text_width(p, &label.to_uppercase(), font.clone()) / s;
            (text_w + 2.0 * pad_x + 24.0).max(89.0)
        })
        .collect();
    let layout = ChooseConfigLayout::compute(view, s, &widths_css);

    // Dynamic shoulder glyphs (respects SteamDeck / Xbox / PlayStation / Nintendo / Keyboard)
    glyphs::paint_glyph(p, layout.lb_rect, glyphs::SteamGlyph::Lb, family, glyphs::GlyphStyle::FooterLight, s);
    glyphs::paint_glyph(p, layout.rb_rect, glyphs::SteamGlyph::Rb, family, glyphs::GlyphStyle::FooterLight, s);

    // Full-capsule radius `r = 64 CSS` (clamped by CornerRadius to full semicircular caps)
    let pill_cr = primitives::corner_radius(CHOOSE_PILL_RADIUS_CSS * s);
    for (idx, (&label, &rect)) in tabs.iter().zip(layout.pill_rects.iter()).enumerate() {
        let focused = focused_index == Some(idx);
        let active = idx == active_index;
        let (fill, ink) = if focused {
            (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
        } else if active {
            (CONTROL_IDLE_BG, SpPalette::HIGH_EMPHASIS)
        } else {
            (Color32::TRANSPARENT, SpPalette::FIELD_LABEL)
        };
        if fill.a() > 0 {
            p.rect_filled(rect, pill_cr, fill);
        }
        let mut job = LayoutJob::default();
        job.append(
            &label.to_uppercase(),
            0.0,
            TextFormat {
                font_id: w::font_bold(12.0 * s),
                extra_letter_spacing: 0.5 * s,
                color: ink,
                ..Default::default()
            },
        );
        job.wrap.max_rows = 1;
        let galley = p.layout_job(job);
        let pos = Align2::CENTER_CENTER.anchor_size(rect.center(), galley.size()).min;
        p.galley(pos, galley, ink);
    }

    layout
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_choose_config_page(
    p: &Painter,
    view: Rect,
    scale: f32,
    header_title: &str,
    tabs: &[&str],
    active_tab: usize,
    focused_tab: Option<usize>,
    family: paint::GlyphFamily,
    section_heading: &str,
    cards: &[ChooseConfigCard<'_>],
    empty_message: &str,
) -> ChooseConfigLayout {
    let s = primitives::sanitize_scale(scale);
    let clip = p.clip_rect().intersect(view);
    let p = p.with_clip_rect(clip);
    p.rect_filled(view, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);

    let header = Rect::from_min_size(view.min, vec2(view.width(), HEADER_HEIGHT_CSS * s));
    p.rect_filled(header, CornerRadius::ZERO, SpPalette::BAR_TRANSLUCENT_BG);
    paint::line(
        &p,
        pos2(view.left() + HEADER_TITLE_X_CSS * s, header.center().y),
        Align2::LEFT_CENTER,
        header_title,
        w::font_medium(16.0 * s),
        SpPalette::FIELD_LABEL,
        (view.width() - HEADER_TITLE_X_CSS * 2.0 * s).max(1.0),
    );

    let layout = paint_choose_config_pill_bar(&p, view, s, tabs, active_tab, focused_tab, family);

    paint::line(
        &p,
        pos2(layout.content_x, layout.heading_y),
        Align2::LEFT_TOP,
        section_heading,
        w::font_medium(16.0 * s),
        SpPalette::HIGH_EMPHASIS,
        layout.content_w,
    );

    if cards.is_empty() {
        paint::line(
            &p,
            pos2(layout.content_x, layout.body_y),
            Align2::LEFT_TOP,
            empty_message,
            w::font(12.0 * s),
            SpPalette::GREYNEUTRAL_12,
            layout.content_w,
        );
    } else {
        let card_h = EDITOR_CARD_H_CSS * s;
        let gap = EDITOR_CARD_GAP_CSS * s;
        let cr = primitives::corner_radius(EDITOR_CARD_RADIUS_CSS * s);
        let pad = EDITOR_CARD_PAD_CSS * s;
        let mut y = layout.body_y;
        for card in cards {
            let rect = Rect::from_min_size(pos2(layout.content_x, y), vec2(layout.content_w, card_h));
            let (bg, title_ink, sub_ink) = if card.focused {
                (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK, SpPalette::GREYNEUTRAL_6)
            } else if card.selected {
                (SUMMARY_FOCUS_BG, SpPalette::HIGH_EMPHASIS, SpPalette::GREYNEUTRAL_12)
            } else {
                (CARD_IDLE_BG, SpPalette::FIELD_LABEL, SpPalette::GREYNEUTRAL_12)
            };
            p.rect_filled(rect, cr, bg);
            if card.selected && !card.focused {
                let bar = Rect::from_min_size(rect.min, vec2((3.0 * s).max(2.0), rect.height()));
                p.rect_filled(bar, CornerRadius::ZERO, SpPalette::BLUE_8);
            }
            let text_w = (rect.width() - 2.0 * pad).max(1.0);
            paint::line(
                &p,
                pos2(rect.left() + pad, rect.top() + pad),
                Align2::LEFT_TOP,
                card.title,
                w::font_semibold(16.0 * s),
                title_ink,
                text_w,
            );
            let meta = if let Some(author) = card.author {
                format!("{author} · {}", card.subtitle)
            } else {
                card.subtitle.to_owned()
            };
            paint::line(
                &p,
                pos2(rect.left() + pad, rect.top() + pad + 24.0 * s),
                Align2::LEFT_TOP,
                &meta,
                w::font(12.0 * s),
                sub_ink,
                text_w,
            );
            y += card_h + gap;
        }
    }

    layout
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steamos_1080p_screen() -> Rect {
        Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0))
    }

    #[test]
    fn tb1d3_summary_page_matches_focused_3d4450_r2_and_viewport_scaling() {
        let screen = steamos_1080p_screen();
        let s = super::super::STEAMOS_CONTROLLER_DPR;
        let ctx = egui::Context::default();
        let left_rows = [
            SummaryCalloutRow {
                label: "LB",
                glyph: glyphs::SteamGlyph::Lb,
                secondary_glyph: None,
                focused: true,
                tall: false,
            },
            SummaryCalloutRow {
                label: "LT",
                glyph: glyphs::SteamGlyph::Lt,
                secondary_glyph: None,
                focused: false,
                tall: true,
            },
        ];
        let right_rows = [SummaryCalloutRow {
            label: "RB",
            glyph: glyphs::SteamGlyph::Rb,
            secondary_glyph: None,
            focused: false,
            tall: false,
        }];
        let bottom = [
            SummaryCalloutGroup { heading: "D-Pad", mode_label: None, rows: &left_rows[..1] },
            SummaryCalloutGroup { heading: "Left Stick", mode_label: Some("Joystick"), rows: &[] },
            SummaryCalloutGroup { heading: "Gyro", mode_label: None, rows: &[] },
            SummaryCalloutGroup { heading: "Right Stick", mode_label: Some("Joystick"), rows: &[] },
            SummaryCalloutGroup { heading: "Face Buttons", mode_label: None, rows: &right_rows },
        ];
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                let layout = paint_summary_page(
                    ui.painter(),
                    screen,
                    s,
                    SummaryDeviceKind::SteamDeck,
                    Some("TUNIC Controller Settings"),
                    paint::GlyphFamily::SteamDeck,
                    &left_rows,
                    &right_rows,
                    &bottom,
                );
                // 833 x 468.5 stage scaled proportionally onto 1920x1080 (~2.305 px/unit)
                let focused = layout.side_row_rect(true, 62.0, false);
                assert!((focused.width() - 522.1).abs() < 0.5, "got {}", focused.width());
                assert!((focused.height() - 57.6).abs() < 0.5, "got {}", focused.height());
                assert!((focused.left() - 11.5).abs() < 0.5, "got {}", focused.left());
                assert!((focused.top() - 142.9).abs() < 0.5, "got {}", focused.top());
            },
        );
        out.textures_delta.clear();
        let focused_pill = out.shapes.iter().find_map(|shape| match &shape.shape {
            Shape::Rect(r) if r.fill == SUMMARY_FOCUS_BG => Some(r),
            _ => None,
        }).expect("summary focused pill #3D4450");
        assert_eq!(focused_pill.fill, Color32::from_rgb(0x3D, 0x44, 0x50));
        assert!(focused_pill.corner_radius.nw >= 4 && focused_pill.corner_radius.nw <= 6);
        assert!((SUMMARY_ROW_RADIUS_CSS - 2.0).abs() < f32::EPSILON);
    }

    #[test]
    fn tb1d3_editor_subpages_match_200_10_40_group_rail_and_focus_inversion() {
        let screen = steamos_1080p_screen();
        let s = super::super::STEAMOS_CONTROLLER_DPR;
        let layout = EditorShellLayout::compute(screen, s);

        // Exact CSS reference (1353.5 x 761.5 @ 1.0x): rail=270.5, pane=1083.0, card_w=1007.0
        let css_ref = EditorShellLayout::compute(
            Rect::from_min_size(pos2(0.0, 0.0), vec2(REF_VIEWPORT_W_CSS, REF_VIEWPORT_H_CSS)),
            1.0,
        );
        assert!((css_ref.rail.width() - 270.5).abs() < 0.05);
        assert!((css_ref.pane.width() - 1083.0).abs() < 0.05);
        assert!((css_ref.card_w - 1007.0).abs() < 0.05);
        assert!((css_ref.content_x - 308.5).abs() < 0.05);

        // 1920x1080 @ 1.42x DPR: rail ~384px, card_w fits 1920 - 384 - 2*53.96 = 1428.08px
        assert!((layout.rail.width() - 270.5 * s).abs() < 0.5);
        assert!((layout.card_w - 1007.0 * s).abs() < 2.0, "got {}", layout.card_w);
        assert!((layout.title_rect.top() - 64.0 * s).abs() < 0.5);
        assert!((layout.title_rect.height() - 28.0 * s).abs() < 0.5);
        // Bottom-pinned tabs sit above 41.5 CSS footer below divider
        let vm = layout.rail_tab_rect(ConfiguratorNavTab::VirtualMenus);
        let acts = layout.rail_tab_rect(ConfiguratorNavTab::ActionSets);
        assert!((vm.height() - 42.0 * s).abs() < 0.2);
        assert!((acts.top() - vm.bottom()).abs() < 0.1);
        assert!(layout.rail_divider_y < vm.top());
        assert!(acts.bottom() <= screen.bottom() - FOOTER_HEIGHT_CSS * s + 1.0);

        // Verify 200 + 10 + 40 CSS binding + gear group flush with 250 CSS dropdown
        let card = layout.card_rect(layout.first_content_y() + EDITOR_SECTION_HEADING_H_CSS * s, EDITOR_CARD_H_CSS);
        let controls = BindingRowControlLayout::compute(card, s);
        assert!((controls.primary_btn.width() - 200.0 * s).abs() < 0.05);
        assert!((controls.primary_btn.height() - 40.0 * s).abs() < 0.05);
        assert!((controls.gear_btn.left() - controls.primary_btn.right() - 10.0 * s).abs() < 0.05);
        assert!((controls.gear_btn.width() - 40.0 * s).abs() < 0.05);
        assert!((controls.gear_btn.height() - 40.0 * s).abs() < 0.05);
        assert!((controls.standalone_dropdown.width() - 250.0 * s).abs() < 0.05);
        assert!((controls.standalone_dropdown.left() - controls.primary_btn.left()).abs() < 0.05);
        assert!((controls.standalone_dropdown.right() - controls.gear_btn.right()).abs() < 0.05);
        assert!((controls.inline_action_btn.width() - 160.0 * s).abs() < 0.05);
        assert!((controls.inline_action_btn.right() - controls.gear_btn.right()).abs() < 0.05);

        // ActionSets dual buttons: 493.5 + 20 + 493.5 = 1007 CSS
        let (css_dual_l, css_dual_r) = css_ref.actionset_dual_button_rects(188.0);
        assert!((css_dual_l.width() - 493.5).abs() < 0.05);
        assert!((css_dual_r.left() - css_dual_l.right() - 20.0).abs() < 0.05);
        assert!((css_dual_r.width() - 493.5).abs() < 0.05);
        let (dual_l, dual_r) = layout.actionset_dual_button_rects(188.0 * s);
        assert!((dual_l.width() - 493.5 * s).abs() < 1.5);
        assert!((dual_r.left() - dual_l.right() - 20.0 * s).abs() < 0.1);
        assert!((dual_r.width() - 493.5 * s).abs() < 1.5);

        // Render and verify focus inversion (#FFFFFF + #23262E + shadow) & unbound/disabled states
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                let p = ui.painter();
                paint_editor_shell(
                    p, &layout, "TUNIC Controller Settings",
                    ConfiguratorNavTab::Buttons, true,
                    ["Buttons", "D-Pad", "Triggers", "Joysticks", "Trackpads", "Gyro", "Virtual Menus", "Action Sets"],
                    paint::GlyphFamily::Xbox,
                );
                paint_editor_page_title(p, &layout, "Buttons", true, false);
                let y = paint_editor_section_heading(p, &layout, layout.first_content_y(), "Face Buttons");
                paint_binding_row_card(
                    p, layout.card_rect(y, EDITOR_CARD_H_CSS), s, true,
                    Some(glyphs::SteamGlyph::FaceConfirm), paint::GlyphFamily::Xbox,
                    "A Button", "Jump", false,
                    ControlVisualState::Focused, ControlVisualState::Normal,
                );
                paint_binding_row_card(
                    p, layout.card_rect(y + (EDITOR_CARD_H_CSS + EDITOR_CARD_GAP_CSS) * s, EDITOR_CARD_H_CSS), s, false,
                    Some(glyphs::SteamGlyph::Lt), paint::GlyphFamily::Xbox,
                    "Full Pull", "Add Command", false,
                    ControlVisualState::Unbound, ControlVisualState::Disabled,
                );
                paint_standalone_dropdown_row(
                    p, layout.card_rect(y + 2.0 * (EDITOR_CARD_H_CSS + EDITOR_CARD_GAP_CSS) * s, EDITOR_CARD_H_CSS), s, false,
                    "Behavior", "None", ControlVisualState::Normal,
                );
                paint_inline_action_row(
                    p, layout.card_rect(y + 3.0 * (EDITOR_CARD_H_CSS + EDITOR_CARD_GAP_CSS) * s, EDITOR_CARD_H_CSS), s, false,
                    "Gyro Calibration", "Calibrate", ControlVisualState::Normal,
                );
                paint_actionset_dual_buttons(
                    p, &layout, y + 4.0 * (EDITOR_CARD_H_CSS + EDITOR_CARD_GAP_CSS) * s,
                    "Add Action Set", ControlVisualState::Normal,
                    "Global Action Set Options", ControlVisualState::Normal,
                );
            },
        );
        out.textures_delta.clear();
        let has_fill = |c: Color32| {
            out.shapes.iter().any(|shape| matches!(&shape.shape, Shape::Rect(r) if r.fill == c))
        };
        assert!(has_fill(SpPalette::PROPERTIES_NAV_BG), "rail #2B2D33");
        assert!(has_fill(SpPalette::PROPERTIES_CONTENT_BG), "pane #1A1C21");
        assert!(has_fill(SpPalette::BLUE_8), "active rail bar #1A9FFF");
        assert!(has_fill(CARD_FOCUSED_BG), "focused card #383A41");
        assert!(has_fill(CARD_IDLE_BG), "idle card #23262E");
        assert!(has_fill(CONTROL_FOCUSED_BG), "focused button #FFFFFF");
        assert!(has_fill(CONTROL_FOCUS_SHADOW), "focused button shadow");
        assert!(has_fill(CONTROL_UNBOUND_BG), "unbound button opacity 0.50");
        assert!(has_fill(CONTROL_DISABLED_BG), "disabled gear #131418 @ 0.40");
    }

    #[test]
    fn tb1d3_choose_config_pills_match_r64_h34_and_card_spacing() {
        let screen = steamos_1080p_screen();
        let s = super::super::STEAMOS_CONTROLLER_DPR;
        let ctx = egui::Context::default();
        let cards = [
            ChooseConfigCard {
                title: "Official Layout",
                subtitle: "Recommended gamepad layout",
                author: Some("Developer"),
                selected: true,
                focused: false,
            },
            ChooseConfigCard {
                title: "Community Gyro Aim",
                subtitle: "Flick stick + gyro",
                author: Some("Player"),
                selected: false,
                focused: true,
            },
        ];
        let mut captured_layout = None;
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                captured_layout = Some(paint_choose_config_page(
                    ui.painter(),
                    screen,
                    s,
                    "Load New Layout",
                    &["Templates", "Community Layouts", "Search"],
                    0,
                    None,
                    paint::GlyphFamily::PlayStation,
                    "Templates",
                    &cards,
                    "No layouts found",
                ));
            },
        );
        out.textures_delta.clear();
        let layout = captured_layout.expect("choose config layout");
        assert_eq!(layout.pill_rects.len(), 3);
        assert!((layout.pill_rects[0].top() - 52.0 * s).abs() < 0.2);
        assert!((layout.pill_rects[0].height() - 34.0 * s).abs() < 0.2);
        assert!((layout.pill_rects[1].left() - layout.pill_rects[0].right() - 2.0 * s).abs() < 0.2);
        assert!((layout.lb_rect.width() - 32.0 * s).abs() < 0.2);
        assert!((layout.rb_rect.width() - 32.0 * s).abs() < 0.2);
        assert!((layout.content_w - 564.0 * s).abs() < 0.5);

        // Verify r=64 CSS capsule corner radius on the active pill
        let active_pill = out.shapes.iter().find_map(|shape| match &shape.shape {
            Shape::Rect(r) if r.fill == CONTROL_IDLE_BG && (r.rect.height() - 34.0 * s).abs() < 1.0 => Some(r),
            _ => None,
        }).expect("active chooseconfig pill");
        assert_eq!(active_pill.corner_radius, primitives::corner_radius(64.0 * s));

        // Verify selected card uses #3D4450 and focused card uses #FFFFFF
        assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, Shape::Rect(r) if r.fill == SUMMARY_FOCUS_BG)));
        assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, Shape::Rect(r) if r.fill == SpPalette::FOCUS_BG)));
    }

    #[test]
    fn tb1d3_summary_side_trackpad_group_xbox_preview_and_actionset_row_paint_cleanly() {
        let screen = steamos_1080p_screen();
        let s = super::super::STEAMOS_CONTROLLER_DPR;
        let ctx = egui::Context::default();
        let pad_rows = [
            SummaryCalloutRow {
                label: "D-Pad Up",
                glyph: glyphs::SteamGlyph::DpadVert,
                secondary_glyph: None,
                focused: false,
                tall: false,
            },
            SummaryCalloutRow {
                label: "D-Pad Down",
                glyph: glyphs::SteamGlyph::DpadVert,
                secondary_glyph: None,
                focused: false,
                tall: false,
            },
        ];
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                let p = ui.painter();
                let layout = paint_summary_page(
                    p,
                    screen,
                    s,
                    SummaryDeviceKind::Xbox,
                    Some("TUNIC Controller Settings"),
                    paint::GlyphFamily::Xbox,
                    &pad_rows[..1],
                    &pad_rows[1..],
                    &[SummaryCalloutGroup {
                        heading: "Face Buttons",
                        mode_label: None,
                        rows: &[SummaryCalloutRow {
                            label: "A Button",
                            glyph: glyphs::SteamGlyph::FaceConfirm,
                            secondary_glyph: None,
                            focused: false,
                            tall: false,
                        }],
                    }],
                );
                let side = paint_summary_side_group(
                    p,
                    &layout,
                    true,
                    191.5,
                    SummaryCalloutGroup {
                        heading: "Left Trackpad",
                        mode_label: Some("As Joystick"),
                        rows: &pad_rows,
                    },
                    true,
                    paint::GlyphFamily::SteamDeck,
                );
                assert!((side.width() - SUMMARY_ROW_W_CSS * layout.stage_scale).abs() < 0.5);

                let ed = EditorShellLayout::compute(screen, s);
                let as_card = ed.card_rect(104.0 * s, EDITOR_CARD_H_CSS);
                let ctrl = paint_actionset_row_card(p, as_card, s, false, "Default", ControlVisualState::Normal);
                assert!((ctrl.gear_btn.width() - 40.0 * s).abs() < 0.05);
            },
        );
        out.textures_delta.clear();
        // Xbox face confirm glyph renders with PLAY_GREEN in Preview mode (dynamic GlyphFamily)
        assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, Shape::Rect(r) if r.fill == SpPalette::PLAY_GREEN)));
    }
}
