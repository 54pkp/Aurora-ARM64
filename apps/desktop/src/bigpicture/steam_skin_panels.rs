//! SteamOS / Steam Deck Game Mode visual geometry and `egui` painting helpers
//! for the right-docked Quick Access Menu.

use super::paint;
use super::steam_skin::SpPalette;
use egui::{Align2, Color32, Painter, Rect, Stroke, pos2};
#[cfg(test)]
use egui::vec2;
use ui::widgets as w;

// ── Reference logical dimensions (at 100% / 1.0x scale) ───────────────────────

/// Width of the right-edge vertical icon tab rail.
#[cfg(test)]
pub const QAM_RAIL_WIDTH: f32 = 48.0;
/// Horizontal inner padding for controls inside the QAM scrollable pane.
pub const QAM_CONTENT_PAD_X: f32 = 16.0;
/// Live Steam Game Mode (`sp.css` `--tab-height: 64px`) height of each vertical icon rail tab.
#[cfg(test)]
pub const QAM_LIVE_TAB_HEIGHT: f32 = 64.0;

// ── SteamOS / Steam Deck Game Mode palette ────────────────────────────────────

/// Exact SteamOS 3 / Steam Deck Game Mode dark slate palette for the QAM drawer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SteamSkinPalette {
    pub qam_panel_bg: Color32,
    pub qam_rail_bg: Color32,
    pub qam_rail_divider: Color32,
    pub focus_fill: Color32,
    pub focus_text: Color32,
    pub focus_subtext: Color32,
    pub accent_blue: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_section: Color32,
    pub divider_hairline: Color32,
    pub track_off: Color32,
    pub value_pill_bg: Color32,
    pub active_rail_bg: Color32,
}

impl Default for SteamSkinPalette {
    fn default() -> Self {
        Self::steam_deck_dark()
    }
}

impl SteamSkinPalette {
    /// Exact Steam Game Mode (`sp.css`) cool neutral-grey palette (single-source `SpPalette`).
    pub const fn steam_deck_dark() -> Self {
        Self {
            // The neutral base is continuous behind the rail and the body.
            qam_panel_bg: SpPalette::GREYNEUTRAL_2,
            qam_rail_bg: SpPalette::GREYNEUTRAL_2,
            qam_rail_divider: SpPalette::FIELD_SEPARATOR,
            focus_fill: SpPalette::FOCUS_BG,
            focus_text: SpPalette::FOCUS_INK,
            focus_subtext: SpPalette::GREYNEUTRAL_8,
            accent_blue: SpPalette::BLUE_8,
            text_primary: SpPalette::HIGH_EMPHASIS,
            text_secondary: SpPalette::GREYNEUTRAL_11,
            text_section: SpPalette::GREYNEUTRAL_11,
            divider_hairline: SpPalette::GREYNEUTRAL_8,
            track_off: SpPalette::GREYNEUTRAL_9,
            value_pill_bg: SpPalette::GREYNEUTRAL_7,
            active_rail_bg: SpPalette::SURFACE_TRANSLUCENT_20,
        }
    }
}

// ── Shared scale & geometry utilities ─────────────────────────────────────────

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.25, 4.0)
    } else {
        1.0
    }
}

fn rect_is_finite(r: Rect) -> bool {
    r.min.x.is_finite() && r.min.y.is_finite() && r.max.x.is_finite() && r.max.y.is_finite()
}

// ── Live QAM Rail & Row Painters ──────────────────────────────────────────────

/// Paints a QAM section header with uppercase-style muted label and hairline.
pub fn paint_qam_section_header(
    painter: &Painter,
    rect: Rect,
    title: &str,
    scale: f32,
    _palette: &SteamSkinPalette,
) {
    if !rect_is_finite(rect) || rect.width() <= 0.5 || rect.height() <= 0.5 {
        return;
    }
    let s = sanitize_scale(scale);
    super::steam_ui::primitives::sp_section_header(painter, rect, title, s);
    let hairline_y = (rect.bottom() - 1.0 * s).max(rect.top());
    painter.line_segment(
        [pos2(rect.left(), hairline_y), pos2(rect.right(), hairline_y)],
        Stroke::new(1.0 * s, SpPalette::FIELD_SEPARATOR),
    );
}

/// Hitbox geometry for a single vertical icon button in the live
/// 6-tab (`64px` per tab) Steam Game Mode QAM right icon rail.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QamLiveRailSlot {
    pub rect: Rect,
}

