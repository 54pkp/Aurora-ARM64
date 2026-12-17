//! SteamOS / Steam Deck Game Mode visual geometry and `egui` painting helpers
//! for the Right QAM Sidebar (`380px` wide) and Settings Dual-Pane View
//! (`280px` left category rail + scrollable setting rows).
//!
//! Pure layout math (`QamSkinLayout`, `SettingsDualPaneLayout`,
//! `compute_qam_layout`, `compute_settings_layout`, `PillToggleGeometry`,
//! `NotchSliderGeometry`) is decoupled from `egui::Painter` so every geometry
//! invariant can be verified headlessly across 1080p@150% and 800p@100%.

#![allow(dead_code)]

use super::paint;
use egui::{Align2, Color32, Painter, Pos2, Rect, Stroke, StrokeKind, pos2, vec2};
use ui::{icons, widgets as w};

// ── Reference logical dimensions (at 100% / 1.0x scale) ───────────────────────

/// Total width of the right-docked Steam Deck QAM drawer (`332 + 48 = 380`).
pub const QAM_TOTAL_WIDTH: f32 = 380.0;
/// Width of the right-edge vertical icon tab rail.
pub const QAM_RAIL_WIDTH: f32 = 48.0;
/// Width of the scrollable QAM control pane to the left of the icon rail.
pub const QAM_PANE_WIDTH: f32 = 332.0;
/// Height of the QAM header strip at the top of the control pane.
pub const QAM_HEADER_HEIGHT: f32 = 52.0;
/// Height of the QAM footer hint strip at the bottom of the control pane.
pub const QAM_FOOTER_HEIGHT: f32 = 40.0;
/// Horizontal inner padding for controls inside the QAM scrollable pane.
pub const QAM_CONTENT_PAD_X: f32 = 16.0;
/// Vertical inner padding for controls inside the QAM scrollable pane.
pub const QAM_CONTENT_PAD_Y: f32 = 12.0;
/// Height of each icon button on the right-edge vertical QAM rail (static 5-tab layout).
pub const QAM_TAB_BUTTON_HEIGHT: f32 = 48.0;
/// Live Steam Game Mode (`sp.css` `--tab-height: 64px`) height of each vertical icon rail tab.
pub const QAM_LIVE_TAB_HEIGHT: f32 = 64.0;
/// Vertical spacing between adjacent icon buttons on the QAM rail.
pub const QAM_TAB_BUTTON_GAP: f32 = 6.0;
/// Top margin above the first icon button on the QAM rail.
pub const QAM_RAIL_TOP_PAD: f32 = 16.0;
/// Width of the active-tab vertical accent indicator bar on the QAM rail.
pub const QAM_RAIL_INDICATOR_WIDTH: f32 = 3.0;

/// Width of the SteamOS pill toggle switch track.
pub const TOGGLE_WIDTH: f32 = 44.0;
/// Height of the SteamOS pill toggle switch track.
pub const TOGGLE_HEIGHT: f32 = 24.0;
/// Inset between the pill toggle track edge and its circular knob.
pub const TOGGLE_KNOB_INSET: f32 = 3.0;

/// Track height for SteamOS segmented notch sliders.
pub const SLIDER_TRACK_HEIGHT: f32 = 6.0;
/// Circular thumb radius for SteamOS segmented notch sliders.
pub const SLIDER_THUMB_RADIUS: f32 = 9.0;
/// Height of each vertical notch tick mark on a segmented slider.
pub const SLIDER_NOTCH_HEIGHT: f32 = 12.0;

/// Width of the left category navigation rail in the Settings Dual-Pane view.
pub const SETTINGS_RAIL_WIDTH: f32 = 280.0;
/// Height of the Settings top header bar.
pub const SETTINGS_TOP_BAR_HEIGHT: f32 = 56.0;
/// Height of the Settings bottom action-hint footer bar.
pub const SETTINGS_FOOTER_HEIGHT: f32 = 42.0;
/// Height of each category item in the left Settings navigation rail.
pub const SETTINGS_CATEGORY_ROW_HEIGHT: f32 = 44.0;
/// Vertical gap between category rows in the left Settings navigation rail.
pub const SETTINGS_CATEGORY_ROW_GAP: f32 = 2.0;
/// Top padding inside the left Settings navigation rail.
pub const SETTINGS_RAIL_PAD_Y: f32 = 12.0;
/// Horizontal inset inside the left Settings navigation rail.
pub const SETTINGS_RAIL_PAD_X: f32 = 12.0;
/// Standard height of a single setting row in the right Settings pane.
pub const SETTINGS_ROW_HEIGHT: f32 = 56.0;
/// Taller height for a setting row that includes a secondary description line.
pub const SETTINGS_ROW_SUBLABEL_HEIGHT: f32 = 68.0;
/// Horizontal padding inside the right Settings scrollable pane.
pub const SETTINGS_CONTENT_PAD_X: f32 = 32.0;
/// Vertical padding inside the right Settings scrollable pane.
pub const SETTINGS_CONTENT_PAD_Y: f32 = 16.0;
/// Height of a right-aligned value pill inside a Settings row.
pub const SETTINGS_VALUE_PILL_HEIGHT: f32 = 30.0;

// ── SteamOS / Steam Deck Game Mode palette ────────────────────────────────────

/// Exact SteamOS 3 / Steam Deck Game Mode dark slate palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SteamSkinPalette {
    pub backdrop_scrim: Color32,
    pub qam_panel_bg: Color32,
    pub qam_rail_bg: Color32,
    pub qam_rail_divider: Color32,
    pub settings_bg: Color32,
    pub settings_rail_bg: Color32,
    pub focus_fill: Color32,
    pub focus_text: Color32,
    pub focus_subtext: Color32,
    pub accent_blue: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_section: Color32,
    pub divider_hairline: Color32,
    pub track_off: Color32,
    pub notch_tick: Color32,
    pub knob_color: Color32,
    pub value_pill_bg: Color32,
    pub value_pill_bg_focused: Color32,
    pub active_rail_bg: Color32,
}

impl Default for SteamSkinPalette {
    fn default() -> Self {
        Self::steam_deck_dark()
    }
}

