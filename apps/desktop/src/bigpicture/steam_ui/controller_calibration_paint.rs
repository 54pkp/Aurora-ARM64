//! Calibration readback visuals. Neither the software rasterizer nor this
//! painter owns a controller, a settings snapshot, focus, or write intents.

use super::{SpPalette, paint, primitives, w};
use egui::{Align2, Color32, CornerRadius, Painter, Pos2, Rect, Shape, Stroke, pos2, vec2};

// ---------------------------------------------------------------------------
// Official SteamOS TB-1d-3 Calibration Concentric Deadzone & Slider Tokens
// (1353.5 × 761.5 CSS px @ DPR 1.42 → 1920 × 1080 px)
// ---------------------------------------------------------------------------

/// Outer full-deflection ring radius: `91.5 CSS px` (`130 px` @ `1.42×`).
#[allow(dead_code)]
pub(crate) const CALIBRATION_OUTER_RADIUS_CSS: f32 = 91.5;
/// Default (`10000 / 32768`) inner deadzone ring radius: `28.9 CSS px` (`41 px` @ `1.42×`).
#[allow(dead_code)]
pub(crate) const CALIBRATION_DEFAULT_DEADZONE_RADIUS_CSS: f32 = 28.9;
/// Live stick position indicator dot diameter: `10.0 CSS px` (`14.2 px` @ `1.42×`).
#[allow(dead_code)]
pub(crate) const CALIBRATION_CENTER_DOT_DIAMETER_CSS: f32 = 10.0;

#[allow(dead_code)]
pub(crate) const CALIBRATION_OUTER_FILL: Color32 = Color32::from_rgb(0x3A, 0x40, 0x4C);
#[allow(dead_code)]
pub(crate) const CALIBRATION_OUTER_STROKE: Color32 = Color32::from_rgb(0x5E, 0x67, 0x71);
#[allow(dead_code)]
pub(crate) const CALIBRATION_INNER_FILL: Color32 = Color32::from_rgb(0x57, 0x78, 0x89);
#[allow(dead_code)]
pub(crate) const CALIBRATION_INNER_STROKE: Color32 = Color32::from_rgb(0x60, 0x6E, 0x7A);
#[allow(dead_code)]
pub(crate) const CALIBRATION_DOT_FILL: Color32 = Color32::from_rgb(0xE0, 0xE6, 0xEA);
#[allow(dead_code)]
pub(crate) const CALIBRATION_DOT_HALO: Color32 = Color32::from_rgb(0xB6, 0xC4, 0xCC);

#[allow(dead_code)]
pub(crate) const CALIBRATION_STAGE_X_CSS: f32 = 360.5;
#[allow(dead_code)]
pub(crate) const CALIBRATION_STAGE_Y_CSS: f32 = 71.0;
#[allow(dead_code)]
pub(crate) const CALIBRATION_STAGE_W_CSS: f32 = 428.0;
#[allow(dead_code)]
pub(crate) const CALIBRATION_STAGE_H_CSS: f32 = 309.0;
/// Left stick center `(533.0, 182.7)` relative to stage `(360.5, 71.0)`.
#[allow(dead_code)]
pub(crate) const CALIBRATION_LEFT_CENTER_OFFSET_CSS: (f32, f32) = (172.5, 111.7);
/// Right stick center `(592.8, 182.7)` relative to stage `(360.5, 71.0)`.
#[allow(dead_code)]
pub(crate) const CALIBRATION_RIGHT_CENTER_OFFSET_CSS: (f32, f32) = (232.3, 111.7);