/// Computes `tab_count` non-overlapping `64px`-tall vertical icon rail slots
/// inside `rail_rect`, clamping gracefully on compact viewports and guarding
/// non-finite rects or scales.
#[cfg(test)]
pub fn compute_qam_live_rail_slots(rail_rect: Rect, tab_count: usize, scale: f32) -> Vec<QamLiveRailSlot> {
    if tab_count == 0 || !rect_is_finite(rail_rect) {
        return Vec::new();
    }
    let s = sanitize_scale(scale);
    let rail_w = rail_rect.width().max(0.0);
    let rail_h = rail_rect.height().max(0.0);
    let top_pad = (8.0 * s).min(rail_h * 0.05);
    let usable_h = (rail_h - top_pad * 2.0).max(0.0);
    let tab_h = (QAM_LIVE_TAB_HEIGHT * s).min(usable_h / tab_count as f32);

    (0..tab_count)
        .map(|i| {
            let y = rail_rect.top() + top_pad + i as f32 * tab_h;
            let rect = Rect::from_min_size(pos2(rail_rect.left(), y), vec2(rail_w, tab_h));
            QamLiveRailSlot { rect }
        })
        .collect()
}

/// Panel glyphs for real Steam QAM routes. Extensions never impersonate stock tabs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum QamRailGlyph {
    Notifications,
    Friends,
    Settings,
    Performance,
    Media,
    Help,
    #[cfg(target_os = "linux")]
    Decky,
}

fn paint_qam_glyph(p: &Painter, center: egui::Pos2, size: f32, glyph: QamRailGlyph, ink: Color32, cut: Color32) {
    if !size.is_finite() || size <= 0.0 {
        return;
    }
    let u = size / 24.0;
    let at = |x, y| center + egui::vec2(x, y) * u;
    let polygon = |positions: Vec<egui::Pos2>, fill| {
        p.add(egui::Shape::convex_polygon(positions, fill, Stroke::NONE));
    };
    match glyph {
        QamRailGlyph::Notifications => {
            p.circle_filled(at(0.0, -3.0), 6.0 * u, ink);
            polygon(vec![at(-6.0, -3.0), at(6.0, -3.0), at(7.5, 4.0), at(-7.5, 4.0)], ink);
            p.rect_filled(Rect::from_min_max(at(-8.5, 3.5), at(8.5, 6.0)), 1.0, ink);
            p.circle_filled(at(0.0, 8.1), 2.5 * u, ink);
        }
        QamRailGlyph::Friends => {
            p.circle_filled(at(-4.6, -4.4), 3.6 * u, ink);
            p.circle_filled(at(5.3, -4.9), 3.2 * u, ink);
            p.rect_filled(Rect::from_min_max(at(-10.0, 0.6), at(0.6, 7.8)), 2.0, ink);
            p.rect_filled(Rect::from_min_max(at(2.1, -0.2), at(9.7, 7.1)), 2.0, ink);
        }
        QamRailGlyph::Settings => {
            p.circle_filled(center, 8.1 * u, ink);
            for tooth in 0..8 {
                let theta = tooth as f32 * std::f32::consts::FRAC_PI_4;
                let (sin, cos) = theta.sin_cos();
                let normal = egui::vec2(cos, sin) * u;
                let tangent = egui::vec2(-sin, cos) * u;
                polygon(vec![
                    center + normal * 6.9 - tangent * 2.7,
                    center + normal * 10.0 - tangent * 1.9,
                    center + normal * 10.0 + tangent * 1.9,
                    center + normal * 6.9 + tangent * 2.7,
                ], ink);
            }
            p.circle_filled(center, 3.2 * u, cut);
        }
        QamRailGlyph::Performance => {
            p.circle_filled(center, 9.5 * u, ink);
            polygon(vec![at(2.3, -7.2), at(-3.6, 1.6), at(3.4, 1.6)], cut);
            polygon(vec![at(-1.8, 7.2), at(3.9, -1.8), at(-3.1, -1.8)], cut);
        }
        QamRailGlyph::Media => {
            p.circle_filled(at(-4.2, 6.1), 3.4 * u, ink);
            p.line_segment([at(-1.5, 5.8), at(-1.5, -8.1)], Stroke::new(2.4 * u, ink));
            p.line_segment([at(-1.5, -8.1), at(6.0, -5.0)], Stroke::new(2.4 * u, ink));
        }
        QamRailGlyph::Help => {
            p.circle_filled(at(0.0, -1.1), 8.4 * u, ink);
            polygon(vec![at(-2.5, 5.3), at(3.9, 5.3), at(-0.4, 10.0)], ink);
            p.line(vec![at(-2.1, -3.7), at(-1.6, -5.0), at(1.2, -5.2), at(2.4, -4.2),
                at(1.6, -2.7), at(0.0, -1.5), at(0.0, 0.1)], Stroke::new(1.4 * u, cut));
            p.circle_filled(at(0.0, 2.5), 0.95 * u, cut);
        }
        #[cfg(target_os = "linux")]
        QamRailGlyph::Decky => {
            p.text(center, Align2::CENTER_CENTER, ui::icons::PLUGS, w::font(size), ink);
        }
    }
}