impl SteamSkinPalette {
    /// Exact Steam Game Mode (`sp.css`) cool neutral-grey palette.
    pub const fn steam_deck_dark() -> Self {
        Self {
            backdrop_scrim: Color32::from_rgba_premultiplied(4, 7, 10, 184),
            qam_panel_bg: Color32::from_rgb(0x23, 0x26, 0x2e),
            qam_rail_bg: Color32::from_rgb(0x0e, 0x14, 0x1b),
            qam_rail_divider: Color32::from_rgb(0x3d, 0x44, 0x50),
            settings_bg: Color32::from_rgb(0x14, 0x1a, 0x21),
            settings_rail_bg: Color32::from_rgb(0x17, 0x1d, 0x25),
            focus_fill: Color32::from_rgb(0xff, 0xff, 0xff),
            focus_text: Color32::from_rgb(0x0e, 0x14, 0x1b),
            focus_subtext: Color32::from_rgb(0x3d, 0x44, 0x50),
            accent_blue: Color32::from_rgb(0x1a, 0x9f, 0xff),
            text_primary: Color32::from_rgb(0xff, 0xff, 0xff),
            text_secondary: Color32::from_rgb(0x8b, 0x92, 0x9a),
            text_section: Color32::from_rgb(0x93, 0x9a, 0xa3),
            divider_hairline: Color32::from_rgb(0x3d, 0x44, 0x50),
            track_off: Color32::from_rgb(0x48, 0x50, 0x5e),
            notch_tick: Color32::from_rgb(0x67, 0x70, 0x7b),
            knob_color: Color32::WHITE,
            value_pill_bg: Color32::from_rgb(0x2d, 0x32, 0x3d),
            value_pill_bg_focused: Color32::from_rgb(0xd6, 0xda, 0xe0),
            active_rail_bg: Color32::from_rgb(0x23, 0x26, 0x2e),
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

/// Returns `true` if two rectangles have strictly positive overlapping area.
/// Adjacent rectangles that only touch along an edge return `false`.
pub fn rects_strictly_overlap(a: Rect, b: Rect) -> bool {
    a.left() < b.right() && a.right() > b.left() && a.top() < b.bottom() && a.bottom() > b.top()
}

// ── Right QAM Sidebar (380px = 332px pane + 48px icon rail) ───────────────────

/// The 5 iconic Steam Deck right-edge QAM icon rail tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum QamRailTab {
    Notifications,
    Friends,
    Performance,
    Settings,
    HelpDecky,
}

/// Ordered vertical strip of QAM right-edge icon tabs.
pub const QAM_RAIL_TABS: [QamRailTab; 5] = [
    QamRailTab::Notifications,
    QamRailTab::Friends,
    QamRailTab::Performance,
    QamRailTab::Settings,
    QamRailTab::HelpDecky,
];

impl QamRailTab {
    pub const fn index(self) -> usize {
        match self {
            Self::Notifications => 0,
            Self::Friends => 1,
            Self::Performance => 2,
            Self::Settings => 3,
            Self::HelpDecky => 4,
        }
    }

    pub const fn icon(self) -> &'static str {
        match self {
            Self::Notifications => icons::BELL,
            Self::Friends => icons::USERS,
            Self::Performance => icons::LIGHTNING,
            Self::Settings => icons::GEAR,
            Self::HelpDecky => icons::PUZZLE,
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Notifications => "通知",
            Self::Friends => "好友",
            Self::Performance => "性能",
            Self::Settings => "系统设置",
            Self::HelpDecky => "帮助 / 插件",
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Notifications => "Notifications",
            Self::Friends => "Friends",
            Self::Performance => "Performance",
            Self::Settings => "Settings",
            Self::HelpDecky => "Help / Decky",
        }
    }
}

/// Hitbox & active-bar geometry for a single icon tab on the QAM right rail.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QamTabHitbox {
    pub tab: QamRailTab,
    pub rect: Rect,
    /// 3px-wide vertical Steam blue indicator flush with the right edge of `rect`.
    pub indicator_rect: Rect,
}

/// Pure computed layout geometry for the SteamOS Right QAM Sidebar.
#[derive(Clone, Debug, PartialEq)]
pub struct QamSkinLayout {
    pub screen: Rect,
    pub scale: f32,
    /// Dimmed game/launcher area to the left of the QAM sidebar.
    pub backdrop_rect: Rect,
    /// Full right-docked QAM drawer (`380 * scale` wide, full height).
    pub panel_rect: Rect,
    /// Left scrollable control pane (`332 * scale` wide).
    pub content_pane_rect: Rect,
    /// Top section title header inside `content_pane_rect`.
    pub header_rect: Rect,
    /// Scrollable control viewport between `header_rect` and `footer_rect`.
    pub scroll_viewport_rect: Rect,
    /// Bottom hint strip inside `content_pane_rect`.
    pub footer_rect: Rect,
    /// Right-edge vertical icon tab rail (`48 * scale` wide).
    pub rail_rect: Rect,
    /// Exact X coordinate of the hairline separating `content_pane_rect` and `rail_rect`.
    pub rail_divider_x: f32,
    /// Ordered hitboxes for the 5 vertical rail icon buttons.
    pub tab_hitboxes: [QamTabHitbox; 5],
}

impl QamSkinLayout {
    /// Returns the QAM rail tab whose hitbox contains `pos`, if any.
    pub fn hit_test_tab(&self, pos: Pos2) -> Option<QamRailTab> {
        self.tab_hitboxes.iter().find(|h| h.rect.contains(pos)).map(|h| h.tab)
    }

    /// Returns the hitbox rectangle for a specific QAM rail tab.
    pub fn tab_rect(&self, tab: QamRailTab) -> Rect {
        self.tab_hitboxes[tab.index()].rect
    }

    /// Verifies structural invariants: non-overlapping panes, exact width sum,
    /// and all tab hitboxes contained inside `rail_rect`.
    pub fn is_valid(&self) -> bool {
        let panes_disjoint = !rects_strictly_overlap(self.backdrop_rect, self.panel_rect)
            && !rects_strictly_overlap(self.content_pane_rect, self.rail_rect)
            && !rects_strictly_overlap(self.header_rect, self.scroll_viewport_rect)
            && !rects_strictly_overlap(self.scroll_viewport_rect, self.footer_rect);

        let width_matches = (self.content_pane_rect.width() + self.rail_rect.width() - self.panel_rect.width()).abs() <= 0.01;
        let tabs_contained = self.tab_hitboxes.iter().all(|h| {
            h.rect.left() >= self.rail_rect.left() - 0.01
                && h.rect.right() <= self.rail_rect.right() + 0.01
                && h.rect.top() >= self.rail_rect.top() - 0.01
                && h.rect.bottom() <= self.rail_rect.bottom() + 0.01
        });
        let tabs_disjoint = self.tab_hitboxes.windows(2).all(|w| !rects_strictly_overlap(w[0].rect, w[1].rect));

        panes_disjoint && width_matches && tabs_contained && tabs_disjoint
    }
}

/// Computes the exact Steam Deck Game Mode Right QAM Sidebar geometry for
/// `screen` at UI `scale` (e.g. `1.0` at 1280x800, `1.5` at 1920x1080).
pub fn compute_qam_layout(screen: Rect, scale: f32) -> QamSkinLayout {
    let safe_screen = if rect_is_finite(screen) { screen } else { Rect::ZERO };
    let s = sanitize_scale(scale);
    let screen_w = safe_screen.width().max(0.0);
    let screen_h = safe_screen.height().max(0.0);

    let panel_w = (QAM_TOTAL_WIDTH * s).min(screen_w);
    let rail_w = (QAM_RAIL_WIDTH * s).min(panel_w);
    let pane_w = (panel_w - rail_w).max(0.0);

    let panel_left = safe_screen.right() - panel_w;
    let rail_left = safe_screen.right() - rail_w;

    let backdrop_rect = Rect::from_min_max(safe_screen.min, pos2(panel_left, safe_screen.bottom()));
    let panel_rect = Rect::from_min_max(pos2(panel_left, safe_screen.top()), safe_screen.max);
    let content_pane_rect = Rect::from_min_max(pos2(panel_left, safe_screen.top()), pos2(rail_left, safe_screen.bottom()));
    let rail_rect = Rect::from_min_max(pos2(rail_left, safe_screen.top()), safe_screen.max);

    let header_h = (QAM_HEADER_HEIGHT * s).min(screen_h);
    let footer_h = (QAM_FOOTER_HEIGHT * s).min((screen_h - header_h).max(0.0));

    let header_rect = Rect::from_min_size(content_pane_rect.min, vec2(pane_w, header_h));
    let footer_rect = Rect::from_min_size(
        pos2(content_pane_rect.left(), content_pane_rect.bottom() - footer_h),
        vec2(pane_w, footer_h),
    );

    let pad_x = (QAM_CONTENT_PAD_X * s).min(pane_w * 0.25);
    let pad_y = (QAM_CONTENT_PAD_Y * s).min(((footer_rect.top() - header_rect.bottom()).max(0.0)) * 0.25);
    let scroll_viewport_rect = Rect::from_min_max(
        pos2(content_pane_rect.left() + pad_x, header_rect.bottom() + pad_y),
        pos2(content_pane_rect.right() - pad_x, (footer_rect.top() - pad_y).max(header_rect.bottom() + pad_y)),
    );

    let rail_top_pad = (QAM_RAIL_TOP_PAD * s).min(screen_h * 0.1);
    let tab_gap = QAM_TAB_BUTTON_GAP * s;
    let available_h = (screen_h - rail_top_pad * 2.0 - tab_gap * 4.0).max(0.0);
    let tab_h = (QAM_TAB_BUTTON_HEIGHT * s).min(available_h / 5.0);
    let indicator_w = (QAM_RAIL_INDICATOR_WIDTH * s).min(rail_w * 0.25);

    let tab_hitboxes = std::array::from_fn(|i| {
        let tab = QAM_RAIL_TABS[i];
        let y = rail_rect.top() + rail_top_pad + i as f32 * (tab_h + tab_gap);
        let rect = Rect::from_min_size(pos2(rail_rect.left(), y), vec2(rail_w, tab_h));
        let indicator_inset = (tab_h * 0.18).min(8.0 * s);
        let indicator_rect = Rect::from_min_max(
            pos2(rect.right() - indicator_w, rect.top() + indicator_inset),
            pos2(rect.right(), rect.bottom() - indicator_inset),
        );
        QamTabHitbox { tab, rect, indicator_rect }
    });

    QamSkinLayout {
        screen: safe_screen,
        scale: s,
        backdrop_rect,
        panel_rect,
        content_pane_rect,
        header_rect,
        scroll_viewport_rect,
        footer_rect,
        rail_rect,
        rail_divider_x: rail_left,
        tab_hitboxes,
    }
}