#[allow(dead_code)]
pub(crate) const CALIBRATION_SLIDER_CARD_Y_CSS: f32 = 312.0;
#[allow(dead_code)]
pub(crate) const CALIBRATION_SLIDER_CARD_W_CSS: f32 = 1007.0;
#[allow(dead_code)]
pub(crate) const CALIBRATION_SLIDER_CARD_H_CSS: f32 = 100.0;
#[allow(dead_code)]
pub(crate) const CALIBRATION_SLIDER_TRACK_W_CSS: f32 = 983.0;
#[allow(dead_code)]
pub(crate) const CALIBRATION_SLIDER_TRACK_H_CSS: f32 = 6.0;
#[allow(dead_code)]
pub(crate) const CALIBRATION_SLIDER_TRACK_R_CSS: f32 = 3.0;
#[allow(dead_code)]
pub(crate) const CALIBRATION_SLIDER_THUMB_D_CSS: f32 = 24.0;
#[allow(dead_code)]
pub(crate) const CALIBRATION_DEFAULT_TRIANGLE_W_CSS: f32 = 13.4;
#[allow(dead_code)]
pub(crate) const CALIBRATION_DEFAULT_TRIANGLE_H_CSS: f32 = 7.7;
#[allow(dead_code)]
pub(crate) const CALIBRATION_DEFAULT_TRIANGLE_COLOR: Color32 = Color32::from_rgb(0x8B, 0x92, 0x9A);
#[allow(dead_code)]
pub(crate) const CALIBRATION_DEFAULT_DEADZONE_RAW: u16 = 10_000;
#[allow(dead_code)]
pub(crate) const CALIBRATION_SLIDER_MAX_RAW: u16 = 20_000;
#[allow(dead_code)]
pub(crate) const CALIBRATION_MAX_DEADZONE_RAW: u16 = 32_768;

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StickCalibrationSide {
    Left,
    Right,
}