fn qam_rail_glyph_base_size(slot: Rect, glyph: QamRailGlyph, scale: f32) -> f32 {
    let baseline = 24.0 * scale;
    if slot.height() < slot.width() {
        return baseline; // Compact rows keep the old size/cap.
    }
    // Native Odin's 90px rail has stock ink footprints from 35 to 41px
    // wide. Our normalized masks have different intrinsic sizes.
    let native_box = match glyph {
        QamRailGlyph::Notifications | QamRailGlyph::Friends | QamRailGlyph::Media | QamRailGlyph::Help => 50.0,
        QamRailGlyph::Settings => 45.6,
        QamRailGlyph::Performance => 48.0,
        #[cfg(target_os = "linux")]
        QamRailGlyph::Decky => return baseline,
    };
    baseline.max(slot.width() * (native_box / 90.0))
}

/// Paint the slot without changing its focus or hitbox.
pub(crate) fn paint_qam_rail_slot(
    painter: &Painter,
    slot: &QamLiveRailSlot,
    glyph: QamRailGlyph,
    active: bool,
    focused: bool,
    scale: f32,
    palette: &SteamSkinPalette,
) {
    let s = sanitize_scale(scale);
    if focused {
        painter.rect_filled(slot.rect, 0.0, palette.focus_fill);
    } else if active {
        painter.rect_filled(slot.rect, 0.0, palette.active_rail_bg);
    }
    let icon_color = if focused {
        palette.focus_text
    } else if active {
        palette.text_primary
    } else {
        palette.text_secondary
    };
    let base = qam_rail_glyph_base_size(slot.rect, glyph, s);
    let size = (base * if focused { 1.1 } else { 1.0 })
        .min(slot.rect.width() * 0.82)
        .min(slot.rect.height() * 0.91);
    let cut = if focused { palette.focus_fill } else { palette.qam_rail_bg };
    paint_qam_glyph(painter, slot.rect.center(), size, glyph, icon_color, cut);
}

/// The body retains its dark focus fill; the contrasting edge stays inside its hit target.
pub(super) fn paint_qam_focused_surface(p: &Painter, rect: Rect, radius: egui::CornerRadius, s: f32) {
    p.rect(rect, radius, SpPalette::GREYNEUTRAL_8,
        Stroke::new((2.0 * s).max(1.5), SpPalette::FOCUS_BG), egui::StrokeKind::Inside);
}

/// Flat fields keep their existing separator and rounded focus surface.
pub fn paint_qam_field_surface(p: &Painter, rect: Rect, focused: bool, scale: f32) {
    if !rect_is_finite(rect) || !rect.is_positive() { return; }
    if focused {
        let s = sanitize_scale(scale);
        paint_qam_focused_surface(p, rect, paint::radius((4.0 * s).min(rect.height() * 0.5)), s);
    }
    let stroke = Stroke::new(sanitize_scale(scale), SpPalette::FIELD_SEPARATOR);
    p.line_segment(
        [pos2(rect.left(), rect.bottom() - stroke.width * 0.5), pos2(rect.right(), rect.bottom() - stroke.width * 0.5)],
        stroke,
    );
}