// ── SteamOS Pill Toggle Switch geometry & painter ─────────────────────────────

/// Pure geometry for a SteamOS pill toggle switch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PillToggleGeometry {
    pub track_rect: Rect,
    pub track_radius: f32,
    pub knob_center: Pos2,
    pub knob_radius: f32,
    /// Clamped state in `0.0..=1.0` (`0.0` = Off / left, `1.0` = On / right).
    pub progress: f32,
}

/// Computes the exact SteamOS pill toggle geometry right-anchored at `anchor_right_center`.
pub fn compute_pill_toggle_geometry(anchor_right_center: Pos2, progress: f32, scale: f32) -> PillToggleGeometry {
    let s = sanitize_scale(scale);
    let p = if progress.is_finite() { progress.clamp(0.0, 1.0) } else { 0.0 };
    let w = TOGGLE_WIDTH * s;
    let h = TOGGLE_HEIGHT * s;
    let inset = TOGGLE_KNOB_INSET * s;

    let track_rect = Rect::from_min_size(
        pos2(anchor_right_center.x - w, anchor_right_center.y - h * 0.5),
        vec2(w, h),
    );
    let track_radius = h * 0.5;
    let knob_radius = (h * 0.5 - inset).max(1.0);
    let left_x = track_rect.left() + inset + knob_radius;
    let right_x = track_rect.right() - inset - knob_radius;
    let knob_x = left_x + (right_x - left_x) * p;

    PillToggleGeometry {
        track_rect,
        track_radius,
        knob_center: pos2(knob_x, track_rect.center().y),
        knob_radius,
        progress: p,
    }
}

/// Paints a SteamOS pill toggle switch using precomputed `PillToggleGeometry`.
pub fn paint_pill_toggle(painter: &Painter, geom: &PillToggleGeometry, focused: bool, palette: &SteamSkinPalette) {
    let off_color = if focused { w::mix(palette.track_off, palette.focus_text, 0.25) } else { palette.track_off };
    let track_color = w::mix(off_color, palette.accent_blue, geom.progress);
    painter.rect_filled(geom.track_rect, paint::radius(geom.track_radius), track_color);
    painter.circle_filled(geom.knob_center, geom.knob_radius, palette.knob_color);
}

// ── SteamOS Segmented Notch Slider geometry & painter ─────────────────────────

/// Built-in QAM segmented slider presets (FPS cap, brightness, volume).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotchSliderKind {
    FpsCap,
    Brightness,
    Volume,
}

impl NotchSliderKind {
    /// Default discrete notch count for this QAM control.
    pub const fn default_notch_count(self) -> usize {
        match self {
            // 15 / 30 / 40 / 45 / 60 / Off
            Self::FpsCap => 6,
            // 0%..100% in 10% increments
            Self::Brightness | Self::Volume => 11,
        }
    }
}

/// Pure geometry for a SteamOS segmented notch slider.
#[derive(Clone, Debug, PartialEq)]
pub struct NotchSliderGeometry {
    pub bounds: Rect,
    pub track_rect: Rect,
    pub filled_rect: Rect,
    pub thumb_center: Pos2,
    pub thumb_radius: f32,
    pub notch_positions: Vec<Pos2>,
    pub notch_half_height: f32,
    pub selected_index: usize,
    pub notch_count: usize,
    pub fraction: f32,
}

/// Computes segmented notch slider geometry inside `bounds`.
/// `notch_count` is clamped to at least 2; `selected_index` is clamped to `0..notch_count`.
pub fn compute_notch_slider_geometry(
    bounds: Rect,
    notch_count: usize,
    selected_index: usize,
    scale: f32,
) -> NotchSliderGeometry {
    let s = sanitize_scale(scale);
    let count = notch_count.max(2);
    let selected = selected_index.min(count - 1);
    let fraction = selected as f32 / (count - 1) as f32;

    let thumb_radius = (SLIDER_THUMB_RADIUS * s).min(bounds.height().max(2.0) * 0.45);
    let track_h = (SLIDER_TRACK_HEIGHT * s).min(thumb_radius * 1.5).max(2.0);
    let track_left = (bounds.left() + thumb_radius).min(bounds.center().x);
    let track_right = (bounds.right() - thumb_radius).max(track_left);
    let track_y = bounds.center().y;

    let track_rect = Rect::from_min_max(
        pos2(track_left, track_y - track_h * 0.5),
        pos2(track_right, track_y + track_h * 0.5),
    );

    let span = (track_right - track_left).max(0.0);
    let notch_positions: Vec<Pos2> = (0..count)
        .map(|i| {
            let t = i as f32 / (count - 1) as f32;
            pos2(track_left + span * t, track_y)
        })
        .collect();

    let thumb_center = notch_positions[selected];
    let filled_rect = Rect::from_min_max(
        track_rect.min,
        pos2(thumb_center.x.clamp(track_rect.left(), track_rect.right()), track_rect.bottom()),
    );

    NotchSliderGeometry {
        bounds,
        track_rect,
        filled_rect,
        thumb_center,
        thumb_radius,
        notch_positions,
        notch_half_height: (SLIDER_NOTCH_HEIGHT * s * 0.5).max(track_h * 0.75),
        selected_index: selected,
        notch_count: count,
        fraction,
    }
}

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

/// Paints a QAM toggle control row with white-highlight focus fill and pill switch.
pub fn paint_qam_toggle_row(
    painter: &Painter,
    row_rect: Rect,
    label: &str,
    progress: f32,
    focused: bool,
    scale: f32,
    palette: &SteamSkinPalette,
) -> PillToggleGeometry {
    let s = sanitize_scale(scale);
    let pad_x = 12.0 * s;
    if focused {
        painter.rect_filled(row_rect, paint::radius(4.0 * s), palette.focus_fill);
    }
    let anchor = pos2(row_rect.right() - pad_x, row_rect.center().y);
    let toggle = compute_pill_toggle_geometry(anchor, progress, s);
    let label_max_w = (toggle.track_rect.left() - (row_rect.left() + pad_x) - 10.0 * s).max(1.0);
    paint::line(
        painter,
        pos2(row_rect.left() + pad_x, row_rect.center().y),
        Align2::LEFT_CENTER,
        label,
        w::font_medium(15.0 * s),
        if focused { palette.focus_text } else { palette.text_primary },
        label_max_w,
    );
    paint_pill_toggle(painter, &toggle, focused, palette);
    toggle
}

