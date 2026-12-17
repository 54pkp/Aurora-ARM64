//! SteamOS / Steam Deck Game Mode visual geometry and `egui` painting helpers
//! for the Right QAM Sidebar (`380px` wide = `332px` pane + `48px` icon rail).

use super::paint;
use super::steam_skin::SpPalette;
use egui::{Align2, Color32, Painter, Rect, Stroke, StrokeKind, pos2, vec2};
use ui::widgets as w;

// ── Reference logical dimensions (at 100% / 1.0x scale) ───────────────────────

/// Total width of the right-docked Steam Deck QAM drawer (`332 + 48 = 380`).
pub const QAM_TOTAL_WIDTH: f32 = 380.0;
/// Width of the right-edge vertical icon tab rail.
pub const QAM_RAIL_WIDTH: f32 = 48.0;
/// Height of the QAM header strip at the top of the control pane.
pub const QAM_HEADER_HEIGHT: f32 = 52.0;
/// Height of the QAM footer hint strip at the bottom of the control pane.
pub const QAM_FOOTER_HEIGHT: f32 = 40.0;
/// Horizontal inner padding for controls inside the QAM scrollable pane.
pub const QAM_CONTENT_PAD_X: f32 = 16.0;
/// Live Steam Game Mode (`sp.css` `--tab-height: 64px`) height of each vertical icon rail tab.
pub const QAM_LIVE_TAB_HEIGHT: f32 = 64.0;
/// Width of the active-tab vertical accent indicator bar on the QAM rail.
pub const QAM_RAIL_INDICATOR_WIDTH: f32 = 3.0;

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
            qam_panel_bg: SpPalette::GREYNEUTRAL_6,
            qam_rail_bg: SpPalette::GREYNEUTRAL_2,
            qam_rail_divider: SpPalette::GREYNEUTRAL_8,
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
            active_rail_bg: SpPalette::GREYNEUTRAL_6,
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
    palette: &SteamSkinPalette,
) {
    if !rect_is_finite(rect) || rect.width() <= 0.5 || rect.height() <= 0.5 {
        return;
    }
    let s = sanitize_scale(scale);
    paint::line(
        painter,
        pos2(rect.left(), rect.center().y),
        Align2::LEFT_CENTER,
        title,
        w::font_semibold(12.5 * s),
        palette.text_section,
        rect.width().max(1.0),
    );
    let hairline_y = (rect.bottom() - 1.0 * s).max(rect.top());
    painter.line_segment(
        [pos2(rect.left(), hairline_y), pos2(rect.right(), hairline_y)],
        Stroke::new(1.0 * s, palette.divider_hairline),
    );
}

/// Hitbox & active-bar geometry for a single vertical icon button in the live
/// 6-tab (`64px` per tab) Steam Game Mode QAM right icon rail.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QamLiveRailSlot {
    pub rect: Rect,
    /// `3px`-wide `#1a9fff` vertical active indicator bar flush with the right edge of `rect`.
    pub indicator_rect: Rect,
}

/// Computes `tab_count` non-overlapping `64px`-tall vertical icon rail slots
/// inside `rail_rect`, clamping gracefully on compact viewports and guarding
/// non-finite rects or scales.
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
    let indicator_w = (QAM_RAIL_INDICATOR_WIDTH * s).min(rail_w * 0.25);

    (0..tab_count)
        .map(|i| {
            let y = rail_rect.top() + top_pad + i as f32 * tab_h;
            let rect = Rect::from_min_size(pos2(rail_rect.left(), y), vec2(rail_w, tab_h));
            let inset = (tab_h * 0.16).min(10.0 * s);
            let indicator_rect = Rect::from_min_max(
                pos2(rect.right() - indicator_w, rect.top() + inset),
                pos2(rect.right(), rect.bottom() - inset),
            );
            QamLiveRailSlot { rect, indicator_rect }
        })
        .collect()
}

/// Paints a single live QAM right-edge vertical icon rail button (`#0e141b` base,
/// `#1a9fff` `3px` right active bar, `#ffffff`/`#0e141b` focus fill).
pub fn paint_qam_rail_slot(
    painter: &Painter,
    slot: &QamLiveRailSlot,
    icon: &str,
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
    if active {
        painter.rect_filled(slot.indicator_rect, paint::radius(1.5 * s), palette.accent_blue);
    }
    let icon_color = if focused {
        palette.focus_text
    } else if active {
        palette.text_primary
    } else {
        palette.text_secondary
    };
    painter.text(
        slot.rect.center(),
        Align2::CENTER_CENTER,
        icon,
        w::font(21.0 * s),
        icon_color,
    );
}

/// Paints a Steam Game Mode QAM action/navigation row with crisp `#ffffff`/`#0e141b`
/// focus inversion and subtle `#2d323d` idle surface.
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
    let bg = if focused { palette.focus_fill } else { palette.value_pill_bg };
    let r = paint::radius(4.0 * s);
    painter.rect_filled(row_rect, r, bg);
    if !focused {
        painter.rect_stroke(row_rect, r, Stroke::new(1.0 * s, palette.divider_hairline), StrokeKind::Inside);
    }
    let pad_x = 12.0 * s;
    let fg = if focused {
        if danger { Color32::from_rgb(0xc6, 0x28, 0x28) } else { palette.focus_text }
    } else if danger {
        Color32::from_rgb(0xff, 0x73, 0x61)
    } else {
        palette.text_primary
    };
    let val_fg = if focused { palette.focus_subtext } else { palette.text_secondary };
    painter.text(pos2(row_rect.left() + pad_x, row_rect.center().y), Align2::LEFT_CENTER, icon, w::font(19.0 * s), fg);
    let value_w = if value.is_empty() {
        0.0
    } else {
        paint::text_width(painter, value, w::font_medium(14.0 * s)).min(row_rect.width() * 0.42)
    };
    let text_x = row_rect.left() + pad_x + 28.0 * s;
    let label_w = (row_rect.right() - pad_x - value_w - text_x - if value_w > 0.0 { 8.0 * s } else { 0.0 }).max(1.0);
    paint::line(
        painter,
        pos2(text_x, row_rect.center().y),
        Align2::LEFT_CENTER,
        label,
        w::font_medium(15.0 * s),
        fg,
        label_w,
    );
    if !value.is_empty() {
        paint::line(
            painter,
            pos2(row_rect.right() - pad_x, row_rect.center().y),
            Align2::RIGHT_CENTER,
            value,
            w::font_medium(14.0 * s),
            val_fg,
            value_w,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
                assert!(rect_is_finite(slot.indicator_rect));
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
    fn panels_palette_wcag_contrast_and_active_rail_differentiation() {
        let p = SteamSkinPalette::steam_deck_dark();
        assert_eq!(p.active_rail_bg, p.qam_panel_bg);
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
                assert!(rect_is_finite(slot.indicator_rect));
                assert!(valid_rail.contains_rect(slot.rect));
            }
            for pair in slots.windows(2) {
                assert!(!rects_strictly_overlap(pair[0].rect, pair[1].rect));
            }
        }
    }
}