/// Convert raw Steam deadzone (`0..=32768`, default `10000`) to inner circle radius in CSS px.
/// Matches official `tb1d3.controller.cal.{linputs,rinputs}` (`10000 -> 28.9 CSS` inside `91.5 CSS`).
#[allow(dead_code)]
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
#[allow(dead_code)]
pub(crate) fn calibration_deadzone_raw_from_fraction(fraction: f32) -> u16 {
    if !fraction.is_finite() || fraction <= 0.0 {
        return 0;
    }
    (fraction.clamp(0.0, 1.0) * f32::from(CALIBRATION_MAX_DEADZONE_RAW)).round() as u16
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct StickDeadzoneGaugeLayout {
    pub(crate) stage: Rect,
    pub(crate) center: Pos2,
    pub(crate) outer_radius: f32,
    pub(crate) dot_radius: f32,
    pub(crate) scale: f32,
}

#[allow(dead_code)]
impl StickDeadzoneGaugeLayout {
    pub(crate) fn compute(stage: Rect, side: StickCalibrationSide, scale: f32) -> Self {
        let s = primitives::sanitize_scale(scale);
        let (ox, oy) = match side {
            StickCalibrationSide::Left => CALIBRATION_LEFT_CENTER_OFFSET_CSS,
            StickCalibrationSide::Right => CALIBRATION_RIGHT_CENTER_OFFSET_CSS,
        };
        let fit = (stage.width() / CALIBRATION_STAGE_W_CSS)
            .min(stage.height() / CALIBRATION_STAGE_H_CSS)
            .min(s)
            .max(0.1);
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

/// Paint the official SteamOS Calibration concentric deadzone visualizer:
/// partial controller wireframe backdrop + outer `R=91.5 CSS #3A404C` (`#5E6771` stroke)
/// + inner `R=28.9 CSS #577889` (`#606E7A` stroke) + live `10 CSS #E0E6EA` center dot.
#[allow(dead_code)]
pub(crate) fn paint_stick_deadzone_gauge(
    p: &Painter,
    gauge: &StickDeadzoneGaugeLayout,
    side: StickCalibrationSide,
    deadzone_raw: u16,
    stick_xy: (f32, f32),
) {
    if !primitives::rect_is_finite(gauge.stage) {
        return;
    }
    let s = gauge.scale;
    let p = p.with_clip_rect(p.clip_rect().intersect(gauge.stage));

    // Translucent structural controller top-half silhouette aligned to the active stick
    let wire_stroke = Stroke::new((1.5 * s).clamp(1.0, 2.5), Color32::from_rgba_unmultiplied(0x56, 0x5E, 0x68, 170));
    let wire_subtle = Stroke::new((1.1 * s).clamp(1.0, 2.0), Color32::from_rgba_unmultiplied(0x56, 0x5E, 0x68, 110));
    let cx = gauge.center.x;
    let cy = gauge.center.y;
    let sign = match side {
        StickCalibrationSide::Left => 1.0_f32,
        StickCalibrationSide::Right => -1.0_f32,
    };
    let top_arc = vec![
        pos2(cx - sign * 135.0 * s, cy + 72.0 * s),
        pos2(cx - sign * 105.0 * s, cy - 68.0 * s),
        pos2(cx - sign * 62.0 * s, cy - 102.0 * s),
        pos2(cx + sign * 25.0 * s, cy - 104.0 * s),
        pos2(cx + sign * 155.0 * s, cy - 104.0 * s),
    ];
    p.add(Shape::line(top_arc, wire_stroke));
    // Secondary shoulder / opposite stick hint
    p.circle_stroke(pos2(cx + sign * 112.0 * s, cy + 4.0 * s), 26.0 * s, wire_subtle);
    p.circle_stroke(pos2(cx + sign * 112.0 * s, cy + 4.0 * s), 18.0 * s, wire_subtle);

    // Outer full-range ring (`R = 91.5 CSS`, fill `#3A404C`, `2px #5E6771` border)
    let outer_sw = (1.45 * s).clamp(1.5, 3.0);
    p.circle_filled(gauge.center, gauge.outer_radius, CALIBRATION_OUTER_FILL);
    p.circle_stroke(
        gauge.center,
        (gauge.outer_radius - outer_sw * 0.5).max(1.0),
        Stroke::new(outer_sw, CALIBRATION_OUTER_STROKE),
    );

    // Inner deadzone ring (`R = 28.9 CSS` at `10000`, fill `#577889`, `#606E7A` edge)
    let inner_r = gauge.inner_radius(deadzone_raw);
    if inner_r > 0.5 {
        p.circle_filled(gauge.center, inner_r, CALIBRATION_INNER_FILL);
        p.circle_stroke(
            gauge.center,
            inner_r,
            Stroke::new((1.0 * s).max(1.0), CALIBRATION_INNER_STROKE),
        );
    }

    // Live stick dot (`10 CSS` diameter = `5.0 CSS` radius, `#E0E6EA` + `#B6C4CC` halo)
    let (mut sx, mut sy) = stick_xy;
    if !sx.is_finite() { sx = 0.0; }
    if !sy.is_finite() { sy = 0.0; }
    let mag = sx.hypot(sy);
    if mag > 1.0 {
        sx /= mag;
        sy /= mag;
    }
    let travel = (gauge.outer_radius - gauge.dot_radius).max(0.0);
    let dot_pos = gauge.center + vec2(sx * travel, sy * travel);
    p.circle_filled(dot_pos, gauge.dot_radius + 1.0 * s, CALIBRATION_DOT_HALO);
    p.circle_filled(dot_pos, gauge.dot_radius, CALIBRATION_DOT_FILL);
}

/// Paint the official `1007 × 100 CSS` Calibration deadzone slider card
/// (`983 × 6 CSS r=3` track, `24 × 24 CSS` circular thumb, `#8B929A` default triangle,
/// top-right numeric readout, and `12/16 CSS #B8BCBF` description).
#[allow(clippy::too_many_arguments, dead_code)]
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
    let bg = if focused { SpPalette::SETTINGS_FOCUS_END } else { SpPalette::GREYNEUTRAL_6 };
    p.rect_filled(card, primitives::corner_radius(2.0 * s), bg);

    let pad = 12.0 * s;
    let inner_left = card.left() + pad;
    let inner_right = card.right() - pad;
    let inner_w = (inner_right - inner_left).max(1.0);
    let label_ink = if focused { SpPalette::HIGH_EMPHASIS } else { SpPalette::FIELD_LABEL };

    // Top header row: label left, numeric readout right (`y = card.top + 12 CSS`)
    let readout = deadzone_raw.to_string();
    paint::line(
        p,
        pos2(inner_left, card.top() + pad),
        Align2::LEFT_TOP,
        title,
        w::font(16.0 * s),
        label_ink,
        (inner_w - 72.0 * s).max(1.0),
    );
    paint::line(
        p,
        pos2(inner_right, card.top() + pad),
        Align2::RIGHT_TOP,
        &readout,
        w::font(16.0 * s),
        label_ink,
        72.0 * s,
    );

    // Full-width slider track (`983 × 6 CSS`, `r = 3 CSS`, `y = card.top + 51 CSS`)
    let track_h = CALIBRATION_SLIDER_TRACK_H_CSS * s;
    let track_y = card.top() + 51.0 * s;
    let track = Rect::from_min_size(pos2(inner_left, track_y), vec2(inner_w, track_h));
    let track_cr = primitives::corner_radius(CALIBRATION_SLIDER_TRACK_R_CSS * s);
    let max_raw = f32::from(max_slider_raw.max(1));
    let frac = (f32::from(deadzone_raw) / max_raw).clamp(0.0, 1.0);
    let default_frac = (f32::from(default_raw) / max_raw).clamp(0.0, 1.0);

    p.rect_filled(track, track_cr, SpPalette::SLIDER_TRACK_UNFILLED);
    let fill_w = track.width() * frac;
    if fill_w > 0.5 {
        p.rect_filled(Rect::from_min_size(track.min, vec2(fill_w, track_h)), track_cr, SpPalette::BLUE_8);
    }

    // Default-value inverted triangle (`13.4 × 7.7 CSS #8B929A`) directly above default tick
    let tri_w = CALIBRATION_DEFAULT_TRIANGLE_W_CSS * s;
    let tri_h = CALIBRATION_DEFAULT_TRIANGLE_H_CSS * s;
    let def_x = track.left() + track.width() * default_frac;
    let tri_tip_y = track.center().y - 12.0 * s;
    let triangle = vec![
        pos2(def_x - tri_w * 0.5, tri_tip_y - tri_h),
        pos2(def_x + tri_w * 0.5, tri_tip_y - tri_h),
        pos2(def_x, tri_tip_y),
    ];
    p.add(Shape::convex_polygon(triangle, CALIBRATION_DEFAULT_TRIANGLE_COLOR, Stroke::NONE));

    // Circular handle (`24 × 24 CSS`, `#FFFFFF`, `0 0 5px rgba(0,0,0,0.35)` rim)
    let thumb_r = (CALIBRATION_SLIDER_THUMB_D_CSS * 0.5) * s;
    let thumb_center = pos2(track.left() + fill_w, track.center().y);
    p.circle_filled(thumb_center, thumb_r + 1.0 * s, SpPalette::SHADOW_SUBTLE);
    p.circle_filled(thumb_center, thumb_r, SpPalette::FOCUS_BG);

    // Description text (`12/16 CSS #B8BCBF` at `y = card.top + 72 CSS`)
    if !description.is_empty() {
        paint::line(
            p,
            pos2(inner_left, card.top() + 72.0 * s),
            Align2::LEFT_TOP,
            description,
            w::font(12.0 * s),
            SpPalette::GREYNEUTRAL_12,
            inner_w,
        );
    }
    track
}

#[allow(dead_code)]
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

#[allow(dead_code)]
impl CalibrationPageLayout {
    pub(crate) fn compute(view: Rect, scale: f32) -> Self {
        let s = primitives::sanitize_scale(scale);
        let rail_w = (view.width() * 0.20)
            .max(240.0 * s)
            .min(270.5 * s)
            .min(view.width() * 0.34);
        let split_x = view.left() + rail_w;
        let rail = Rect::from_min_max(view.min, pos2(split_x, view.bottom()));
        let pane = Rect::from_min_max(pos2(split_x, view.top()), view.max);
        let pad_x = (38.0 * s).min(pane.width() * 0.15);
        let card_w = (pane.width() - 2.0 * pad_x).clamp(1.0, CALIBRATION_SLIDER_CARD_W_CSS * s);
        let content_x = pane.center().x - card_w * 0.5;
        let stage = Rect::from_min_size(
            pos2(
                view.left() + CALIBRATION_STAGE_X_CSS * s,
                view.top() + CALIBRATION_STAGE_Y_CSS * s,
            ),
            vec2(
                (CALIBRATION_STAGE_W_CSS * s).min((pane.width() - 24.0 * s).max(1.0)),
                CALIBRATION_STAGE_H_CSS * s,
            ),
        );
        let slider_card = Rect::from_min_size(
            pos2(content_x, view.top() + CALIBRATION_SLIDER_CARD_Y_CSS * s),
            vec2(card_w, CALIBRATION_SLIDER_CARD_H_CSS * s),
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
#[allow(clippy::too_many_arguments, dead_code)]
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
    let layout = CalibrationPageLayout::compute(view, scale);
    let s = layout.scale;
    let gauge = StickDeadzoneGaugeLayout::compute(layout.stage, active_side, s);
    if !primitives::rect_is_finite(view) {
        return (layout, gauge);
    }
    let p = p.with_clip_rect(p.clip_rect().intersect(view));
    p.rect_filled(layout.rail, CornerRadius::ZERO, SpPalette::PROPERTIES_NAV_BG);
    p.rect_filled(layout.pane, CornerRadius::ZERO, SpPalette::PROPERTIES_CONTENT_BG);

    // 40 CSS translucent header overlay (`#151619` left / `#0D0E10` right)
    p.rect_filled(layout.header, CornerRadius::ZERO, SpPalette::BAR_TRANSLUCENT_BG);
    paint::line(
        &p,
        pos2(view.left() + 38.0 * s, layout.header.center().y),
        Align2::LEFT_CENTER,
        header_title,
        w::font_medium(16.0 * s),
        SpPalette::FIELD_LABEL,
        (view.width() - 76.0 * s).max(1.0),
    );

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
        let label_x = row.left() + if active { 30.0 * s } else { 32.5 * s };
        paint::line(
            &p,
            pos2(label_x, row.center().y),
            Align2::LEFT_CENTER,
            label,
            w::font(16.0 * s),
            ink,
            (row.right() - label_x - 16.0 * s).max(1.0),
        );
    }

    paint_stick_deadzone_gauge(&p, &gauge, active_side, deadzone_raw, stick_xy);
    paint_calibration_slider_card(
        &p,
        layout.slider_card,
        s,
        slider_title,
        slider_desc,
        deadzone_raw,
        CALIBRATION_DEFAULT_DEADZONE_RAW,
        CALIBRATION_SLIDER_MAX_RAW,
        slider_focused,
    );

    (layout, gauge)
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
        let compact = width < 300.0 * scale;
        Self {
            back,
            view,
            left,
            width,
            top,
            scale,
            rows_top: back.bottom() + 10.0 * scale,
            row_h: if compact { 50.0 } else { 42.0 } * scale,
            compact,
        }
    }

    /// Passive row-only section positioned inside an existing Steam controller page,
    /// sharing the exact same row geometry, separator stroke, and compact breakpoint.
    pub(crate) fn for_section(view: Rect, left: f32, width: f32, rows_top: f32, scale: f32) -> Self {
        let compact = width < 300.0 * scale;
        Self {
            back: Rect::NOTHING,
            view,
            left,
            width,
            top: rows_top,
            scale,
            rows_top,
            row_h: if compact { 50.0 } else { 42.0 } * scale,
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
            let (name_y, value_y, name_width, value_width) = if self.compact {
                (4.0, 28.0, self.width, self.width)
            } else {
                (12.0, 12.0, self.width * 0.60, self.width * 0.37)
            };
            let pad_x = if self.compact { 0.0 } else { 12.0 * s };
            paint::line(
                &row,
                pos2(rect.left() + pad_x, rect.top() + name_y * s),
                Align2::LEFT_TOP,
                name,
                w::font(16.0 * s),
                SpPalette::FIELD_LABEL,
                (name_width - pad_x).max(1.0),
            );
            paint::line(
                &row,
                pos2(rect.right() - pad_x, rect.top() + value_y * s),
                Align2::RIGHT_TOP,
                value.as_ref(),
                w::font(16.0 * s),
                SpPalette::GREYNEUTRAL_12,
                (value_width - pad_x).max(1.0),
            );
        }

        self.rows_top + rows.len() as f32 * self.row_h - self.top + 18.0 * s
    }
}

#[cfg(test)]
mod tests {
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
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), ..Default::default()
            }, |ui| {
                layout.paint_deep_rows(ui.painter(), page, bound, Some(&snapshot), &labels);
            });
            out.textures_delta.clear();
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
        out.textures_delta.clear();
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
        for (page, valid, wrong_kind) in pages {
            let (missing_h, missing) = painted_deep_rows(&ctx, page, valid, None);
            assert_eq!(missing, ["Status", "Unavailable"], "{}", page.route_id());
            let rows = [controller_deep_bridge::ReadbackRow {
                label: "Do not display",
                value: controller_deep_bridge::ReadbackValue::Observed("not current"),
            }];
            let snapshot = controller_deep_bridge::PageReadback { page, scope: wrong_kind, rows: &rows };
            let (invalid_h, invalid) = painted_deep_rows(&ctx, page, wrong_kind, Some(&snapshot));
            assert_eq!(invalid, missing, "{}", page.route_id());
            assert_eq!(invalid_h, missing_h);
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
        let (observed_h, observed) = painted_deep_rows(&ctx, page, scope, Some(&snap));
        assert_eq!(observed, ["Sample", "0.000 dps", "Sensor", "Unknown", "Output", "Unsupported"]);
        for next in [
            ReadbackScope::Device { owner: 2, app: 42, visit: 7, instance: 3, observation: 9 },
            ReadbackScope::Device { owner: 1, app: 43, visit: 7, instance: 3, observation: 9 },
            ReadbackScope::Device { owner: 1, app: 42, visit: 8, instance: 3, observation: 9 },
            ReadbackScope::Device { owner: 1, app: 42, visit: 7, instance: 4, observation: 9 },
            ReadbackScope::Device { owner: 1, app: 42, visit: 7, instance: 3, observation: 10 },
        ] {
            let (stale_h, stale) = painted_deep_rows(&ctx, page, next, Some(&snap));
            assert_eq!(stale, ["Status", "Stale"]);
            assert!(stale_h < observed_h);
        }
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
            out.textures_delta.clear();
            let actual: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(t) => Some(t.galley.text()),
                _ => None,
            }).collect();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn compact_calibration_rows_do_not_change_back_hit_or_overlap() {
        let view = Rect::from_min_size(pos2(25.0, 10.0), vec2(250.0, 500.0));
        let narrow = CalibrationReadbackLayout::new(view, 20.0, 1.0);
        assert!(narrow.compact);
        assert_eq!(narrow.back.top(), 98.0);
        assert_eq!(narrow.back.height(), 44.0);
        assert_eq!(narrow.row_rect(0).top(), narrow.back.bottom() + 10.0);
        assert_eq!(narrow.row_rect(0).height(), 50.0);
        assert_eq!(narrow.row_rect(0).bottom(), narrow.row_rect(1).top());
        assert!(view.contains_rect(narrow.row_rect(6)));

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
            out.textures_delta.clear();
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
    }
}