/// Paints a SteamOS segmented notch slider control row (header label + value + notched track + thumb).
pub fn paint_notch_slider(
    painter: &Painter,
    row_rect: Rect,
    label: &str,
    value_text: &str,
    notch_count: usize,
    selected_index: usize,
    focused: bool,
    scale: f32,
    palette: &SteamSkinPalette,
) -> NotchSliderGeometry {
    let s = sanitize_scale(scale);
    let pad_x = 12.0 * s;
    if focused {
        painter.rect_filled(row_rect, paint::radius(4.0 * s), palette.focus_fill);
    }

    let label_y = row_rect.top() + 16.0 * s;
    let label_fg = if focused { palette.focus_text } else { palette.text_primary };
    let value_fg = if focused { palette.focus_subtext } else { palette.text_secondary };

    paint::line(
        painter,
        pos2(row_rect.right() - pad_x, label_y),
        Align2::RIGHT_CENTER,
        value_text,
        w::font_semibold(14.0 * s),
        value_fg,
        (row_rect.width() * 0.4).max(1.0),
    );
    paint::line(
        painter,
        pos2(row_rect.left() + pad_x, label_y),
        Align2::LEFT_CENTER,
        label,
        w::font_medium(14.5 * s),
        label_fg,
        (row_rect.width() * 0.55).max(1.0),
    );

    let slider_bounds = Rect::from_min_max(
        pos2(row_rect.left() + pad_x, row_rect.top() + 30.0 * s),
        pos2(row_rect.right() - pad_x, row_rect.bottom() - 6.0 * s),
    );
    let geom = compute_notch_slider_geometry(slider_bounds, notch_count, selected_index, s);
    let track_r = geom.track_rect.height() * 0.5;
    let track_bg = if focused { w::mix(palette.track_off, palette.focus_text, 0.2) } else { palette.track_off };

    painter.rect_filled(geom.track_rect, paint::radius(track_r), track_bg);
    if geom.filled_rect.width() > 0.5 {
        painter.rect_filled(geom.filled_rect, paint::radius(track_r), palette.accent_blue);
    }

    for (idx, &pos) in geom.notch_positions.iter().enumerate() {
        let tick_color = if idx <= geom.selected_index {
            palette.accent_blue
        } else if focused {
            palette.focus_subtext
        } else {
            palette.notch_tick
        };
        painter.line_segment(
            [pos2(pos.x, pos.y - geom.notch_half_height), pos2(pos.x, pos.y + geom.notch_half_height)],
            Stroke::new(1.5 * s, tick_color),
        );
    }

    painter.circle_filled(geom.thumb_center, geom.thumb_radius, palette.knob_color);
    painter.circle_stroke(
        geom.thumb_center,
        geom.thumb_radius,
        Stroke::new(if focused { 2.0 * s } else { 1.0 * s }, palette.accent_blue),
    );
    geom
}

/// Paints the SteamOS Right QAM Sidebar shell: backdrop scrim, 332px control pane,
/// 48px right-edge vertical icon tab rail, active indicator bar, and section header.
pub fn paint_qam_shell(
    painter: &Painter,
    layout: &QamSkinLayout,
    active_tab: QamRailTab,
    focused_tab: Option<QamRailTab>,
    header_title: &str,
    palette: &SteamSkinPalette,
) {
    let s = layout.scale;

    // 1. Dimmed backdrop to the left of the sidebar.
    if layout.backdrop_rect.width() > 0.5 {
        painter.rect_filled(layout.backdrop_rect, 0.0, palette.backdrop_scrim);
    }

    // 2. Main 332px control pane & 48px right-edge icon rail.
    painter.rect_filled(layout.content_pane_rect, 0.0, palette.qam_panel_bg);
    painter.rect_filled(layout.rail_rect, 0.0, palette.qam_rail_bg);

    // 3. Crisp drawer outer left border & hairline dividing the control pane and icon rail.
    painter.line_segment(
        [pos2(layout.panel_rect.left(), layout.panel_rect.top()), pos2(layout.panel_rect.left(), layout.panel_rect.bottom())],
        Stroke::new(1.0 * s, palette.qam_rail_divider),
    );
    painter.line_segment(
        [pos2(layout.rail_divider_x, layout.panel_rect.top()), pos2(layout.rail_divider_x, layout.panel_rect.bottom())],
        Stroke::new(1.0 * s, palette.qam_rail_divider),
    );

    // 4. Control pane header title, header bottom hairline, and footer top hairline.
    let pad_x = QAM_CONTENT_PAD_X * s;
    paint::line(
        painter,
        pos2(layout.header_rect.left() + pad_x, layout.header_rect.center().y),
        Align2::LEFT_CENTER,
        header_title,
        w::font_bold(19.0 * s),
        palette.text_primary,
        (layout.header_rect.width() - pad_x * 2.0).max(1.0),
    );
    painter.line_segment(
        [
            pos2(layout.header_rect.left() + pad_x, layout.header_rect.bottom()),
            pos2(layout.header_rect.right() - pad_x, layout.header_rect.bottom()),
        ],
        Stroke::new(1.0 * s, palette.divider_hairline),
    );
    if layout.footer_rect.height() > 0.5 {
        painter.line_segment(
            [
                pos2(layout.footer_rect.left() + pad_x, layout.footer_rect.top()),
                pos2(layout.footer_rect.right() - pad_x, layout.footer_rect.top()),
            ],
            Stroke::new(1.0 * s, palette.divider_hairline),
        );
    }

    // 5. Right-edge vertical icon tab rail buttons.
    for hit in &layout.tab_hitboxes {
        let is_active = hit.tab == active_tab;
        let is_focused = focused_tab == Some(hit.tab);
        if is_focused {
            painter.rect_filled(hit.rect, 0.0, palette.focus_fill);
        } else if is_active {
            painter.rect_filled(hit.rect, 0.0, palette.active_rail_bg);
        }

        if is_active {
            painter.rect_filled(hit.indicator_rect, paint::radius(1.5 * s), palette.accent_blue);
        }

        let icon_color = if is_focused {
            palette.focus_text
        } else if is_active {
            palette.text_primary
        } else {
            palette.text_secondary
        };
        painter.text(
            hit.rect.center(),
            Align2::CENTER_CENTER,
            hit.tab.icon(),
            w::font(20.0 * s),
            icon_color,
        );
    }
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
/// inside `rail_rect`, clamping gracefully on compact viewports.
pub fn compute_qam_live_rail_slots(rail_rect: Rect, tab_count: usize, scale: f32) -> Vec<QamLiveRailSlot> {
    if tab_count == 0 {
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

// ── Settings Dual-Pane View (280px left rail + scrollable setting rows) ───────

/// All 14 SteamOS / Steam Deck Game Mode Settings categories.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingsCategory {
    General,
    System,
    Network,
    Bluetooth,
    Display,
    Audio,
    Notifications,
    Storage,
    Controller,
    Downloads,
    Family,
    Interface,
    Power,
    Account,
}

/// Ordered list of the 14 SteamOS Settings categories.
pub const SETTINGS_CATEGORIES: [SettingsCategory; 14] = [
    SettingsCategory::General,
    SettingsCategory::System,
    SettingsCategory::Network,
    SettingsCategory::Bluetooth,
    SettingsCategory::Display,
    SettingsCategory::Audio,
    SettingsCategory::Notifications,
    SettingsCategory::Storage,
    SettingsCategory::Controller,
    SettingsCategory::Downloads,
    SettingsCategory::Family,
    SettingsCategory::Interface,
    SettingsCategory::Power,
    SettingsCategory::Account,
];

impl SettingsCategory {
    pub const fn index(self) -> usize {
        match self {
            Self::General => 0,
            Self::System => 1,
            Self::Network => 2,
            Self::Bluetooth => 3,
            Self::Display => 4,
            Self::Audio => 5,
            Self::Notifications => 6,
            Self::Storage => 7,
            Self::Controller => 8,
            Self::Downloads => 9,
            Self::Family => 10,
            Self::Interface => 11,
            Self::Power => 12,
            Self::Account => 13,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::General => "常规",
            Self::System => "系统",
            Self::Network => "网络",
            Self::Bluetooth => "蓝牙",
            Self::Display => "显示",
            Self::Audio => "音频",
            Self::Notifications => "通知",
            Self::Storage => "存储空间",
            Self::Controller => "控制器",
            Self::Downloads => "下载",
            Self::Family => "家庭",
            Self::Interface => "界面",
            Self::Power => "电源",
            Self::Account => "账号",
        }
    }

    pub const fn icon(self) -> &'static str {
        match self {
            Self::General => icons::GEAR,
            Self::System => icons::INFO,
            Self::Network => icons::GLOBE,
            Self::Bluetooth => icons::LINK,
            Self::Display => icons::MONITOR,
            Self::Audio => icons::SPEAKER_HIGH,
            Self::Notifications => icons::BELL,
            Self::Storage => icons::DRIVES,
            Self::Controller => icons::CONTROLLER,
            Self::Downloads => icons::DOWNLOAD,
            Self::Family => icons::USERS_THREE,
            Self::Interface => icons::PALETTE,
            Self::Power => icons::POWER,
            Self::Account => icons::USER_CIRCLE,
        }
    }
}

/// Hitbox for one category item in the left Settings navigation rail.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SettingsCategoryHitbox {
    pub category: SettingsCategory,
    /// Unscrolled rectangle anchored at `nav_rail_rect.top() + SETTINGS_RAIL_PAD_Y`.
    pub rect: Rect,
}