// Budget the optional glyph and badge from the inner width, not the whole row.
fn action_columns(row: Rect, scale: f32, has_icon: bool, label_width: f32, value_width: f32) -> [Rect; 3] {
    let pad = (16.0 * scale).min(row.width() * 0.1);
    let left = row.left() + pad;
    let right = row.right() - pad;
    let width = (right - left).max(0.0);
    let icon_w = if has_icon { (28.0 * scale).min(width * 0.23) } else { 0.0 };
    let room = width - icon_w;
    let gap = if value_width > 0.0 { (8.0 * scale).min(width * 0.05) } else { 0.0 };
    let usable = (room - gap).max(0.0);
    let min_label = (usable - room * 0.47).max(0.0);
    let label_need = label_width.max(0.0);
    let value_need = value_width.max(0.0);
    let val_w = value_need.min(usable - label_need.min(min_label));
    let col = |a, b| Rect::from_min_max(pos2(a, row.top()), pos2(b, row.bottom()));
    let glyph = col(left, left + icon_w);
    // On a compact row the icon only needs the caption's line. Let a
    // badge that fits the full inner width borrow that gutter below it,
    // without shrinking either line or changing the caller's hit target.
    if has_icon && label_need > 0.0 && label_need <= room
        && value_need > room && value_need <= width && row.height() >= 38.0 * scale
    {
        let mid = row.center().y;
        return [
            Rect::from_min_max(glyph.min, pos2(glyph.right(), mid)),
            Rect::from_min_max(pos2(glyph.right(), row.top()), pos2(right, mid)),
            Rect::from_min_max(pos2(left, mid), pos2(right, row.bottom())),
        ];
    }
    // If a short caption and its full badge each fit, but not side by side,
    // use the two lines of the same hit target instead of shrinking the text.
    if label_need <= min_label && value_need > val_w && value_need <= room
        && row.height() >= 38.0 * scale
    {
        let mid = row.center().y;
        return [glyph,
            Rect::from_min_max(pos2(glyph.right(), row.top()), pos2(right, mid)),
            Rect::from_min_max(pos2(glyph.right(), mid), pos2(right, row.bottom()))];
    }
    [glyph, col(glyph.right(), right - val_w - gap), col(right - val_w, right)]
}

/// Paints a Steam Game Mode QAM action/navigation row with crisp `#ffffff`/`#0e141b`
/// rail distinction: body actions keep a dark capsule with an inset focus edge.
#[allow(clippy::too_many_arguments)]
pub fn paint_qam_action_row(
    painter: &Painter,
    row_rect: Rect,
    icon: &str,
    label: &str,
    value: &str,
    focused: bool,
    danger: bool,
    scale: f32,
    palette: &SteamSkinPalette,
) {
    let s = sanitize_scale(scale);
    if !rect_is_finite(row_rect) || !row_rect.is_positive() { return; }
    if focused {
        // Use the same capsule for fill and inset stroke; no separator crosses its ends.
        let radius = paint::radius(row_rect.width().min(row_rect.height()) * 0.5);
        paint_qam_focused_surface(painter, row_rect, radius, s);
    } else {
        paint_qam_field_surface(painter, row_rect, false, s);
    }
    let fg = if focused {
        if danger { Color32::from_rgb(0xff, 0x9f, 0x96) } else { palette.text_primary }
    } else if danger {
        Color32::from_rgb(0xff, 0x73, 0x61)
    } else {
        palette.text_primary
    };
    let val_fg = if focused { palette.text_primary } else { palette.text_secondary };
    paint_action_contents(painter, row_rect, icon, label, value, s, fg, val_fg);
}

