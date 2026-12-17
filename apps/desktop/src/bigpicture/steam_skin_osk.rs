//! SteamOS / Steam Deck Game Mode visual skin and layout engine for the
//! On-Screen Keyboard (OSK).
//!
//! Pure geometry (`compute_osk_layout`) is decoupled from `egui::Painter`
//! rendering (`paint_osk_backdrop`, `paint_osk_candidate_strip`,
//! `paint_osk_keycap`, `paint_osk_footer_hints`) so layouts can be verified
//! deterministically across 1080p@150%, 800p@100%, and constrained viewports.

#![allow(dead_code)]

use super::osk_prefs::OskThemePreset;
use super::paint;
use super::steam_sp_tokens::{SpOskPalette, SpPalette};
use egui::epaint::Shadow;
use egui::{Align2, Color32, CornerRadius, FontId, Painter, Rect, Stroke, StrokeKind, pos2, vec2};
use ui::widgets as w;

// ---------------------------------------------------------------------------
// Exact SteamOS / Odin 3 `virtualkeyboard.css` OSK palette (via SpPalette)
// ---------------------------------------------------------------------------

/// Outer OSK panel backdrop (`#23262e`, verbatim `virtualkeyboard.css` `--background-color`).
pub const OSK_BACKDROP: Color32 = SpOskPalette::SHELL;
/// Standard character / space keycap fill (`#0e141b`, verbatim `--key-background-color`).
pub const KEY_IDLE: Color32 = SpOskPalette::NORMAL_KEY;
/// Modifier / utility keycap fill (`#000000`, verbatim `--key-shift/caps/backspace/enter-background-color`).
pub const KEY_MODIFIER: Color32 = SpOskPalette::MODIFIER_KEY;
/// Focused keycap / active candidate fill (`#ffffff`).
pub const KEY_FOCUSED: Color32 = SpOskPalette::FOCUSED_KEY;
/// High-contrast dark ink on focused white surfaces (`#0e141b`).
pub const KEY_FOCUS_TEXT: Color32 = SpOskPalette::FOCUSED_KEY_INK;
/// SteamOS signature blue accent for Enter, active toggles, focus border (`#1a9fff`).
pub const KEY_ACCENT: Color32 = SpOskPalette::ACTIVE_TOGGLE;
/// One-shot Shift latched fill (`rgba(10, 70, 73, 0.44)`, verbatim `virtualkeyboard.css`).
pub const KEY_ONESHOT_SHIFT: Color32 = Color32::from_rgba_unmultiplied_const(10, 70, 73, 112);
/// Pinyin / IME candidate strip surface (`#0e141b`, matching `virtualkeyboard.css`).
pub const CANDIDATE_BAR: Color32 = SpOskPalette::NORMAL_KEY;

/// Primary keycap label ink on dark surfaces (`#ffffff`).
pub const KEY_TEXT: Color32 = SpOskPalette::KEY_INK;
/// Secondary keycap legend / muted hint ink (`#8b929a`).
pub const KEY_SECONDARY_TEXT: Color32 = SpPalette::GREYNEUTRAL_11;
/// Subtle panel & divider hairline stroke (`#3d4450`).
pub const BORDER_SUBTLE: Color32 = SpPalette::GREYNEUTRAL_8;
/// Footer strip fill recessed under the key grid (`#060a0e`).
pub const FOOTER_BG: Color32 = SpPalette::GREYNEUTRAL_1;
/// Controller glyph badge fill in the footer hint bar (`#2d323d`).
pub const HINT_BADGE_BG: Color32 = SpPalette::GREYNEUTRAL_7;

/// Resolved OSK color set for any [`OskThemePreset`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OskSkinColors {
    pub shell_bg: Color32,
    pub key_idle: Color32,
    pub key_modifier: Color32,
    pub key_focused: Color32,
    pub key_focus_text: Color32,
    pub key_accent: Color32,
    pub key_oneshot_shift: Color32,
    pub candidate_bar: Color32,
    pub key_text: Color32,
    pub key_secondary_text: Color32,
    pub border_subtle: Color32,
    pub footer_bg: Color32,
    pub hint_badge_bg: Color32,
}

impl Default for OskSkinColors {
    fn default() -> Self {
        Self::for_preset(OskThemePreset::SteamDeckDefault)
    }
}