/// Pure geometry for a single setting row in the right Settings pane.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SettingRowGeometry {
    pub row_rect: Rect,
    pub label_pos: Pos2,
    pub sublabel_pos: Option<Pos2>,
    pub value_pill_rect: Rect,
    pub divider_y: f32,
}

/// Pure computed layout geometry for the SteamOS Settings Dual-Pane View.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsDualPaneLayout {
    pub screen: Rect,
    pub scale: f32,
    pub top_bar_rect: Rect,
    pub footer_rect: Rect,
    pub body_rect: Rect,
    /// Left category navigation rail (`280 * scale` wide).
    pub nav_rail_rect: Rect,
    /// Exact X coordinate of the hairline separating `nav_rail_rect` and `content_pane_rect`.
    pub rail_divider_x: f32,
    /// Right scrollable setting rows container.
    pub content_pane_rect: Rect,
    /// Inner padded viewport inside `content_pane_rect`.
    pub content_scroll_rect: Rect,
    /// Ordered unscrolled hitboxes for all 14 categories.
    pub category_hitboxes: [SettingsCategoryHitbox; 14],
}

impl SettingsDualPaneLayout {
    /// Hit-tests `pos` against the left category navigation rail taking `rail_scroll_offset` into account.
    pub fn hit_test_category(&self, pos: Pos2, rail_scroll_offset: f32) -> Option<SettingsCategory> {
        if !self.nav_rail_rect.contains(pos) {
            return None;
        }
        let scrolled_pos = pos2(pos.x, pos.y + rail_scroll_offset);
        self.category_hitboxes
            .iter()
            .find(|h| h.rect.contains(scrolled_pos))
            .map(|h| h.category)
    }

    /// Computes geometry for a setting row at `row_top` inside `content_scroll_rect`,
    /// including its right-aligned value pill and bottom divider hairline Y.
    pub fn compute_row_geometry(
        &self,
        row_top: f32,
        has_sublabel: bool,
        value_pill_width: f32,
    ) -> SettingRowGeometry {
        let s = self.scale;
        let row_h = if has_sublabel { SETTINGS_ROW_SUBLABEL_HEIGHT * s } else { SETTINGS_ROW_HEIGHT * s };
        let row_rect = Rect::from_min_size(
            pos2(self.content_scroll_rect.left(), row_top),
            vec2(self.content_scroll_rect.width(), row_h),
        );

        let inner_pad_x = 18.0 * s;
        let pill_h = (SETTINGS_VALUE_PILL_HEIGHT * s).min(row_h - 8.0 * s).max(12.0);
        let max_pill_w = (row_rect.width() * 0.45).max(0.0);
        let pill_w = value_pill_width.max(0.0).min(max_pill_w);
        let value_pill_rect = Rect::from_min_size(
            pos2(row_rect.right() - inner_pad_x - pill_w, row_rect.center().y - pill_h * 0.5),
            vec2(pill_w, pill_h),
        );

        let (label_pos, sublabel_pos) = if has_sublabel {
            (
                pos2(row_rect.left() + inner_pad_x, row_rect.top() + row_h * 0.34),
                Some(pos2(row_rect.left() + inner_pad_x, row_rect.top() + row_h * 0.70)),
            )
        } else {
            (pos2(row_rect.left() + inner_pad_x, row_rect.center().y), None)
        };

        SettingRowGeometry {
            row_rect,
            label_pos,
            sublabel_pos,
            value_pill_rect,
            divider_y: row_rect.bottom(),
        }
    }

    /// Verifies structural invariants: non-overlapping panes, exact width sum,
    /// and non-overlapping category hitboxes aligned inside `nav_rail_rect`.
    pub fn is_valid(&self) -> bool {
        let panes_disjoint = !rects_strictly_overlap(self.top_bar_rect, self.body_rect)
            && !rects_strictly_overlap(self.body_rect, self.footer_rect)
            && !rects_strictly_overlap(self.nav_rail_rect, self.content_pane_rect);

        let width_matches = (self.nav_rail_rect.width() + self.content_pane_rect.width() - self.body_rect.width()).abs() <= 0.01;
        let scroll_inside_content = self.content_scroll_rect.left() >= self.content_pane_rect.left() - 0.01
            && self.content_scroll_rect.right() <= self.content_pane_rect.right() + 0.01
            && self.content_scroll_rect.top() >= self.content_pane_rect.top() - 0.01
            && self.content_scroll_rect.bottom() <= self.content_pane_rect.bottom() + 0.01;

        let categories_aligned = self.category_hitboxes.iter().all(|h| {
            h.rect.left() >= self.nav_rail_rect.left() - 0.01
                && h.rect.right() <= self.nav_rail_rect.right() + 0.01
        });
        let categories_disjoint = self
            .category_hitboxes
            .windows(2)
            .all(|w| !rects_strictly_overlap(w[0].rect, w[1].rect));

        panes_disjoint && width_matches && scroll_inside_content && categories_aligned && categories_disjoint
    }
}

/// Computes the exact SteamOS Settings Dual-Pane geometry for `screen` at UI `scale`.
pub fn compute_settings_layout(screen: Rect, scale: f32) -> SettingsDualPaneLayout {
    let safe_screen = if rect_is_finite(screen) { screen } else { Rect::ZERO };
    let s = sanitize_scale(scale);
    let screen_w = safe_screen.width().max(0.0);
    let screen_h = safe_screen.height().max(0.0);

    let top_h = (SETTINGS_TOP_BAR_HEIGHT * s).min(screen_h);
    let footer_h = (SETTINGS_FOOTER_HEIGHT * s).min((screen_h - top_h).max(0.0));

    let top_bar_rect = Rect::from_min_size(safe_screen.min, vec2(screen_w, top_h));
    let footer_rect = Rect::from_min_size(pos2(safe_screen.left(), safe_screen.bottom() - footer_h), vec2(screen_w, footer_h));
    let body_rect = Rect::from_min_max(pos2(safe_screen.left(), top_bar_rect.bottom()), pos2(safe_screen.right(), footer_rect.top()));

    let rail_w = (SETTINGS_RAIL_WIDTH * s).min(screen_w);
    let divider_x = body_rect.left() + rail_w;
    let nav_rail_rect = Rect::from_min_max(body_rect.min, pos2(divider_x, body_rect.bottom()));
    let content_pane_rect = Rect::from_min_max(pos2(divider_x, body_rect.top()), body_rect.max);

    let pad_x = (SETTINGS_CONTENT_PAD_X * s).min(content_pane_rect.width() * 0.25);
    let pad_y = (SETTINGS_CONTENT_PAD_Y * s).min(content_pane_rect.height() * 0.25);
    let content_scroll_rect = Rect::from_min_max(
        pos2(content_pane_rect.left() + pad_x, content_pane_rect.top() + pad_y),
        pos2(content_pane_rect.right() - pad_x, content_pane_rect.bottom() - pad_y),
    );

    let rail_pad_x = (SETTINGS_RAIL_PAD_X * s).min(rail_w * 0.2);
    let rail_pad_y = SETTINGS_RAIL_PAD_Y * s;
    let row_h = SETTINGS_CATEGORY_ROW_HEIGHT * s;
    let row_gap = SETTINGS_CATEGORY_ROW_GAP * s;
    let item_w = (rail_w - rail_pad_x * 2.0).max(0.0);

    let category_hitboxes = std::array::from_fn(|i| {
        let category = SETTINGS_CATEGORIES[i];
        let y = nav_rail_rect.top() + rail_pad_y + i as f32 * (row_h + row_gap);
        let rect = Rect::from_min_size(pos2(nav_rail_rect.left() + rail_pad_x, y), vec2(item_w, row_h));
        SettingsCategoryHitbox { category, rect }
    });

    SettingsDualPaneLayout {
        screen: safe_screen,
        scale: s,
        top_bar_rect,
        footer_rect,
        body_rect,
        nav_rail_rect,
        rail_divider_x: divider_x,
        content_pane_rect,
        content_scroll_rect,
        category_hitboxes,
    }
}