/// Shared text geometry; the caller retains its skin's surface and focus behavior.
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_action_contents(
    painter: &Painter, row_rect: Rect, icon: &str, label: &str, value: &str,
    s: f32, fg: Color32, val_fg: Color32,
) {
    paint::qa_record_control(painter, row_rect, label);
    let cols = action_columns(row_rect, s, !icon.is_empty(),
        paint::text_width(painter, label, w::font_medium(15.0 * s)).ceil(),
        paint::text_width(painter, value, w::font_medium(14.0 * s)).ceil());
    for (col, text, font, color, align) in [
        (cols[0], icon, w::font(19.0 * s), fg, Align2::LEFT_CENTER),
        (cols[1], label, w::font_medium(15.0 * s), fg, Align2::LEFT_CENTER),
        (cols[2], value, w::font_medium(14.0 * s), val_fg, Align2::RIGHT_CENTER),
    ] {
        if text.is_empty() || col.width() < 1.0 { continue; }
        let p = painter.with_clip_rect(col.intersect(painter.clip_rect()));
        let x = if align == Align2::RIGHT_CENTER { col.right() } else { col.left() };
        paint::line(&p, pos2(x, col.center().y), align, text, font, color, col.width());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;

    #[test]
    fn w41a_qam_field_and_action_keep_their_fill_and_inset_focus_edge() {
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(1920., 1080.));
        let row = Rect::from_min_size(pos2(1380., 224.), vec2(510., 72.));
        for scale in [0.5_f32, 1.495] {
            for action in [false, true] {
                for focused in [false, true] {
                    let ctx = egui::Context::default();
                    let mut textures = FrameTextures::default();
                    let mut fonts = egui::FontDefinitions::default();
                    let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
                    fonts.families.insert(w::font_medium(14.).family, fallback);
                    ctx.set_fonts(fonts);
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        let p = ui.painter().with_clip_rect(row);
                        if action {
                            paint_qam_action_row(&p, row, "", "Profile", "", focused, false, scale, &SteamSkinPalette::default());
                        } else {
                            paint_qam_field_surface(&p, row, focused, scale);
                        }
                    });
                    textures.finish(&mut out);
                    let radius = paint::radius(if action { row.height() * 0.5 } else { 4.0 * scale });
                    let mut fills = 0;
                    let mut edges = 0;
                    for entry in &out.shapes {
                        let egui::Shape::Rect(r) = &entry.shape else { continue };
                        if r.fill == SpPalette::GREYNEUTRAL_8 {
                            assert_eq!((r.rect, r.corner_radius), (row, radius));
                            fills += 1;
                        }
                        if r.stroke.color == SpPalette::FOCUS_BG && r.stroke.width > 0.0 {
                            assert_eq!((r.rect, r.corner_radius), (row, radius));
                            assert_eq!(r.stroke_kind, egui::StrokeKind::Inside);
                            assert_eq!(r.stroke.width, (2.0 * scale).max(1.5));
                            assert!(entry.clip_rect.contains_rect(row));
                            edges += 1;
                        }
                    }
                    assert_eq!((fills, edges), if focused { (1, 1) } else { (0, 0) });
                }
            }
        }
    }

    #[test]
    fn w27_action_columns_stay_disjoint_for_long_values_and_missing_icons() {
        for width in [12.0, 90.0, 280.0, 510.0] {
            let row = Rect::from_min_size(pos2(42.0, 20.0), vec2(width, 44.0));
            for s in [1.0, 1.5] {
                for icon in [false, true] {
                    for value in [0.0, 1200.0] {
                        let [glyph, label, badge] = action_columns(row, s, icon, 1200.0, value);
                        assert!(row.contains_rect(label) && label.width() > 0.0);
                        assert!(glyph.right() <= label.left() && label.right() <= badge.left());
                        assert_eq!(glyph.width() > 0.0, icon);
                        assert_eq!(badge.width() > 0.0, value > 0.0);
                    }
                }
            }
        }
    }

    #[test]
    fn w36_refresh_lends_or_stacks_but_keeps_long_caption_share() {
        for width in [300.0, 348.0] {
            for s in [1.0, 1.5] {
                let row = Rect::from_min_size(pos2(10.0, 0.0), vec2(width, 48.0 * s));
                let short = 52.0 * s;
                let version = 125.0 * s;
                let [glyph, caption, badge] = action_columns(row, s, true, short, version);
                assert!(caption.width() >= short && badge.width() >= version);
                assert!(glyph.right() <= caption.left() && row.contains_rect(badge));
                assert!(caption.right() <= badge.left() || caption.bottom() <= badge.top());
                let [_, long, clipped] = action_columns(row, s, true, 1200.0, 1200.0);
                let room = width - 60.0 * s;
                assert!(long.width() >= room * 0.53 - 8.0 * s - 0.01);
                assert!(long.right() <= clipped.left());
            }
        }
    }

    #[test]
    fn w36_refresh_version_galley_is_not_elided_with_measured_fonts() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut defs = egui::FontDefinitions::default();
        let fallback = defs.families[&egui::FontFamily::Proportional].clone();
        defs.families.insert(w::font_medium(14.0).family, fallback);
        ctx.set_fonts(defs);
        let mut frame_output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for width in [300.0, 348.0] {
                for s in [1.0, 1.5] {
                    let row = Rect::from_min_size(pos2(0., 0.), vec2(width, 48. * s));
                    let p = ui.painter();
                    let label = "Refresh";
                    let value = "Decky Loader 3.2.0";
                    let label_w = paint::text_width(p, label, w::font_medium(15.0 * s)).ceil();
                    let value_w = paint::text_width(p, value, w::font_medium(14.0 * s)).ceil();
                    let [_, caption, badge] = action_columns(row, s, true, label_w, value_w);
                    assert!(caption.width() >= label_w && badge.width() >= value_w);
                    let mut job = egui::text::LayoutJob::simple(value.into(), w::font_medium(14. * s),
                        Color32::WHITE, badge.width());
                    job.wrap.max_rows = 1;
                    job.wrap.break_anywhere = true;
                    assert!(!p.layout_job(job).elided);
                }
            }
        });
        textures.finish(&mut frame_output);
    }

    use crate::bigpicture::steam_skin::wcag_contrast_ratio;

    fn rects_strictly_overlap(a: Rect, b: Rect) -> bool {
        a.left() < b.right() && a.right() > b.left() && a.top() < b.bottom() && a.bottom() > b.top()
    }

    #[test]
    fn qam_live_rail_slots_are_contained_non_overlapping_and_scale_correctly() {
        for (rail_h, scale) in [(800.0_f32, 1.0_f32), (1080.0_f32, 1.5_f32), (240.0_f32, 1.0_f32)] {
            let rail = Rect::from_min_size(pos2(1232.0, 0.0), vec2(QAM_RAIL_WIDTH * scale, rail_h));
            let slots = compute_qam_live_rail_slots(rail, 6, scale);
            assert_eq!(slots.len(), 6);
            for slot in &slots {
                assert!(rect_is_finite(slot.rect));
                assert!(slot.rect.left() >= rail.left() - 0.01);
                assert!(slot.rect.right() <= rail.right() + 0.01);
                assert!(slot.rect.top() >= rail.top() - 0.01);
                assert!(slot.rect.bottom() <= rail.bottom() + 0.01);
            }
            for pair in slots.windows(2) {
                assert!(!rects_strictly_overlap(pair[0].rect, pair[1].rect));
            }
        }
    }

    #[test]
    fn w14_qam_rail_stock_glyphs_are_bounded_shapes_instead_of_font_icons() {
        let palette = SteamSkinPalette::steam_deck_dark();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(820.0, 500.0));
        for glyph in [QamRailGlyph::Notifications, QamRailGlyph::Friends, QamRailGlyph::Settings,
            QamRailGlyph::Performance, QamRailGlyph::Help] {
            for (size, scale) in [(vec2(90.0, 122.0), 1.9), (vec2(22.0, 21.0), 1.5)] {
                let rect = Rect::from_min_size(pos2(180.0, 75.0), size);
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| paint_qam_rail_slot(ui.painter(), &QamLiveRailSlot { rect }, glyph, false, false, scale, &palette),
                );
                textures.finish(&mut out);
                assert!(out.shapes.len() >= 2, "{glyph:?}");
                for shape in &out.shapes {
                    assert!(!matches!(shape.shape, egui::Shape::Text(_)), "{glyph:?}");
                    assert!(rect.expand(0.01).contains_rect(shape.shape.visual_bounding_rect()), "{glyph:?}");
                }
            }
        }
    }


    #[test]
    fn w20_qam_stock_ink_bounds_follow_native_width_at_r9_frame_scale() {
        let palette = SteamSkinPalette::steam_deck_dark();
        let full = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let rect = Rect::from_min_size(pos2(1260.0, 175.5), vec2(90.0, 121.5));
        let slot = QamLiveRailSlot { rect };
        for (glyph, w, h) in [
            (QamRailGlyph::Notifications, 36.0, 41.0),
            (QamRailGlyph::Friends, 41.0, 34.0),
            (QamRailGlyph::Settings, 38.0, 38.0),
            (QamRailGlyph::Performance, 38.0, 38.0),
            (QamRailGlyph::Help, 35.0, 42.0),
        ] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(full), ..Default::default() },
                |ui| paint_qam_rail_slot(ui.painter(), &slot, glyph, false, false, 1.495, &palette),
            );
            textures.finish(&mut out);
            let mut ink = Rect::NOTHING;
            for shape in &out.shapes {
                assert!(!matches!(shape.shape, egui::Shape::Text(_)));
                ink = ink.union(shape.shape.visual_bounding_rect());
            }
            assert!(rect.contains_rect(ink));
            assert!((ink.width() - w).abs() <= 2.0, "{glyph:?} ink: {:?}", ink.size());
            assert!((ink.height() - h).abs() <= 2.0, "{glyph:?} ink: {:?}", ink.size());
            assert!((ink.center().x - rect.center().x).abs() < 1.5);
        }
    }

    #[test]
    fn w20_qam_compact_rail_and_focus_keep_their_original_limits() {
        let palette = SteamSkinPalette::steam_deck_dark();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1440.0, 1080.0));
        for (size, scale) in [(vec2(90.0, 42.0), 1.495), (vec2(22.0, 21.0), 1.5)] {
            let rect = Rect::from_min_size(pos2(920.0, 240.0), size);
            let s = 24.0 * scale;
            assert_eq!(qam_rail_glyph_base_size(rect, QamRailGlyph::Help, scale), s);
            for focused in [false, true] {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| paint_qam_rail_slot(ui.painter(), &QamLiveRailSlot { rect }, QamRailGlyph::Help,
                        false, focused, scale, &palette),
                );
                textures.finish(&mut out);
                assert!(out.shapes.iter().all(|shape| rect.expand(0.01).contains_rect(shape.shape.visual_bounding_rect())));
                let white_focus = out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Rect(r)
                    if r.rect == rect && r.fill == palette.focus_fill));
                assert_eq!(white_focus, focused);
            }
        }
        #[cfg(target_os = "linux")]
        assert_eq!(qam_rail_glyph_base_size(
            Rect::from_min_size(egui::Pos2::ZERO, vec2(90.0, 121.5)),
            QamRailGlyph::Decky, 1.495,
        ), 24.0 * 1.495);
    }

    #[test]
    fn w09_qam_rail_and_pane_share_the_official_dark_surface() {
        // Valve's JPEG samples the empty pane and rail as (13,20,28) after decoding.
        // Use the theme's nominal CSS colour, not the JPEG's one-channel quantization.
        let palette = SteamSkinPalette::steam_deck_dark();
        assert_eq!(palette.qam_rail_bg, Color32::from_rgb(14, 20, 27));
        assert_eq!(palette.qam_panel_bg, palette.qam_rail_bg);
        assert_eq!(palette.qam_rail_divider, SpPalette::FIELD_SEPARATOR);
        assert_ne!(palette.active_rail_bg, palette.qam_rail_bg);
        assert_ne!(palette.focus_fill, palette.qam_panel_bg);
    }

    #[test]
    fn panels_palette_wcag_contrast_and_active_rail_differentiation() {
        let p = SteamSkinPalette::steam_deck_dark();
        assert_eq!(p.active_rail_bg, SpPalette::SURFACE_TRANSLUCENT_20);
        assert!(wcag_contrast_ratio(p.qam_panel_bg, p.text_primary) >= 14.0);
        assert!(wcag_contrast_ratio(p.qam_panel_bg, p.text_secondary) >= 4.5);
        assert!(wcag_contrast_ratio(p.qam_panel_bg, p.text_section) >= 4.5);
        assert!(wcag_contrast_ratio(p.focus_fill, p.focus_text) >= 15.0);
        assert!(wcag_contrast_ratio(p.focus_fill, p.focus_subtext) >= 7.0);
        assert!(wcag_contrast_ratio(p.value_pill_bg, Color32::from_rgb(0xff, 0x73, 0x61)) >= 4.5);
        assert!(wcag_contrast_ratio(p.focus_fill, Color32::from_rgb(0xc6, 0x28, 0x28)) >= 4.5);
    }

    #[test]
    fn panels_guard_non_finite_scale_and_viewport() {
        let bad_rail = Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(f32::INFINITY, 800.0));
        assert!(compute_qam_live_rail_slots(bad_rail, 6, f32::NAN).is_empty());

        let valid_rail = Rect::from_min_size(pos2(1232.0, 0.0), vec2(QAM_RAIL_WIDTH, 800.0));
        for bad_scale in [f32::NAN, f32::INFINITY, 0.0, -1.5] {
            let slots = compute_qam_live_rail_slots(valid_rail, 6, bad_scale);
            assert_eq!(slots.len(), 6);
            for slot in &slots {
                assert!(rect_is_finite(slot.rect));
                assert!(valid_rail.contains_rect(slot.rect));
            }
            for pair in slots.windows(2) {
                assert!(!rects_strictly_overlap(pair[0].rect, pair[1].rect));
            }
        }
    }

    #[test]
    fn m47u_action_paint_contains_localized_text_and_the_current_focus_edge() {
        let palette = SteamSkinPalette::steam_deck_dark();
        let icon = ui::icons::MONITOR;
        let label = "Fréquence de rafraîchissement de l’écran";
        let value = "Mode de rafraîchissement automatique";
        for (scale, dpr) in [(1.0, 1.0), (1.0, 1.42), (1.5, 1.0), (1.5, 1.42)] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1024.0, 720.0));
            for width in [248.0, 510.0] {
                // Relayout and focus loss/return all use the same live font cache.
                for (focused, cover) in [(true, false), (false, true), (true, false)] {
                    let row = Rect::from_min_size(pos2(490.0, 160.0), vec2(width, 48.0 * scale));
                    let visible = if cover { row.shrink2(vec2(19.0 * scale, 2.0 * scale)) } else { row };
                    let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                    input.viewports.get_mut(&input.viewport_id).unwrap().native_pixels_per_point = Some(dpr);
                    let mut output = ctx.run_ui(input, |ui| {
                        paint_qam_action_row(&ui.painter().with_clip_rect(visible), row,
                            icon, label, value, focused, false, scale, &palette);
                    });
                    crate::test_textures::finish_frame(&ctx, &mut output);
                    let mut text = Vec::new();
                    let mut capsule = 0;
                    for clipped in &output.shapes {
                        match &clipped.shape {
                            egui::Shape::Text(t) if [icon, label, value].contains(&t.galley.text()) => {
                                let ink = t.visual_bounding_rect().intersect(clipped.clip_rect);
                                assert!(ink.is_positive() && visible.contains_rect(ink));
                                assert!(visible.contains_rect(clipped.clip_rect), "ancestor clip lost");
                                text.push((t.galley.text(), ink, t.galley.elided, t.fallback_color));
                            }
                            egui::Shape::Rect(r) if r.rect == row && r.fill == SpPalette::GREYNEUTRAL_8 => {
                                assert_eq!(r.stroke_kind, egui::StrokeKind::Inside);
                                assert_eq!(r.stroke, Stroke::new((2.0_f32 * scale).max(1.5), SpPalette::FOCUS_BG));
                                assert_eq!(r.corner_radius, paint::radius(row.height() * 0.5));
                                assert_eq!(clipped.clip_rect, visible);
                                capsule += 1;
                            }
                            _ => {}
                        }
                    }
                    assert_eq!(capsule, usize::from(focused), "obsolete focus outline");
                    assert_eq!(text.len(), 3, "{width} / {scale} / {dpr}");
                    for pair in text.windows(2) {
                        assert!(!rects_strictly_overlap(pair[0].1, pair[1].1), "text lanes overlap");
                    }
                    let caption = text.iter().find(|t| t.0 == label).unwrap();
                    let badge = text.iter().find(|t| t.0 == value).unwrap();
                    if width < 300.0 {
                        assert!(caption.2 && badge.2, "unfittable strings must be bounded");
                    }
                    assert_eq!(badge.3, if focused { palette.text_primary } else { palette.text_secondary });
                }
            }
        }
    }

    #[test]
    fn m47u_refresh_paints_the_whole_version_without_shrinking_the_focus_card() {
        let palette = SteamSkinPalette::steam_deck_dark();
        let icon = ui::icons::REFRESH;
        let label = "Refresh";
        let value = "Decky Loader 3.2.0";
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(820.0, 550.0));
        let mut stacked = 0;
        for (width, scale) in [(248.0, 1.5), (300.0, 1.5), (510.0, 1.0)] {
            let row = Rect::from_min_size(pos2(280.0, 50.0), vec2(width, 48.0 * scale));
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_qam_action_row(&ui.painter().with_clip_rect(row), row, icon, label, value, true, false, scale, &palette);
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            let text = |key| output.shapes.iter().find_map(|clipped| match &clipped.shape {
                egui::Shape::Text(t) if t.galley.text() == key => Some((t, clipped.clip_rect)),
                _ => None,
            }).unwrap();
            let (caption, cr) = text(label);
            let (badge, br) = text(value);
            assert!(!caption.galley.elided && !badge.galley.elided, "fitting full caption/version was elided");
            assert!(cr.contains_rect(caption.visual_bounding_rect()));
            assert!(br.contains_rect(badge.visual_bounding_rect()));
            assert!(!rects_strictly_overlap(cr, br));
            if cr.bottom() <= br.top() { stacked += 1; }
            assert!(output.shapes.iter().any(|p| matches!(&p.shape, egui::Shape::Rect(r)
                if r.rect == row && r.stroke.color == SpPalette::FOCUS_BG
                   && r.stroke_kind == egui::StrokeKind::Inside)));
        }
        assert!(stacked > 0, "compact fixture must exercise the real two-line planner");
    }
}