impl OskSkinColors {
    /// Resolve the exact color tokens for `preset`.
    /// `SteamDeckDefault` matches Odin 3 `virtualkeyboard.css` 1:1.
    pub const fn for_preset(preset: OskThemePreset) -> Self {
        match preset {
            OskThemePreset::SteamDeckDefault => Self {
                shell_bg: OSK_BACKDROP,
                key_idle: KEY_IDLE,
                key_modifier: KEY_MODIFIER,
                key_focused: KEY_FOCUSED,
                key_focus_text: KEY_FOCUS_TEXT,
                key_accent: KEY_ACCENT,
                key_oneshot_shift: KEY_ONESHOT_SHIFT,
                candidate_bar: CANDIDATE_BAR,
                key_text: KEY_TEXT,
                key_secondary_text: KEY_SECONDARY_TEXT,
                border_subtle: BORDER_SUBTLE,
                footer_bg: FOOTER_BG,
                hint_badge_bg: HINT_BADGE_BG,
            },
            OskThemePreset::NightShift => Self {
                shell_bg: Color32::from_rgb(0x24, 0x1f, 0x1b),
                key_idle: Color32::from_rgb(0x16, 0x13, 0x10),
                key_modifier: Color32::from_rgb(0x0d, 0x0b, 0x09),
                key_focused: Color32::from_rgb(0xff, 0xf5, 0xe6),
                key_focus_text: Color32::from_rgb(0x14, 0x10, 0x0c),
                key_accent: Color32::from_rgb(0xe8, 0x9b, 0x3c),
                key_oneshot_shift: Color32::from_rgba_unmultiplied_const(96, 62, 24, 140),
                candidate_bar: Color32::from_rgb(0x16, 0x13, 0x10),
                key_text: Color32::from_rgb(0xf7, 0xed, 0xe0),
                key_secondary_text: Color32::from_rgb(0xb5, 0xa5, 0x92),
                border_subtle: Color32::from_rgb(0x4a, 0x3e, 0x33),
                footer_bg: Color32::from_rgb(0x10, 0x0d, 0x0b),
                hint_badge_bg: Color32::from_rgb(0x33, 0x2b, 0x23),
            },
            OskThemePreset::HighContrast => Self {
                shell_bg: Color32::BLACK,
                key_idle: Color32::BLACK,
                key_modifier: Color32::from_rgb(0x0a, 0x0a, 0x0a),
                key_focused: Color32::WHITE,
                key_focus_text: Color32::BLACK,
                key_accent: Color32::from_rgb(0x38, 0xb6, 0xff),
                key_oneshot_shift: Color32::from_rgba_unmultiplied_const(0, 128, 128, 192),
                candidate_bar: Color32::BLACK,
                key_text: Color32::WHITE,
                key_secondary_text: Color32::from_rgb(0xe0, 0xe0, 0xe0),
                border_subtle: Color32::WHITE,
                footer_bg: Color32::BLACK,
                hint_badge_bg: Color32::from_rgb(0x1a, 0x1a, 0x1a),
            },
            OskThemePreset::OdinDark => Self {
                shell_bg: Color32::from_rgb(0x14, 0x17, 0x1d),
                key_idle: Color32::from_rgb(0x09, 0x0c, 0x11),
                key_modifier: Color32::BLACK,
                key_focused: Color32::WHITE,
                key_focus_text: Color32::from_rgb(0x09, 0x0c, 0x11),
                key_accent: KEY_ACCENT,
                key_oneshot_shift: Color32::from_rgba_unmultiplied_const(10, 70, 73, 132),
                candidate_bar: Color32::from_rgb(0x09, 0x0c, 0x11),
                key_text: Color32::WHITE,
                key_secondary_text: SpPalette::GREYNEUTRAL_11,
                border_subtle: Color32::from_rgb(0x2b, 0x31, 0x3d),
                footer_bg: Color32::from_rgb(0x05, 0x07, 0x0a),
                hint_badge_bg: Color32::from_rgb(0x1d, 0x22, 0x2b),
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Layout geometry constants
// ---------------------------------------------------------------------------

/// Target OSK height fraction of viewport height (~42%).
pub const OSK_HEIGHT_RATIO: f32 = 0.42;
/// Minimum panel height on normal viewports (clamped to viewport height on tiny screens).
pub const OSK_MIN_HEIGHT: f32 = 240.0;
/// Maximum panel height on tall viewports.
pub const OSK_MAX_HEIGHT: f32 = 380.0;
/// Nominal Pinyin / IME candidate strip height in logical px (`>= 44px` touch floor).
pub const CANDIDATE_BAR_HEIGHT: f32 = 44.0;
/// Verbatim `virtualkeyboard.css` IME candidate pill height (`28px`).
pub const CANDIDATE_PILL_HEIGHT: f32 = 28.0;
/// Minimum interactive keycap height floor on standard handheld viewports (`>= 44px`).
pub const MIN_KEYCAP_HEIGHT: f32 = 44.0;
/// Nominal bottom controller hint bar height in logical px.
pub const FOOTER_BAR_HEIGHT: f32 = 40.0;
/// Nominal horizontal & vertical gap between keycaps in logical px.
pub const KEY_GAP: f32 = 5.0;
/// Nominal vertical padding around the keycap grid.
const GRID_PAD_Y: f32 = 8.0;

/// Default SteamOS Chinese/Pinyin controller footer hints.
pub const DEFAULT_OSK_FOOTER_HINTS: &[(&str, &str)] = &[
    ("A", "输入"),
    ("X", "退格"),
    ("Y", "空格"),
    ("LB/RB", "候选翻页"),
    ("Start", "确认"),
];

// ---------------------------------------------------------------------------
// Data models
// ---------------------------------------------------------------------------

/// Visual category of an OSK keycap, determining its base SteamOS surface color
/// and accent treatment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OskKeyVisualKind {
    Char,
    Modifier,
    Space,
    Backspace,
    Enter,
    LanguageSwitch,
}

/// Visual specification for a single keycap cell in an OSK row.
#[derive(Clone, Debug, PartialEq)]
pub struct OskKeyCell {
    pub label: String,
    pub secondary_label: Option<String>,
    pub weight: f32,
    pub kind: OskKeyVisualKind,
}

impl OskKeyCell {
    /// Create a keycap cell with a primary label, proportional width weight, and visual kind.
    pub fn new(label: impl Into<String>, weight: f32, kind: OskKeyVisualKind) -> Self {
        Self {
            label: label.into(),
            secondary_label: None,
            weight,
            kind,
        }
    }

    /// Attach a secondary corner legend (e.g. shifted symbol or controller shortcut glyph).
    pub fn with_secondary(mut self, secondary: impl Into<String>) -> Self {
        self.secondary_label = Some(secondary.into());
        self
    }
}

/// Specification for rendering the 40px Pinyin / IME candidate strip.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct OskCandidateStripSpec {
    pub preedit: String,
    pub candidates: Vec<String>,
    pub selected_idx: usize,
    pub page_label: String,
    pub mode_hint: String,
}

/// Computed, non-overlapping SteamOS OSK layout geometry.
#[derive(Clone, Debug, PartialEq)]
pub struct OskLayout {
    pub panel: Rect,
    pub candidate_bar: Option<Rect>,
    pub grid_area: Rect,
    pub key_rects: Vec<Vec<Rect>>,
    pub footer: Rect,
    pub dock_top: bool,
    pub key_gap: f32,
}

// ---------------------------------------------------------------------------
// Default SteamOS QWERTY row builder (helper for callers & tests)
// ---------------------------------------------------------------------------

/// Build a canonical 5-row SteamOS QWERTY layout with proportional key weights
/// (Space `5.0`, Backspace `1.6`, Enter `1.8`, Shift `1.5`, LanguageSwitch `1.4`).
pub fn default_qwerty_rows() -> Vec<Vec<OskKeyCell>> {
    let row0 = [
        ("1", "!"), ("2", "@"), ("3", "#"), ("4", "$"), ("5", "%"),
        ("6", "^"), ("7", "&"), ("8", "*"), ("9", "("), ("0", ")"),
    ]
    .into_iter()
    .map(|(k, s)| OskKeyCell::new(k, 1.0, OskKeyVisualKind::Char).with_secondary(s))
    .chain(std::iter::once(
        OskKeyCell::new("⌫", 1.6, OskKeyVisualKind::Backspace).with_secondary("X"),
    ))
    .collect();

    let row1 = ["q", "w", "e", "r", "t", "y", "u", "i", "o", "p"]
        .into_iter()
        .map(|k| OskKeyCell::new(k, 1.0, OskKeyVisualKind::Char))
        .collect();

    let row2 = ["a", "s", "d", "f", "g", "h", "j", "k", "l"]
        .into_iter()
        .map(|k| OskKeyCell::new(k, 1.0, OskKeyVisualKind::Char))
        .chain(std::iter::once(
            OskKeyCell::new("Enter", 1.8, OskKeyVisualKind::Enter).with_secondary("Start"),
        ))
        .collect();

    let mut row3 = vec![OskKeyCell::new("Shift", 1.5, OskKeyVisualKind::Modifier).with_secondary("L2")];
    row3.extend(
        ["z", "x", "c", "v", "b", "n", "m", ",", "."]
            .into_iter()
            .map(|k| OskKeyCell::new(k, 1.0, OskKeyVisualKind::Char)),
    );

    let row4 = vec![
        OskKeyCell::new("中/EN", 1.4, OskKeyVisualKind::LanguageSwitch),
        OskKeyCell::new("123#", 1.2, OskKeyVisualKind::Modifier),
        OskKeyCell::new("Space", 5.0, OskKeyVisualKind::Space).with_secondary("Y"),
        OskKeyCell::new("←", 1.0, OskKeyVisualKind::Modifier),
        OskKeyCell::new("→", 1.0, OskKeyVisualKind::Modifier),
        OskKeyCell::new("Done", 1.4, OskKeyVisualKind::Modifier),
    ];

    vec![row0, row1, row2, row3, row4]
}

// ---------------------------------------------------------------------------
// Pure layout computation
// ---------------------------------------------------------------------------

#[inline]
fn sanitized_weight(cell: &OskKeyCell) -> f32 {
    if cell.weight.is_finite() && cell.weight > 0.0 {
        cell.weight
    } else {
        1.0
    }
}

#[inline]
fn rect_is_finite(r: Rect) -> bool {
    r.min.x.is_finite() && r.min.y.is_finite() && r.max.x.is_finite() && r.max.y.is_finite()
}

#[inline]
fn sanitize_viewport(viewport: Rect) -> Rect {
    let x0 = if viewport.min.x.is_finite() { viewport.min.x } else { 0.0 };
    let y0 = if viewport.min.y.is_finite() { viewport.min.y } else { 0.0 };
    let x1 = if viewport.max.x.is_finite() { viewport.max.x } else { x0 };
    let y1 = if viewport.max.y.is_finite() { viewport.max.y } else { y0 };
    Rect::from_min_max(pos2(x0.min(x1), y0.min(y1)), pos2(x0.max(x1), y0.max(y1)))
}

/// Compute exact, non-overlapping SteamOS OSK layout rects for `viewport`.
///
/// Guarantees:
/// - `panel` spans full viewport width, top- or bottom-docked, with height
///   `(viewport.height() * 0.42).clamp(240.0, 380.0)` expanded up to `OSK_MAX_HEIGHT`
///   when needed on standard handheld viewports (`>= 600px` tall) so keycaps stay `>= 44px`,
///   and capped to `viewport.height()`.
/// - Every returned rect has finite, non-negative width and height and stays within `panel`.
/// - `candidate_bar` (if present), `grid_area`, and `footer` never overlap.
/// - Keys within each row have proportional widths matching `cell.weight`,
///   separated by `KEY_GAP` (5px, gracefully compressed only on tiny viewports),
///   summing cleanly to `grid_area.width()`.
pub fn compute_osk_layout(
    viewport: Rect,
    dock_top: bool,
    has_candidates: bool,
    rows: &[Vec<OskKeyCell>],
) -> OskLayout {
    // Sanitize degenerate, non-finite, or inverted viewports so all downstream math is finite and non-negative.
    let safe_vp = sanitize_viewport(viewport);
    let vp_left = safe_vp.min.x;
    let vp_top = safe_vp.min.y;
    let vp_w = safe_vp.width().max(0.0);
    let vp_h = safe_vp.height().max(0.0);
    let vp_right = vp_left + vp_w;
    let vp_bottom = vp_top + vp_h;

    let base_panel_h = (vp_h * OSK_HEIGHT_RATIO).clamp(OSK_MIN_HEIGHT, OSK_MAX_HEIGHT);
    let fixed_bars = FOOTER_BAR_HEIGHT + if has_candidates { CANDIDATE_BAR_HEIGHT } else { 0.0 };
    let min_for_keys = if !rows.is_empty() && vp_h >= 600.0 {
        let rc = rows.len() as f32;
        let gaps = KEY_GAP * rows.len().saturating_sub(1) as f32;
        fixed_bars + GRID_PAD_Y * 2.0 + rc * MIN_KEYCAP_HEIGHT + gaps
    } else {
        0.0
    };
    let panel_h = base_panel_h
        .max(min_for_keys)
        .clamp(OSK_MIN_HEIGHT, OSK_MAX_HEIGHT)
        .min(vp_h);

    let (panel_top, panel_bottom) = if dock_top {
        (vp_top, vp_top + panel_h)
    } else {
        (vp_bottom - panel_h, vp_bottom)
    };
    let panel = Rect::from_min_max(pos2(vp_left, panel_top), pos2(vp_right, panel_bottom));

    // Allocate fixed bars cleanly even when panel_h is smaller than their combined nominal height.
    let (cand_h, footer_h) = if has_candidates {
        let fixed_total = CANDIDATE_BAR_HEIGHT + FOOTER_BAR_HEIGHT;
        if panel_h >= fixed_total {
            (CANDIDATE_BAR_HEIGHT, FOOTER_BAR_HEIGHT)
        } else {
            let scale = if fixed_total > 0.0 { panel_h / fixed_total } else { 0.0 };
            let ch = (CANDIDATE_BAR_HEIGHT * scale).clamp(0.0, panel_h);
            let fh = (panel_h - ch).clamp(0.0, FOOTER_BAR_HEIGHT);
            (ch, fh)
        }
    } else {
        (0.0, FOOTER_BAR_HEIGHT.min(panel_h))
    };

    let mut cursor_y = panel.top();
    let candidate_bar = if has_candidates {
        let r = Rect::from_min_max(
            pos2(panel.left(), cursor_y),
            pos2(panel.right(), (cursor_y + cand_h).min(panel.bottom())),
        );
        cursor_y = r.bottom();
        Some(r)
    } else {
        None
    };

    let footer_top = (panel.bottom() - footer_h).max(cursor_y);
    let footer = Rect::from_min_max(
        pos2(panel.left(), footer_top),
        pos2(panel.right(), panel.bottom()),
    );

    let avail_h = (footer_top - cursor_y).max(0.0);
    let grid_pad_y = GRID_PAD_Y.min(avail_h * 0.25);
    let grid_pad_x = (panel.width() * 0.015).clamp(4.0, 16.0).min(panel.width() * 0.25);

    let grid_left = panel.left() + grid_pad_x;
    let grid_right = (panel.right() - grid_pad_x).max(grid_left);
    let grid_top = cursor_y + grid_pad_y;
    let grid_bottom = (footer_top - grid_pad_y).max(grid_top);
    let grid_area = Rect::from_min_max(pos2(grid_left, grid_top), pos2(grid_right, grid_bottom));

    // Compute per-row and per-key rects.
    let row_count = rows.len();
    let mut key_rects = Vec::with_capacity(row_count);
    let mut effective_gap = KEY_GAP;

    if row_count > 0 {
        let gap_y = if row_count > 1 {
            KEY_GAP.min(grid_area.height() / (row_count as f32 * 2.0))
        } else {
            0.0
        };
        if row_count > 1 {
            effective_gap = effective_gap.min(gap_y);
        }
        let total_gap_y = gap_y * (row_count.saturating_sub(1) as f32);
        let row_h = ((grid_area.height() - total_gap_y) / row_count as f32).max(0.0);

        for (r_idx, row) in rows.iter().enumerate() {
            let row_top = (grid_area.top() + r_idx as f32 * (row_h + gap_y)).min(grid_area.bottom());
            let row_bottom = if r_idx + 1 == row_count {
                grid_area.bottom()
            } else {
                (row_top + row_h).min(grid_area.bottom())
            }
            .max(row_top);

            let col_count = row.len();
            if col_count == 0 {
                key_rects.push(Vec::new());
                continue;
            }

            let gap_x = if col_count > 1 {
                KEY_GAP.min(grid_area.width() / (col_count as f32 * 2.0))
            } else {
                0.0
            };
            if col_count > 1 {
                effective_gap = effective_gap.min(gap_x);
            }

            let total_gap_x = gap_x * (col_count.saturating_sub(1) as f32);
            let usable_w = (grid_area.width() - total_gap_x).max(0.0);
            let total_weight: f32 = row.iter().map(sanitized_weight).sum();

            let mut row_rects = Vec::with_capacity(col_count);
            let mut x = grid_area.left();

            for (c_idx, cell) in row.iter().enumerate() {
                let w = if total_weight > 0.0 {
                    usable_w * (sanitized_weight(cell) / total_weight)
                } else {
                    0.0
                };
                let key_left = x.min(grid_area.right());
                let key_right = if c_idx + 1 == col_count {
                    grid_area.right()
                } else {
                    (x + w).min(grid_area.right())
                }
                .max(key_left);

                row_rects.push(Rect::from_min_max(
                    pos2(key_left, row_top),
                    pos2(key_right, row_bottom),
                ));
                x = key_right + gap_x;
            }

            key_rects.push(row_rects);
        }
    }

    OskLayout {
        panel,
        candidate_bar,
        grid_area,
        key_rects,
        footer,
        dock_top,
        key_gap: effective_gap,
    }
}

// ---------------------------------------------------------------------------
// egui 0.37 Painting helpers
// ---------------------------------------------------------------------------

/// Paint the SteamOS OSK overlay backdrop and top transition scrim for `panel`.
pub fn paint_osk_overlay_backdrop(
    painter: &Painter,
    screen: Rect,
    panel: Rect,
    scale: f32,
    colors: &OskSkinColors,
) {
    if !rect_is_finite(panel) || !panel.is_positive() {
        return;
    }
    let fade_top = Rect::from_min_max(
        pos2(screen.left(), (panel.top() - 28.0 * scale).max(screen.top())),
        pos2(screen.right(), panel.top()),
    );
    let edge = Rect::from_min_size(panel.min, vec2(panel.width(), (2.0 * scale).max(1.5)));
    let scrim_rgb = colors.key_idle;
    w::gradient(
        painter,
        fade_top,
        Color32::from_rgba_unmultiplied(scrim_rgb.r(), scrim_rgb.g(), scrim_rgb.b(), 0),
        Color32::from_rgba_unmultiplied(scrim_rgb.r(), scrim_rgb.g(), scrim_rgb.b(), 170),
        false,
    );
    painter.rect_filled(panel, CornerRadius::ZERO, colors.shell_bg);
    painter.rect_filled(edge, CornerRadius::ZERO, colors.border_subtle);
}

/// Compute non-overlapping geometry for the inline `s_rgExtendedKeys` accented-character popup
/// strip anchored above `anchor` (or below if near the top of `screen`).
pub fn compute_extended_keys_popup_layout(
    screen: Rect,
    anchor: Rect,
    count: usize,
    scale: f32,
    has_hint: bool,
) -> (Rect, Vec<Rect>) {
    if count == 0 || !rect_is_finite(screen) || !rect_is_finite(anchor) {
        return (Rect::NOTHING, Vec::new());
    }
    let safe_scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let pad = (6.0 * safe_scale).clamp(4.0, 10.0);
    let gap = (4.0 * safe_scale).clamp(3.0, 7.0);
    let pill_w = (44.0 * safe_scale).clamp(38.0, 56.0);
    let pill_h = (44.0 * safe_scale).clamp(40.0, 54.0);
    let hint_h = if has_hint { (16.0 * safe_scale).clamp(13.0, 20.0) } else { 0.0 };

    let total_pills_w = count as f32 * pill_w + count.saturating_sub(1) as f32 * gap;
    let max_popup_w = (screen.width() - 16.0).max(pill_w + pad * 2.0);
    let popup_w = (total_pills_w + pad * 2.0).min(max_popup_w);
    let effective_pill_w = ((popup_w - pad * 2.0 - count.saturating_sub(1) as f32 * gap) / count as f32).max(20.0);
    let popup_h = pad * 2.0 + pill_h + hint_h;

    let min_x = screen.left() + 8.0;
    let max_x = (screen.right() - 8.0 - popup_w).max(min_x);
    let popup_x = (anchor.center().x - popup_w * 0.5).clamp(min_x, max_x);

    let above_y = anchor.top() - popup_h - (6.0 * safe_scale).clamp(4.0, 10.0);
    let popup_y = if above_y >= screen.top() + 4.0 {
        above_y
    } else {
        (anchor.bottom() + (6.0 * safe_scale).clamp(4.0, 10.0))
            .min((screen.bottom() - popup_h - 4.0).max(screen.top() + 4.0))
    };

    let popup_rect = Rect::from_min_size(pos2(popup_x, popup_y), vec2(popup_w, popup_h));
    let mut pill_rects = Vec::with_capacity(count);
    let mut x = popup_rect.left() + pad;
    let pill_y = popup_rect.top() + pad;
    for _ in 0..count {
        pill_rects.push(Rect::from_min_size(pos2(x, pill_y), vec2(effective_pill_w, pill_h)));
        x += effective_pill_w + gap;
    }
    (popup_rect, pill_rects)
}

/// Paint the inline `#1A9FFF` / `#FFFFFF` extended accented-character popup strip above a
/// long-pressed key, returning `(popup_rect, pill_rects)` for pointer/touch hit-testing.
#[allow(clippy::too_many_arguments)]
pub fn paint_extended_keys_popup(
    painter: &Painter,
    screen: Rect,
    anchor: Rect,
    variants: &[char],
    selected: usize,
    scale: f32,
    colors: &OskSkinColors,
    hint: &str,
) -> (Rect, Vec<Rect>) {
    let has_hint = !hint.is_empty();
    let (popup_rect, pill_rects) =
        compute_extended_keys_popup_layout(screen, anchor, variants.len(), scale, has_hint);
    if pill_rects.is_empty() || !popup_rect.is_positive() {
        return (popup_rect, pill_rects);
    }

    let safe_scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let r = paint::radius((6.0 * safe_scale).clamp(4.0, 9.0));
    let shadow = Shadow {
        offset: [0, 4],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(180),
    };
    painter.add(shadow.as_shape(popup_rect, r));
    painter.rect_filled(popup_rect, r, colors.shell_bg);
    painter.rect_stroke(
        popup_rect,
        r,
        Stroke::new((2.0 * safe_scale).clamp(1.5, 2.5), colors.key_accent),
        StrokeKind::Inside,
    );

    let font_size = (20.0 * safe_scale).clamp(15.0, 26.0);
    let pill_r = paint::radius((4.0 * safe_scale).clamp(3.0, 6.0));
    for (idx, (&ch, &pill_rect)) in variants.iter().zip(pill_rects.iter()).enumerate() {
        let is_sel = idx == selected;
        let fill = if is_sel { colors.key_focused } else { colors.key_idle };
        let fg = if is_sel { colors.key_focus_text } else { colors.key_text };
        painter.rect_filled(pill_rect, pill_r, fill);
        let stroke = if is_sel {
            Stroke::new((2.0 * safe_scale).clamp(1.5, 2.5), colors.key_accent)
        } else {
            Stroke::new(1.0, colors.border_subtle)
        };
        painter.rect_stroke(pill_rect, pill_r, stroke, StrokeKind::Inside);
        let mut buf = [0u8; 4];
        let label = ch.encode_utf8(&mut buf);
        paint::line(
            painter,
            pill_rect.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(font_size),
            fg,
            (pill_rect.width() - 4.0).max(1.0),
        );
    }

    if has_hint {
        let hint_y = popup_rect.bottom() - (8.0 * safe_scale).clamp(6.0, 11.0);
        paint::line(
            painter,
            pos2(popup_rect.center().x, hint_y),
            Align2::CENTER_CENTER,
            hint,
            FontId::proportional((10.5 * safe_scale).clamp(9.0, 13.0)),
            colors.key_secondary_text,
            (popup_rect.width() - 10.0).max(1.0),
        );
    }

    (popup_rect, pill_rects)
}

/// Paint the SteamOS OSK outer panel backdrop, directional drop shadow,
/// exposed edge highlight, and footer divider.
pub fn paint_osk_backdrop(painter: &Painter, layout: &OskLayout) {
    if !rect_is_finite(layout.panel) || !layout.panel.is_positive() {
        return;
    }

    // Soft shadow cast toward the viewport content.
    let shadow_offset_y: i8 = if layout.dock_top { 8 } else { -8 };
    let shadow = Shadow {
        offset: [0, shadow_offset_y],
        blur: 28,
        spread: 0,
        color: Color32::from_black_alpha(150),
    };
    painter.add(shadow.as_shape(layout.panel, CornerRadius::ZERO));

    // Main backdrop fill.
    painter.rect_filled(layout.panel, CornerRadius::ZERO, OSK_BACKDROP);

    // Crisp 1px SteamOS border along the exposed edge.
    let border_y = if layout.dock_top {
        layout.panel.bottom()
    } else {
        layout.panel.top()
    };
    painter.line_segment(
        [pos2(layout.panel.left(), border_y), pos2(layout.panel.right(), border_y)],
        Stroke::new(1.0, BORDER_SUBTLE),
    );

    // Subtle divider above the footer hint bar.
    if layout.footer.is_positive() && layout.footer.top() > layout.panel.top() {
        painter.line_segment(
            [layout.footer.left_top(), layout.footer.right_top()],
            Stroke::new(1.0, BORDER_SUBTLE.gamma_multiply(0.75)),
        );
    }
}

/// Paint the 40px SteamOS Pinyin / IME candidate strip (mode badge, preedit text,
/// selectable candidate pills, and right-aligned LB/RB page indicator).
///
/// Returns the painted bounding rects of each visible candidate pill for touch/click hit-testing.
pub fn paint_osk_candidate_strip(
    painter: &Painter,
    rect: Rect,
    spec: &OskCandidateStripSpec,
) -> Vec<Rect> {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return Vec::new();
    }

    let p = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
    p.rect_filled(rect, CornerRadius::ZERO, CANDIDATE_BAR);
    p.line_segment(
        [rect.left_bottom(), rect.right_bottom()],
        Stroke::new(1.0, BORDER_SUBTLE),
    );

    let pad_x = (rect.width() * 0.015).clamp(6.0, 16.0);
    let cy = rect.center().y;
    let pill_h = CANDIDATE_PILL_HEIGHT.min((rect.height() - 8.0).max(14.0));
    let font_size = (pill_h * 0.56).clamp(11.0, 16.0);
    let font = FontId::proportional(font_size);
    let small_font = FontId::proportional((font_size * 0.85).clamp(10.0, 13.5));

    // Reserve right-hand space for the LB/RB page indicator.
    let mut right_limit = rect.right() - pad_x;
    if !spec.page_label.is_empty() {
        let page_w = paint::text_width(&p, &spec.page_label, small_font.clone());
        let badge_w = (page_w + 18.0).min(rect.width() * 0.35);
        let badge_rect = Rect::from_min_max(
            pos2((right_limit - badge_w).max(rect.left() + pad_x), cy - pill_h * 0.5),
            pos2(right_limit, cy + pill_h * 0.5),
        );
        if badge_rect.is_positive() {
            p.rect_filled(badge_rect, paint::radius(6.0), KEY_MODIFIER);
            p.rect_stroke(
                badge_rect,
                paint::radius(6.0),
                Stroke::new(1.0, BORDER_SUBTLE),
                StrokeKind::Inside,
            );
            paint::line(
                &p,
                badge_rect.center(),
                Align2::CENTER_CENTER,
                &spec.page_label,
                small_font.clone(),
                KEY_SECONDARY_TEXT,
                (badge_rect.width() - 8.0).max(1.0),
            );
            right_limit = badge_rect.left() - 10.0;
        }
    }

    let mut x = rect.left() + pad_x;

    // Optional mode hint badge (e.g. "拼" / "EN").
    if !spec.mode_hint.is_empty() && x < right_limit {
        let hint_w = (paint::text_width(&p, &spec.mode_hint, small_font.clone()) + 14.0).max(24.0);
        let hint_rect = Rect::from_min_size(
            pos2(x, cy - pill_h * 0.5),
            vec2(hint_w.min((right_limit - x).max(0.0)), pill_h),
        );
        if hint_rect.is_positive() {
            p.rect_filled(hint_rect, paint::radius(6.0), KEY_ACCENT.gamma_multiply(0.24));
            p.rect_stroke(
                hint_rect,
                paint::radius(6.0),
                Stroke::new(1.0, KEY_ACCENT.gamma_multiply(0.7)),
                StrokeKind::Inside,
            );
            paint::line(
                &p,
                hint_rect.center(),
                Align2::CENTER_CENTER,
                &spec.mode_hint,
                small_font.clone(),
                KEY_ACCENT,
                (hint_rect.width() - 6.0).max(1.0),
            );
            x = hint_rect.right() + 8.0;
        }
    }

    // Preedit spelling text in SteamOS blue accent.
    if !spec.preedit.is_empty() && x < right_limit {
        let max_preedit_w = ((right_limit - x) * 0.35).max(40.0).min(right_limit - x);
        let drawn = paint::line(
            &p,
            pos2(x, cy),
            Align2::LEFT_CENTER,
            &spec.preedit,
            font.clone(),
            KEY_ACCENT,
            max_preedit_w.max(1.0),
        );
        x = drawn.right() + 10.0;
        if x + 6.0 < right_limit {
            p.line_segment(
                [pos2(x, rect.top() + 8.0), pos2(x, rect.bottom() - 8.0)],
                Stroke::new(1.0, BORDER_SUBTLE),
            );
            x += 10.0;
        }
    }

    // Selectable candidate pills.
    let mut pill_rects = Vec::with_capacity(spec.candidates.len());
    let pill_gap = 6.0;

    for (idx, candidate) in spec.candidates.iter().enumerate() {
        let remaining = right_limit - x;
        if remaining < 24.0 {
            break;
        }
        let display = format!("{}. {}", idx + 1, candidate);
        let text_w = paint::text_width(&p, &display, font.clone());
        let pill_w = (text_w + 18.0).min(remaining);
        let pill_rect = Rect::from_min_size(pos2(x, cy - pill_h * 0.5), vec2(pill_w, pill_h));
        if !pill_rect.is_positive() {
            break;
        }

        let selected = idx == spec.selected_idx;
        let fill = if selected { KEY_FOCUSED } else { KEY_IDLE };
        let fg = if selected { KEY_FOCUS_TEXT } else { KEY_TEXT };
        let r = paint::radius(6.0);

        p.rect_filled(pill_rect, r, fill);
        if selected {
            p.rect_stroke(pill_rect, r, Stroke::new(1.5, KEY_ACCENT), StrokeKind::Inside);
        }

        paint::line(
            &p,
            pill_rect.center(),
            Align2::CENTER_CENTER,
            &display,
            font.clone(),
            fg,
            (pill_rect.width() - 10.0).max(1.0),
        );

        pill_rects.push(pill_rect);
        x = pill_rect.right() + pill_gap;
    }

    pill_rects
}

/// Paint a single SteamOS keycap with exact idle/modifier/accent/focused/pressed states.
pub fn paint_osk_keycap(
    painter: &Painter,
    rect: Rect,
    cell: &OskKeyCell,
    focused: bool,
    active: bool,
    pressed: bool,
) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }

    let drawn = if pressed {
        let inset = (rect.width().min(rect.height()) * 0.04).clamp(0.5, 1.5);
        let shrunk = rect.shrink(inset);
        if shrunk.is_positive() { shrunk } else { rect }
    } else {
        rect
    };

    let corner = paint::radius((drawn.height() * 0.14).clamp(3.0, 7.0));

    let base_fill = match cell.kind {
        OskKeyVisualKind::Char | OskKeyVisualKind::Space => KEY_IDLE,
        OskKeyVisualKind::Modifier
        | OskKeyVisualKind::Backspace
        | OskKeyVisualKind::LanguageSwitch => KEY_MODIFIER,
        OskKeyVisualKind::Enter => KEY_ACCENT,
    };

    let fill = if focused {
        if pressed {
            w::mix(KEY_FOCUSED, KEY_ACCENT, 0.18)
        } else {
            KEY_FOCUSED
        }
    } else if active {
        let latched = w::mix(base_fill, KEY_ACCENT, 0.42);
        if pressed { w::mix(latched, Color32::BLACK, 0.18) } else { latched }
    } else if pressed {
        w::mix(base_fill, Color32::WHITE, 0.14)
    } else {
        base_fill
    };

    let fg = if focused { KEY_FOCUS_TEXT } else { KEY_TEXT };
    let sec_fg = if focused {
        KEY_FOCUS_TEXT.gamma_multiply(0.65)
    } else {
        KEY_SECONDARY_TEXT
    };

    if focused {
        let glow = Shadow {
            offset: [0, 2],
            blur: 14,
            spread: 0,
            color: KEY_ACCENT.gamma_multiply(0.45),
        };
        painter.add(glow.as_shape(drawn, corner));
    }

    painter.rect_filled(drawn, corner, fill);

    // Single crisp border stroke per keycap state (zero double borders).
    let border_stroke = if focused {
        Stroke::new(if pressed { 1.5 } else { 2.0 }, KEY_ACCENT)
    } else if active {
        Stroke::new(1.25, KEY_ACCENT.gamma_multiply(0.85))
    } else if pressed {
        Stroke::new(1.0, KEY_ACCENT.gamma_multiply(0.70))
    } else {
        Stroke::new(1.0, BORDER_SUBTLE.gamma_multiply(0.6))
    };
    painter.rect_stroke(drawn, corner, border_stroke, StrokeKind::Inside);

    // Active latch indicator pip along the bottom edge for non-focused latched modifiers.
    if active && !focused && drawn.width() >= 18.0 && drawn.height() >= 18.0 {
        let bar_w = (drawn.width() * 0.34).clamp(10.0, 28.0);
        let bar_rect = Rect::from_center_size(
            pos2(drawn.center().x, drawn.bottom() - 4.0),
            vec2(bar_w, 2.5),
        );
        painter.rect_filled(bar_rect, paint::radius(1.5), KEY_ACCENT);
    }

    // Secondary corner legend (shifted glyph or controller button shortcut).
    let secondary = cell.secondary_label.as_deref().filter(|s| !s.is_empty());
    let has_secondary = secondary.is_some();
    if let Some(sec) = secondary.filter(|_| drawn.height() >= 24.0 && drawn.width() >= 22.0) {
        let sec_size = (drawn.height() * 0.24).clamp(9.0, 12.0);
        paint::line(
            painter,
            pos2(drawn.right() - 6.0, drawn.top() + 4.0),
            Align2::RIGHT_TOP,
            sec,
            FontId::proportional(sec_size),
            sec_fg,
            (drawn.width() - 10.0).max(1.0),
        );
    }

    // Primary label.
    let label_scale = match cell.kind {
        OskKeyVisualKind::Char => 0.44,
        _ => 0.36,
    };
    let font_size = (drawn.height() * label_scale).clamp(10.0, 20.0);
    let label_y = if has_secondary && drawn.height() >= 30.0 {
        drawn.center().y + drawn.height() * 0.08
    } else {
        drawn.center().y
    };
    paint::line(
        painter,
        pos2(drawn.center().x, label_y),
        Align2::CENTER_CENTER,
        &cell.label,
        FontId::proportional(font_size),
        fg,
        (drawn.width() - 8.0).max(1.0),
    );
}