/// Paints the Settings Dual-Pane chrome: background, top bar, 280px left category rail
/// with active/focused highlight, vertical hairline divider, and footer bar.
pub fn paint_settings_shell(
    painter: &Painter,
    layout: &SettingsDualPaneLayout,
    active: SettingsCategory,
    focused_rail: Option<SettingsCategory>,
    rail_scroll_offset: f32,
    palette: &SteamSkinPalette,
) {
    let s = layout.scale;

    painter.rect_filled(layout.screen, 0.0, palette.settings_bg);
    painter.rect_filled(layout.nav_rail_rect, 0.0, palette.settings_rail_bg);

    // Top bar title & hairline.
    paint::line(
        painter,
        pos2(layout.top_bar_rect.left() + 24.0 * s, layout.top_bar_rect.center().y),
        Align2::LEFT_CENTER,
        "设置",
        w::font_bold(22.0 * s),
        palette.text_primary,
        (layout.top_bar_rect.width() - 48.0 * s).max(1.0),
    );
    painter.line_segment(
        [layout.top_bar_rect.left_bottom(), layout.top_bar_rect.right_bottom()],
        Stroke::new(1.0 * s, palette.divider_hairline),
    );

    // Vertical hairline between left rail and right content pane.
    painter.line_segment(
        [pos2(layout.rail_divider_x, layout.body_rect.top()), pos2(layout.rail_divider_x, layout.body_rect.bottom())],
        Stroke::new(1.0 * s, palette.divider_hairline),
    );

    // Footer top hairline.
    painter.line_segment(
        [layout.footer_rect.left_top(), layout.footer_rect.right_top()],
        Stroke::new(1.0 * s, palette.divider_hairline),
    );

    // Clipped left category navigation rail items.
    let scroll = if rail_scroll_offset.is_finite() { rail_scroll_offset } else { 0.0 };
    let rail_painter = painter.with_clip_rect(layout.nav_rail_rect.intersect(painter.clip_rect()));
    for hit in &layout.category_hitboxes {
        let rect = hit.rect.translate(vec2(0.0, -scroll));
        if !rect.intersects(layout.nav_rail_rect) {
            continue;
        }
        let is_active = hit.category == active;
        let is_focused = focused_rail == Some(hit.category);

        if is_focused {
            rail_painter.rect_filled(rect, paint::radius(4.0 * s), palette.focus_fill);
        } else if is_active {
            rail_painter.rect_filled(rect, paint::radius(4.0 * s), palette.active_rail_bg);
        }

        if is_active && !is_focused {
            let accent_bar = Rect::from_min_max(
                pos2(rect.left(), rect.top() + 8.0 * s),
                pos2(rect.left() + 3.0 * s, rect.bottom() - 8.0 * s),
            );
            rail_painter.rect_filled(accent_bar, paint::radius(1.5 * s), palette.accent_blue);
        }

        let fg = if is_focused {
            palette.focus_text
        } else if is_active {
            palette.text_primary
        } else {
            palette.text_secondary
        };

        let icon_x = rect.left() + 20.0 * s;
        rail_painter.text(pos2(icon_x, rect.center().y), Align2::CENTER_CENTER, hit.category.icon(), w::font(17.0 * s), fg);

        let text_x = rect.left() + 40.0 * s;
        paint::line(
            &rail_painter,
            pos2(text_x, rect.center().y),
            Align2::LEFT_CENTER,
            hit.category.label(),
            if is_active || is_focused { w::font_semibold(15.5 * s) } else { w::font_medium(15.5 * s) },
            fg,
            (rect.right() - text_x - 10.0 * s).max(1.0),
        );
    }
}

/// Paints one setting row in the right pane with white-highlight focused row fill,
/// subtle divider hairline, and a right-aligned value pill.
pub fn paint_settings_row(
    painter: &Painter,
    geom: &SettingRowGeometry,
    label: &str,
    sublabel: Option<&str>,
    value_text: Option<&str>,
    focused: bool,
    show_divider: bool,
    scale: f32,
    palette: &SteamSkinPalette,
) {
    let s = sanitize_scale(scale);
    if focused {
        painter.rect_filled(geom.row_rect, paint::radius(4.0 * s), palette.focus_fill);
    }

    let label_fg = if focused { palette.focus_text } else { palette.text_primary };
    let sub_fg = if focused { palette.focus_subtext } else { palette.text_secondary };
    let max_label_w = (geom.value_pill_rect.left() - geom.label_pos.x - 16.0 * s).max(1.0);

    paint::line(
        painter,
        geom.label_pos,
        Align2::LEFT_CENTER,
        label,
        w::font_medium(16.0 * s),
        label_fg,
        max_label_w,
    );

    if let (Some(sub), Some(sub_pos)) = (sublabel, geom.sublabel_pos) {
        paint::line(
            painter,
            sub_pos,
            Align2::LEFT_CENTER,
            sub,
            w::font(13.0 * s),
            sub_fg,
            max_label_w,
        );
    }

    if let Some(val) = value_text.filter(|_| geom.value_pill_rect.width() > 2.0) {
        let pill_bg = if focused { palette.value_pill_bg_focused } else { palette.value_pill_bg };
        let pill_fg = if focused { palette.focus_text } else { palette.text_primary };
        let pill_r = geom.value_pill_rect.height() * 0.5;
        painter.rect_filled(geom.value_pill_rect, paint::radius(pill_r), pill_bg);
        if focused {
            painter.rect_stroke(
                geom.value_pill_rect,
                paint::radius(pill_r),
                Stroke::new(1.0 * s, palette.divider_hairline),
                StrokeKind::Inside,
            );
        }
        paint::line(
            painter,
            geom.value_pill_rect.center(),
            Align2::CENTER_CENTER,
            val,
            w::font_semibold(13.5 * s),
            pill_fg,
            (geom.value_pill_rect.width() - 16.0 * s).max(1.0),
        );
    }

    if show_divider && !focused {
        painter.line_segment(
            [pos2(geom.row_rect.left() + 18.0 * s, geom.divider_y), pos2(geom.row_rect.right() - 18.0 * s, geom.divider_y)],
            Stroke::new(1.0 * s, palette.divider_hairline),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen_800p_100() -> Rect {
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 800.0))
    }

    fn screen_1080p_150_phys() -> Rect {
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1920.0, 1080.0))
    }

    fn screen_1080p_150_logical() -> Rect {
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 720.0))
    }

    fn assert_approx(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() <= 0.01,
            "expected {expected}, got {actual}"
        );
    }

    // ── QAM Sidebar dimension tests (800p@100% & 1080p@150%) ──────────────────

    #[test]
    fn qam_layout_800p_100_percent_exact_dimensions() {
        let layout = compute_qam_layout(screen_800p_100(), 1.0);
        assert!(layout.is_valid());

        assert_approx(layout.panel_rect.width(), 380.0);
        assert_approx(layout.panel_rect.height(), 800.0);
        assert_approx(layout.panel_rect.right(), 1280.0);
        assert_approx(layout.panel_rect.left(), 900.0);

        assert_approx(layout.rail_rect.width(), 48.0);
        assert_approx(layout.rail_rect.left(), 1232.0);
        assert_approx(layout.rail_rect.right(), 1280.0);

        assert_approx(layout.content_pane_rect.width(), 332.0);
        assert_approx(layout.content_pane_rect.left(), 900.0);
        assert_approx(layout.content_pane_rect.right(), 1232.0);
        assert_approx(layout.rail_divider_x, 1232.0);

        assert_approx(layout.backdrop_rect.width(), 900.0);
        assert!(!rects_strictly_overlap(layout.backdrop_rect, layout.panel_rect));
        assert!(!rects_strictly_overlap(layout.content_pane_rect, layout.rail_rect));
    }

    #[test]
    fn qam_layout_1080p_150_percent_exact_dimensions() {
        // Physical 1920x1080 at 1.5x scale (380*1.5 = 570, 48*1.5 = 72, 332*1.5 = 498).
        let phys = compute_qam_layout(screen_1080p_150_phys(), 1.5);
        assert!(phys.is_valid());
        assert_approx(phys.panel_rect.width(), 570.0);
        assert_approx(phys.rail_rect.width(), 72.0);
        assert_approx(phys.content_pane_rect.width(), 498.0);
        assert_approx(phys.panel_rect.height(), 1080.0);
        assert_approx(phys.backdrop_rect.width(), 1350.0);
        assert!(!rects_strictly_overlap(phys.content_pane_rect, phys.rail_rect));

        // Logical 1280x720 (1080p with OS/egui 150% DPI scaling, scale = 1.0).
        let logical = compute_qam_layout(screen_1080p_150_logical(), 1.0);
        assert!(logical.is_valid());
        assert_approx(logical.panel_rect.width(), 380.0);
        assert_approx(logical.rail_rect.width(), 48.0);
        assert_approx(logical.content_pane_rect.width(), 332.0);
        assert_approx(logical.panel_rect.height(), 720.0);
    }

    #[test]
    fn qam_icon_rail_hitboxes_are_ordered_non_overlapping_and_hittable() {
        for (screen, scale) in [(screen_800p_100(), 1.0), (screen_1080p_150_phys(), 1.5)] {
            let layout = compute_qam_layout(screen, scale);
            assert_eq!(layout.tab_hitboxes.len(), 5);

            for (idx, hit) in layout.tab_hitboxes.iter().enumerate() {
                assert_eq!(hit.tab, QAM_RAIL_TABS[idx]);
                assert_approx(hit.rect.width(), QAM_RAIL_WIDTH * scale);
                assert_approx(hit.rect.height(), QAM_TAB_BUTTON_HEIGHT * scale);
                assert_eq!(layout.hit_test_tab(hit.rect.center()), Some(hit.tab));
                assert!(hit.rect.contains(hit.indicator_rect.center()));
                assert_approx(hit.indicator_rect.right(), hit.rect.right());
            }

            for pair in layout.tab_hitboxes.windows(2) {
                assert!(pair[0].rect.bottom() < pair[1].rect.top());
                assert!(!rects_strictly_overlap(pair[0].rect, pair[1].rect));
            }

            // Clicking inside the control pane or backdrop must never hit a rail tab.
            assert_eq!(layout.hit_test_tab(layout.content_pane_rect.center()), None);
            assert_eq!(layout.hit_test_tab(layout.backdrop_rect.center()), None);
        }
    }

    #[test]
    fn qam_layout_clamps_gracefully_on_tiny_viewport() {
        let tiny = Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 160.0));
        let layout = compute_qam_layout(tiny, 1.0);
        assert!(layout.is_valid());
        assert!(layout.panel_rect.width() <= 200.0);
        assert!(layout.rail_rect.right() <= tiny.right() + 0.01);
        assert!(layout.content_pane_rect.left() >= tiny.left() - 0.01);
    }

    // ── Settings Dual-Pane dimension & category tests ─────────────────────────

    #[test]
    fn settings_dual_pane_800p_100_and_1080p_150_dimensions() {
        let s800 = compute_settings_layout(screen_800p_100(), 1.0);
        assert!(s800.is_valid());
        assert_approx(s800.nav_rail_rect.width(), 280.0);
        assert_approx(s800.content_pane_rect.width(), 1000.0);
        assert_approx(s800.rail_divider_x, 280.0);
        assert!(!rects_strictly_overlap(s800.nav_rail_rect, s800.content_pane_rect));
        assert!(!rects_strictly_overlap(s800.top_bar_rect, s800.body_rect));
        assert!(!rects_strictly_overlap(s800.body_rect, s800.footer_rect));

        let s1080 = compute_settings_layout(screen_1080p_150_phys(), 1.5);
        assert!(s1080.is_valid());
        assert_approx(s1080.nav_rail_rect.width(), 420.0);
        assert_approx(s1080.content_pane_rect.width(), 1500.0);
        assert_approx(s1080.rail_divider_x, 420.0);
        assert!(!rects_strictly_overlap(s1080.nav_rail_rect, s1080.content_pane_rect));
    }

    #[test]
    fn settings_categories_match_all_14_steamos_labels_and_hitboxes() {
        let expected_labels = [
            "常规", "系统", "网络", "蓝牙", "显示", "音频", "通知",
            "存储空间", "控制器", "下载", "家庭", "界面", "电源", "账号",
        ];
        assert_eq!(SETTINGS_CATEGORIES.len(), 14);
        for (cat, &expected) in SETTINGS_CATEGORIES.iter().zip(expected_labels.iter()) {
            assert_eq!(cat.label(), expected);
        }

        let layout = compute_settings_layout(screen_800p_100(), 1.0);
        // First item is immediately visible at scroll = 0.
        let first = layout.category_hitboxes[0];
        assert_eq!(layout.hit_test_category(first.rect.center(), 0.0), Some(SettingsCategory::General));

        // Scrolling down brings the 14th category ("账号") into the visible rail viewport.
        let last = layout.category_hitboxes[13];
        let scroll_offset = (last.rect.bottom() - layout.nav_rail_rect.bottom() + 16.0).max(0.0);
        let visible_center = pos2(last.rect.center().x, last.rect.center().y - scroll_offset);
        assert_eq!(layout.hit_test_category(visible_center, scroll_offset), Some(SettingsCategory::Account));

        // Clicking inside the right content pane must never hit a left-rail category.
        assert_eq!(layout.hit_test_category(layout.content_pane_rect.center(), 0.0), None);
    }

    #[test]
    fn settings_row_geometry_right_aligns_value_pill_without_overlapping_label() {
        let layout = compute_settings_layout(screen_1080p_150_phys(), 1.5);
        let row0 = layout.compute_row_geometry(layout.content_scroll_rect.top(), false, 140.0);
        let row1 = layout.compute_row_geometry(row0.divider_y, true, 160.0);

        assert!(!rects_strictly_overlap(row0.row_rect, row1.row_rect));
        assert!(row0.sublabel_pos.is_none());
        assert!(row1.sublabel_pos.is_some());
        assert!(row0.value_pill_rect.left() > row0.label_pos.x);
        assert!(row0.value_pill_rect.right() < row0.row_rect.right());
        assert_approx(row0.divider_y, row1.row_rect.top());
    }

    // ── Pill Toggle & Segmented Notch Slider state geometry tests ─────────────

    #[test]
    fn pill_toggle_geometry_transitions_cleanly_from_off_to_on() {
        let anchor = pos2(300.0, 100.0);
        let off = compute_pill_toggle_geometry(anchor, 0.0, 1.0);
        let mid = compute_pill_toggle_geometry(anchor, 0.5, 1.0);
        let on = compute_pill_toggle_geometry(anchor, 1.0, 1.0);

        assert_approx(off.track_rect.width(), TOGGLE_WIDTH);
        assert_approx(off.track_rect.height(), TOGGLE_HEIGHT);
        assert_approx(off.track_rect.right(), anchor.x);
        assert_approx(off.track_rect.center().y, anchor.y);

        // Knob stays strictly inside track bounds at every state.
        for g in [off, mid, on] {
            assert!(g.knob_center.x - g.knob_radius >= g.track_rect.left());
            assert!(g.knob_center.x + g.knob_radius <= g.track_rect.right());
        }

        assert!(off.knob_center.x < mid.knob_center.x);
        assert!(mid.knob_center.x < on.knob_center.x);
        assert_approx(mid.knob_center.x, off.track_rect.center().x);

        // Out-of-range and NaN progress values clamp safely.
        assert_approx(compute_pill_toggle_geometry(anchor, -5.0, 1.0).progress, 0.0);
        assert_approx(compute_pill_toggle_geometry(anchor, 9.0, 1.0).progress, 1.0);
        assert_approx(compute_pill_toggle_geometry(anchor, f32::NAN, 1.0).progress, 0.0);
    }

    #[test]
    fn notch_slider_geometry_matches_fps_cap_brightness_and_volume_states() {
        let bounds = Rect::from_min_size(pos2(20.0, 100.0), vec2(280.0, 32.0));

        // FPS Cap: 6 notches (15 / 30 / 40 / 45 / 60 / Off).
        let fps_min = compute_notch_slider_geometry(bounds, NotchSliderKind::FpsCap.default_notch_count(), 0, 1.0);
        let fps_mid = compute_notch_slider_geometry(bounds, NotchSliderKind::FpsCap.default_notch_count(), 3, 1.0);
        let fps_max = compute_notch_slider_geometry(bounds, NotchSliderKind::FpsCap.default_notch_count(), 5, 1.0);

        assert_eq!(fps_min.notch_positions.len(), 6);
        assert_approx(fps_min.fraction, 0.0);
        assert_approx(fps_min.filled_rect.width(), 0.0);
        assert_approx(fps_min.thumb_center.x, fps_min.track_rect.left());

        assert_approx(fps_mid.fraction, 0.6);
        assert_approx(fps_mid.thumb_center.x, fps_mid.notch_positions[3].x);
        assert_approx(fps_mid.filled_rect.right(), fps_mid.thumb_center.x);

        assert_approx(fps_max.fraction, 1.0);
        assert_approx(fps_max.thumb_center.x, fps_max.track_rect.right());
        assert_approx(fps_max.filled_rect.width(), fps_max.track_rect.width());

        // Notches are strictly increasing left-to-right and evenly spaced.
        let step = fps_max.notch_positions[1].x - fps_max.notch_positions[0].x;
        assert!(step > 0.0);
        for pair in fps_max.notch_positions.windows(2) {
            assert_approx(pair[1].x - pair[0].x, step);
        }

        // Brightness / Volume at 150% scale clamp out-of-bounds indices cleanly.
        let vol = compute_notch_slider_geometry(bounds, NotchSliderKind::Volume.default_notch_count(), 99, 1.5);
        assert_eq!(vol.selected_index, 10);
        assert_approx(vol.fraction, 1.0);
    }

    #[test]
    fn steam_skin_palette_matches_exact_sp_css_neutral_grey_tokens() {
        let p = SteamSkinPalette::steam_deck_dark();
        assert_eq!(p.qam_rail_bg, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(p.qam_panel_bg, Color32::from_rgb(0x23, 0x26, 0x2e));
        assert_eq!(p.qam_rail_divider, Color32::from_rgb(0x3d, 0x44, 0x50));
        assert_eq!(p.divider_hairline, Color32::from_rgb(0x3d, 0x44, 0x50));
        assert_eq!(p.accent_blue, Color32::from_rgb(0x1a, 0x9f, 0xff));
        assert_eq!(p.focus_fill, Color32::from_rgb(0xff, 0xff, 0xff));
        assert_eq!(p.focus_text, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(p.settings_bg, Color32::from_rgb(0x14, 0x1a, 0x21));
        assert_eq!(p.settings_rail_bg, Color32::from_rgb(0x17, 0x1d, 0x25));
    }

    #[test]
    fn live_6_tab_64px_qam_rail_slots_are_disjoint_and_contained() {
        for (screen, scale) in [(screen_800p_100(), 1.0), (screen_1080p_150_phys(), 1.5)] {
            let layout = compute_qam_layout(screen, scale);
            let slots = compute_qam_live_rail_slots(layout.rail_rect, 6, scale);
            assert_eq!(slots.len(), 6);
            for slot in &slots {
                assert_approx(slot.rect.width(), QAM_RAIL_WIDTH * scale);
                assert_approx(slot.rect.height(), QAM_LIVE_TAB_HEIGHT * scale);
                assert!(slot.rect.left() >= layout.rail_rect.left() - 0.01);
                assert!(slot.rect.right() <= layout.rail_rect.right() + 0.01);
                assert!(slot.rect.top() >= layout.rail_rect.top() - 0.01);
                assert!(slot.rect.bottom() <= layout.rail_rect.bottom() + 0.01);
                assert_approx(slot.indicator_rect.width(), QAM_RAIL_INDICATOR_WIDTH * scale);
                assert_approx(slot.indicator_rect.right(), slot.rect.right());
            }
            for pair in slots.windows(2) {
                assert!(!rects_strictly_overlap(pair[0].rect, pair[1].rect));
            }
        }
        // Compact viewport clamps height smoothly without overlapping or overflowing.
        let tiny = compute_qam_layout(Rect::from_min_size(pos2(0.0, 0.0), vec2(380.0, 240.0)), 1.0);
        let slots = compute_qam_live_rail_slots(tiny.rail_rect, 6, 1.0);
        assert_eq!(slots.len(), 6);
        assert!(slots.last().unwrap().rect.bottom() <= tiny.rail_rect.bottom() + 0.01);
        for pair in slots.windows(2) {
            assert!(!rects_strictly_overlap(pair[0].rect, pair[1].rect));
        }
    }

    fn wcag_contrast(a: Color32, b: Color32) -> f32 {
        fn lum(c: Color32) -> f32 {
            fn ch(v: u8) -> f32 {
                let s = v as f32 / 255.0;
                if s <= 0.03928 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
            }
            0.2126 * ch(c.r()) + 0.7152 * ch(c.g()) + 0.0722 * ch(c.b())
        }
        let (la, lb) = (lum(a), lum(b));
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn panels_palette_wcag_contrast_and_active_rail_differentiation() {
        let p = SteamSkinPalette::steam_deck_dark();
        assert_ne!(
            p.active_rail_bg, p.settings_rail_bg,
            "active settings rail item must visually lift off settings_rail_bg"
        );
        assert_eq!(p.active_rail_bg, p.qam_panel_bg);
        assert!(wcag_contrast(p.qam_panel_bg, p.text_primary) >= 14.0);
        assert!(wcag_contrast(p.qam_panel_bg, p.text_secondary) >= 4.5);
        assert!(wcag_contrast(p.qam_panel_bg, p.text_section) >= 4.5);
        assert!(wcag_contrast(p.settings_bg, p.text_section) >= 4.5);
        assert!(wcag_contrast(p.focus_fill, p.focus_text) >= 15.0);
        assert!(wcag_contrast(p.focus_fill, p.focus_subtext) >= 7.0);
        // Danger action row colors (unfocused & focused) meet WCAG AA.
        assert!(wcag_contrast(p.value_pill_bg, Color32::from_rgb(0xff, 0x73, 0x61)) >= 4.5);
        assert!(wcag_contrast(p.focus_fill, Color32::from_rgb(0xc6, 0x28, 0x28)) >= 4.5);
    }

    #[test]
    fn panels_guard_non_finite_scale_and_viewport() {
        let bad_screen = Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(f32::INFINITY, 800.0));
        let qam = compute_qam_layout(bad_screen, f32::NAN);
        assert!(qam.is_valid());
        assert_eq!(qam.scale, 1.0);
        assert!(rect_is_finite(qam.panel_rect));

        let settings = compute_settings_layout(bad_screen, -1.5);
        assert!(settings.is_valid());
        assert_eq!(settings.scale, 1.0);
        assert!(rect_is_finite(settings.nav_rail_rect));
    }
}