/// Paint the 34px bottom controller hint bar (e.g. `DEFAULT_OSK_FOOTER_HINTS`:
/// `A 输入 · X 退格 · Y 空格 · LB/RB 候选翻页 · Start 确认`).
pub fn paint_osk_footer_hints(painter: &Painter, rect: Rect, hints: &[(&str, &str)]) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }

    let p = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
    p.rect_filled(rect, CornerRadius::ZERO, FOOTER_BG);

    let active_hints = if hints.is_empty() {
        DEFAULT_OSK_FOOTER_HINTS
    } else {
        hints
    };

    let pad_x = (rect.width() * 0.015).clamp(6.0, 16.0);
    let cy = rect.center().y;
    let badge_h = (rect.height() - 10.0).clamp(14.0, 22.0);
    let badge_font = FontId::proportional((badge_h * 0.62).clamp(9.5, 13.0));
    let action_font = FontId::proportional((badge_h * 0.66).clamp(10.0, 13.5));

    let item_gap = 16.0;
    let inner_gap = 6.0;
    let mut x = rect.left() + pad_x;
    let right_limit = rect.right() - pad_x;

    for (badge, action) in active_hints {
        if x >= right_limit {
            break;
        }
        let is_round = badge.chars().count() == 1;
        let badge_w = if is_round {
            badge_h
        } else {
            (paint::text_width(&p, badge, badge_font.clone()) + 12.0).max(badge_h)
        };
        let action_w = paint::text_width(&p, action, action_font.clone());
        let total_w = badge_w + inner_gap + action_w;

        if x + badge_w > right_limit {
            break;
        }

        let badge_rect = Rect::from_min_size(pos2(x, cy - badge_h * 0.5), vec2(badge_w, badge_h));
        if is_round {
            p.circle_filled(badge_rect.center(), badge_h * 0.5, HINT_BADGE_BG);
            p.circle_stroke(
                badge_rect.center(),
                (badge_h * 0.5 - 0.5).max(0.0),
                Stroke::new(1.0, KEY_SECONDARY_TEXT.gamma_multiply(0.75)),
            );
        } else {
            let r = paint::radius(badge_h * 0.32);
            p.rect_filled(badge_rect, r, HINT_BADGE_BG);
            p.rect_stroke(
                badge_rect,
                r,
                Stroke::new(1.0, KEY_SECONDARY_TEXT.gamma_multiply(0.75)),
                StrokeKind::Inside,
            );
        }
        paint::line(
            &p,
            badge_rect.center(),
            Align2::CENTER_CENTER,
            badge,
            badge_font.clone(),
            KEY_TEXT,
            (badge_rect.width() - 4.0).max(1.0),
        );

        let text_x = badge_rect.right() + inner_gap;
        let avail_action_w = right_limit - text_x;
        if avail_action_w > 6.0 {
            paint::line(
                &p,
                pos2(text_x, cy),
                Align2::LEFT_CENTER,
                action,
                action_font.clone(),
                KEY_SECONDARY_TEXT,
                avail_action_w,
            );
        }

        x += total_w + item_gap;
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f32 = 1e-2;

    fn assert_non_negative(r: Rect, name: &str) {
        assert!(r.min.x.is_finite() && r.min.y.is_finite(), "{name} min not finite: {r:?}");
        assert!(r.max.x.is_finite() && r.max.y.is_finite(), "{name} max not finite: {r:?}");
        assert!(r.width() >= 0.0, "{name} negative width: {}", r.width());
        assert!(r.height() >= 0.0, "{name} negative height: {}", r.height());
    }

    fn assert_contained(inner: Rect, outer: Rect, name: &str) {
        assert!(
            inner.left() >= outer.left() - EPS
                && inner.right() <= outer.right() + EPS
                && inner.top() >= outer.top() - EPS
                && inner.bottom() <= outer.bottom() + EPS,
            "{name} ({inner:?}) escaped outer ({outer:?})"
        );
    }

    fn assert_no_overlap(a: Rect, b: Rect, name: &str) {
        let sep_x = a.right() <= b.left() + EPS || b.right() <= a.left() + EPS;
        let sep_y = a.bottom() <= b.top() + EPS || b.bottom() <= a.top() + EPS;
        assert!(sep_x || sep_y, "{name} overlapped: a={a:?}, b={b:?}");
    }

    fn assert_layout_invariants(viewport: Rect, layout: &OskLayout) {
        let safe_vp = Rect::from_min_max(
            pos2(viewport.min.x.min(viewport.max.x), viewport.min.y.min(viewport.max.y)),
            pos2(viewport.min.x.max(viewport.max.x), viewport.min.y.max(viewport.max.y)),
        );

        assert_non_negative(layout.panel, "panel");
        assert_non_negative(layout.grid_area, "grid_area");
        assert_non_negative(layout.footer, "footer");

        assert_contained(layout.panel, safe_vp, "panel");
        assert_contained(layout.grid_area, layout.panel, "grid_area");
        assert_contained(layout.footer, layout.panel, "footer");
        assert_no_overlap(layout.grid_area, layout.footer, "grid_area vs footer");

        if let Some(cand) = layout.candidate_bar {
            assert_non_negative(cand, "candidate_bar");
            assert_contained(cand, layout.panel, "candidate_bar");
            assert_no_overlap(cand, layout.grid_area, "candidate_bar vs grid_area");
            assert_no_overlap(cand, layout.footer, "candidate_bar vs footer");
        }

        // Verify all keycaps are non-negative, inside grid_area, and pairwise non-overlapping.
        let mut prev_row_bottom: Option<f32> = None;
        for (ri, row) in layout.key_rects.iter().enumerate() {
            let mut row_bottom: Option<f32> = None;
            for (ci, key) in row.iter().enumerate() {
                assert_non_negative(*key, &format!("key[{ri}][{ci}]"));
                assert_contained(*key, layout.grid_area, &format!("key[{ri}][{ci}]"));
                if let Some(prev_b) = prev_row_bottom {
                    assert!(
                        key.top() >= prev_b - EPS,
                        "row {ri} key {ci} overlaps previous row: top={} prev_bottom={prev_b}",
                        key.top()
                    );
                }
                if ci > 0 {
                    assert_no_overlap(row[ci - 1], *key, &format!("row {ri} keys {} vs {ci}", ci - 1));
                }
                row_bottom = Some(row_bottom.map_or(key.bottom(), |b| b.max(key.bottom())));
            }
            if row_bottom.is_some() {
                prev_row_bottom = row_bottom;
            }
        }
    }

    #[test]
    fn palette_constants_match_steamos_hex() {
        assert_eq!(OSK_BACKDROP, Color32::from_rgb(0x23, 0x26, 0x2e));
        assert_ne!(OSK_BACKDROP, Color32::from_rgb(0x17, 0x1a, 0x21));
        assert_eq!(KEY_IDLE, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_ne!(KEY_IDLE, Color32::from_rgb(0x2a, 0x2f, 0x3a));
        assert_eq!(KEY_MODIFIER, Color32::from_rgb(0x00, 0x00, 0x00));
        assert_ne!(KEY_MODIFIER, Color32::from_rgb(0x1f, 0x24, 0x2e));
        assert_eq!(KEY_FOCUSED, Color32::from_rgb(0xff, 0xff, 0xff));
        assert_eq!(KEY_FOCUS_TEXT, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(KEY_ACCENT, Color32::from_rgb(0x1a, 0x9f, 0xff));
        assert_eq!(KEY_ONESHOT_SHIFT, Color32::from_rgba_unmultiplied(10, 70, 73, 112));
        assert_eq!(CANDIDATE_BAR, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_ne!(CANDIDATE_BAR, Color32::from_rgb(0x1b, 0x28, 0x38));
        assert_eq!(CANDIDATE_PILL_HEIGHT, 28.0);
        assert!(CANDIDATE_BAR_HEIGHT >= 44.0);
        assert!(FOOTER_BAR_HEIGHT >= 40.0);
    }

    fn relative_luminance(c: Color32) -> f32 {
        fn channel(v: u8) -> f32 {
            let s = f32::from(v) / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
    }

    fn contrast_ratio(a: Color32, b: Color32) -> f32 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn all_four_osk_theme_presets_satisfy_contrast_and_virtualkeyboard_css_defaults() {
        let default_colors = OskSkinColors::for_preset(OskThemePreset::SteamDeckDefault);
        assert_eq!(default_colors.shell_bg, Color32::from_rgb(0x23, 0x26, 0x2e));
        assert_eq!(default_colors.key_idle, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(default_colors.key_modifier, Color32::BLACK);
        assert_eq!(default_colors.key_focused, Color32::WHITE);
        assert_eq!(default_colors.key_focus_text, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(default_colors.key_accent, Color32::from_rgb(0x1a, 0x9f, 0xff));
        assert_eq!(default_colors.key_oneshot_shift, KEY_ONESHOT_SHIFT);

        for preset in OskThemePreset::ALL {
            let c = OskSkinColors::for_preset(preset);
            let idle_contrast = contrast_ratio(c.key_text, c.key_idle);
            let mod_contrast = contrast_ratio(c.key_text, c.key_modifier);
            let focus_contrast = contrast_ratio(c.key_focus_text, c.key_focused);
            assert!(
                idle_contrast >= 7.0,
                "{preset:?} idle key text contrast too low: {idle_contrast:.2}"
            );
            assert!(
                mod_contrast >= 7.0,
                "{preset:?} modifier key text contrast too low: {mod_contrast:.2}"
            );
            assert!(
                focus_contrast >= 7.0,
                "{preset:?} focused key text contrast too low: {focus_contrast:.2}"
            );
        }

        let hc = OskSkinColors::for_preset(OskThemePreset::HighContrast);
        assert_eq!(hc.shell_bg, Color32::BLACK);
        assert_eq!(hc.key_focused, Color32::WHITE);
        assert_eq!(hc.key_focus_text, Color32::BLACK);
        assert!(contrast_ratio(hc.key_text, hc.key_idle) >= 20.0);
        assert!(contrast_ratio(hc.key_focus_text, hc.key_focused) >= 20.0);
    }

    #[test]
    fn extended_keys_popup_layout_is_clamped_and_non_overlapping() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let anchor = Rect::from_min_size(pos2(120.0, 560.0), vec2(60.0, 50.0));
        let (popup, pills) = compute_extended_keys_popup_layout(screen, anchor, 8, 1.0, true);
        assert_contained(popup, screen, "extended popup");
        assert_eq!(pills.len(), 8);
        for (i, pill) in pills.iter().enumerate() {
            assert_contained(*pill, popup, &format!("ext pill {i}"));
            assert!(pill.height() >= 40.0);
            if i > 0 {
                assert_no_overlap(pills[i - 1], *pill, "extended popup pills");
            }
        }

        // Edge anchor near left border stays inside screen.
        let left_anchor = Rect::from_min_size(pos2(2.0, 560.0), vec2(40.0, 50.0));
        let (left_popup, _) = compute_extended_keys_popup_layout(screen, left_anchor, 6, 1.0, false);
        assert_contained(left_popup, screen, "left-edge extended popup");
    }

    #[test]
    fn layout_1080p_at_150_percent_dpi() {
        // 1920x1080 at 150% DPI scaling => 1280x720 logical points.
        let vp = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let rows = default_qwerty_rows();

        let layout = compute_osk_layout(vp, false, true, &rows);
        assert_layout_invariants(vp, &layout);

        assert!((layout.panel.width() - 1280.0).abs() < EPS);
        assert!(layout.panel.height() >= 340.0 - EPS && layout.panel.height() <= OSK_MAX_HEIGHT + EPS);
        assert!((layout.panel.bottom() - 720.0).abs() < EPS);
        assert!((layout.candidate_bar.unwrap().height() - CANDIDATE_BAR_HEIGHT).abs() < EPS);
        assert!(layout.candidate_bar.unwrap().height() >= MIN_KEYCAP_HEIGHT);
        assert!((layout.footer.height() - FOOTER_BAR_HEIGHT).abs() < EPS);
        assert!((layout.key_gap - KEY_GAP).abs() < EPS);
        assert_eq!(layout.key_rects.len(), rows.len());
        for (ri, row) in layout.key_rects.iter().enumerate() {
            for (ci, key) in row.iter().enumerate() {
                assert!(
                    key.height() >= MIN_KEYCAP_HEIGHT - EPS,
                    "1280x720 key[{ri}][{ci}] height {} < 44px",
                    key.height()
                );
            }
        }
    }

    #[test]
    fn layout_800p_at_100_percent_steam_deck() {
        // Steam Deck native 1280x800 at 100% DPI.
        let vp = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let rows = default_qwerty_rows();

        let layout = compute_osk_layout(vp, false, false, &rows);
        assert_layout_invariants(vp, &layout);

        assert!((layout.panel.width() - 1280.0).abs() < EPS);
        assert!((layout.panel.height() - 336.0).abs() < EPS);
        assert!(layout.candidate_bar.is_none());
        assert!((layout.footer.height() - FOOTER_BAR_HEIGHT).abs() < EPS);
        assert!((layout.key_gap - KEY_GAP).abs() < EPS);
    }

    #[test]
    fn layout_clamps_panel_height_between_240_and_380() {
        let rows = default_qwerty_rows();

        // 1080p@100%: 1080 * 0.42 = 453.6 => clamped to 380.
        let tall = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let tall_layout = compute_osk_layout(tall, false, true, &rows);
        assert_layout_invariants(tall, &tall_layout);
        assert!((tall_layout.panel.height() - OSK_MAX_HEIGHT).abs() < EPS);

        // 800x500: 500 * 0.42 = 210 => clamped up to 240.
        let short = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 500.0));
        let short_layout = compute_osk_layout(short, false, false, &rows);
        assert_layout_invariants(short, &short_layout);
        assert!((short_layout.panel.height() - OSK_MIN_HEIGHT).abs() < EPS);
    }

    #[test]
    fn layout_top_vs_bottom_docking() {
        let vp = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let rows = default_qwerty_rows();

        let bottom = compute_osk_layout(vp, false, true, &rows);
        let top = compute_osk_layout(vp, true, true, &rows);

        assert_layout_invariants(vp, &bottom);
        assert_layout_invariants(vp, &top);

        assert!((top.panel.top() - vp.top()).abs() < EPS);
        assert!((bottom.panel.bottom() - vp.bottom()).abs() < EPS);
        assert!((top.panel.height() - bottom.panel.height()).abs() < EPS);
        assert!(top.dock_top);
        assert!(!bottom.dock_top);

        // Candidate bar stays at top of panel and footer at bottom of panel in both modes.
        assert!((top.candidate_bar.unwrap().top() - top.panel.top()).abs() < EPS);
        assert!((top.footer.bottom() - top.panel.bottom()).abs() < EPS);
        assert!((bottom.candidate_bar.unwrap().top() - bottom.panel.top()).abs() < EPS);
        assert!((bottom.footer.bottom() - bottom.panel.bottom()).abs() < EPS);
    }

    #[test]
    fn layout_candidate_bar_toggle_adjusts_grid_height() {
        let vp = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let rows = default_qwerty_rows();

        let with_cand = compute_osk_layout(vp, false, true, &rows);
        let without_cand = compute_osk_layout(vp, false, false, &rows);

        assert!(with_cand.candidate_bar.is_some());
        assert!(without_cand.candidate_bar.is_none());
        assert!(with_cand.panel.height() >= without_cand.panel.height());
        // Both modes keep every keycap >= 44px on 1280x720.
        for row in with_cand.key_rects.iter().chain(without_cand.key_rects.iter()) {
            for key in row {
                assert!(key.height() >= MIN_KEYCAP_HEIGHT - EPS);
            }
        }
        // On tall viewports where panel height is fixed at OSK_MAX_HEIGHT, toggling candidates
        // directly shifts grid_area height by CANDIDATE_BAR_HEIGHT.
        let tall = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let tall_with = compute_osk_layout(tall, false, true, &rows);
        let tall_without = compute_osk_layout(tall, false, false, &rows);
        assert!((tall_with.panel.height() - tall_without.panel.height()).abs() < EPS);
        assert!(
            ((tall_without.grid_area.height() - tall_with.grid_area.height()) - CANDIDATE_BAR_HEIGHT)
                .abs()
                < EPS
        );
    }

    #[test]
    fn layout_proportional_key_weights_sum_cleanly_within_row_width() {
        let vp = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let rows = default_qwerty_rows();
        let layout = compute_osk_layout(vp, false, true, &rows);
        assert_layout_invariants(vp, &layout);

        for (ri, (cells, rects)) in rows.iter().zip(layout.key_rects.iter()).enumerate() {
            assert_eq!(cells.len(), rects.len());
            assert!((rects.first().unwrap().left() - layout.grid_area.left()).abs() < EPS);
            assert!((rects.last().unwrap().right() - layout.grid_area.right()).abs() < EPS);

            let sum_key_w: f32 = rects.iter().map(|r| r.width()).sum();
            let sum_gaps = KEY_GAP * (rects.len().saturating_sub(1) as f32);
            assert!(
                ((sum_key_w + sum_gaps) - layout.grid_area.width()).abs() < EPS,
                "row {ri} width mismatch: keys={sum_key_w} gaps={sum_gaps} grid={}",
                layout.grid_area.width()
            );

            // Check exact inter-key 5px gap.
            for pair in rects.windows(2) {
                let gap = pair[1].left() - pair[0].right();
                assert!((gap - KEY_GAP).abs() < EPS, "row {ri} gap was {gap}");
            }
        }

        // Verify proportional ratios:
        // Row 0: Char (1.0) vs Backspace (1.6)
        let char_w0 = layout.key_rects[0][0].width();
        let bs_w = layout.key_rects[0].last().unwrap().width();
        assert!(((bs_w / char_w0) - 1.6).abs() < 0.01);

        // Row 2: Char (1.0) vs Enter (1.8)
        let char_w2 = layout.key_rects[2][0].width();
        let enter_w = layout.key_rects[2].last().unwrap().width();
        assert!(((enter_w / char_w2) - 1.8).abs() < 0.01);

        // Row 4: Arrow (1.0) vs Space (5.0)
        let space_w = layout.key_rects[4][2].width();
        let arrow_w = layout.key_rects[4][3].width();
        assert!(((space_w / arrow_w) - 5.0).abs() < 0.01);
    }

    #[test]
    fn layout_tiny_and_degenerate_viewports_never_overlap_or_go_negative() {
        let rows = default_qwerty_rows();
        let viewports = [
            Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 180.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 90.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(80.0, 40.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(0.0, 0.0)),
            // Inverted viewport rect (min > max)
            Rect::from_min_max(pos2(200.0, 150.0), pos2(100.0, 50.0)),
        ];

        for vp in viewports {
            for dock_top in [false, true] {
                for has_candidates in [false, true] {
                    let layout = compute_osk_layout(vp, dock_top, has_candidates, &rows);
                    assert_layout_invariants(vp, &layout);
                }
            }
        }
    }

    #[test]
    fn layout_handles_empty_rows_invalid_weights_and_nonzero_origin() {
        let vp = Rect::from_min_size(pos2(120.0, 60.0), vec2(1000.0, 600.0));

        let empty_layout = compute_osk_layout(vp, false, true, &[]);
        assert_layout_invariants(vp, &empty_layout);
        assert!(empty_layout.key_rects.is_empty());
        assert!((empty_layout.panel.left() - 120.0).abs() < EPS);
        assert!((empty_layout.panel.right() - 1120.0).abs() < EPS);

        let weird_rows = vec![
            vec![],
            vec![
                OskKeyCell::new("a", 0.0, OskKeyVisualKind::Char),
                OskKeyCell::new("b", -3.0, OskKeyVisualKind::Char),
                OskKeyCell::new("c", f32::NAN, OskKeyVisualKind::Char),
                OskKeyCell::new("d", f32::INFINITY, OskKeyVisualKind::Char),
            ],
        ];
        let weird_layout = compute_osk_layout(vp, true, false, &weird_rows);
        assert_layout_invariants(vp, &weird_layout);
        assert!(weird_layout.key_rects[0].is_empty());
        assert_eq!(weird_layout.key_rects[1].len(), 4);
        // All 4 invalid weights fallback to 1.0, so widths should be equal.
        let w0 = weird_layout.key_rects[1][0].width();
        for r in &weird_layout.key_rects[1] {
            assert!((r.width() - w0).abs() < EPS);
        }
    }

    #[test]
    fn paint_helpers_render_cleanly_in_headless_egui_context() {
        let ctx = egui::Context::default();
        let vp = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let rows = default_qwerty_rows();
        let layout = compute_osk_layout(vp, false, true, &rows);
        let spec = OskCandidateStripSpec {
            preedit: "nihao".to_string(),
            candidates: vec!["你好".into(), "拟好".into(), "泥蒿".into(), "逆好".into()],
            selected_idx: 0,
            page_label: "LB 1/3 RB".to_string(),
            mode_hint: "拼".to_string(),
        };

        let mut pill_rects = Vec::new();
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(vp),
                ..Default::default()
            },
            |ui| {
                let painter = ui.painter();
                paint_osk_backdrop(painter, &layout);
                if let Some(cand_rect) = layout.candidate_bar {
                    pill_rects = paint_osk_candidate_strip(painter, cand_rect, &spec);
                }
                for (ri, (cells, rects)) in rows.iter().zip(layout.key_rects.iter()).enumerate() {
                    for (ci, (cell, rect)) in cells.iter().zip(rects.iter()).enumerate() {
                        let focused = ri == 1 && ci == 0;
                        let active = ri == 3 && ci == 0;
                        let pressed = ri == 2 && ci == cells.len() - 1;
                        paint_osk_keycap(painter, *rect, cell, focused, active, pressed);
                    }
                }
                paint_osk_footer_hints(painter, layout.footer, DEFAULT_OSK_FOOTER_HINTS);
            },
        );
        output.textures_delta.clear();

        assert!(!output.shapes.is_empty());
        assert_eq!(pill_rects.len(), spec.candidates.len());
        let cand_rect = layout.candidate_bar.unwrap();
        for (idx, pill) in pill_rects.iter().enumerate() {
            assert_non_negative(*pill, &format!("pill[{idx}]"));
            assert_contained(*pill, cand_rect, &format!("pill[{idx}]"));
            if idx > 0 {
                assert_no_overlap(pill_rects[idx - 1], *pill, "candidate pills");
            }
        }
    }

    #[test]
    fn osk_layout_resilient_to_nan_and_infinite_viewports() {
        let rows = default_qwerty_rows();
        let bad_vp = Rect::from_min_max(pos2(f32::NAN, f32::INFINITY), pos2(f32::NEG_INFINITY, f32::NAN));
        let layout = compute_osk_layout(bad_vp, false, true, &rows);
        assert_non_negative(layout.panel, "nan panel");
        assert_non_negative(layout.grid_area, "nan grid");
        assert_non_negative(layout.footer, "nan footer");
        if let Some(cand) = layout.candidate_bar {
            assert_non_negative(cand, "nan candidate_bar");
        }
        for (ri, row) in layout.key_rects.iter().enumerate() {
            for (ci, key) in row.iter().enumerate() {
                assert_non_negative(*key, &format!("nan key[{ri}][{ci}]"));
            }
        }
    }
}
