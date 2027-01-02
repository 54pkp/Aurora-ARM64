//! SteamOS / Steam Deck Game Mode visual skin tokens and painting helpers for
//! the On-Screen Keyboard (OSK):
//! - Resolved [`OskSkinColors`] presets (aligned 1:1 with `virtualkeyboard.css`).
//! - [`paint_osk_overlay_backdrop`] for the top transition scrim and shell surface.
//! - [`compute_extended_keys_popup_layout`] & [`paint_extended_keys_popup`] for
//!   long-press accented-character popups.

use super::osk_prefs::OskThemePreset;
use super::paint;
use super::steam_skin::{SpOskPalette, SpPalette};
use egui::epaint::Shadow;
use egui::{Align2, Color32, CornerRadius, FontId, Painter, Rect, Stroke, StrokeKind, pos2, vec2};
use ui::widgets as w;

// ---------------------------------------------------------------------------
// Exact SteamOS / Odin 3 `virtualkeyboard.css` OSK palette (via SpOskPalette)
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
pub const KEY_ONESHOT_SHIFT: Color32 = SpOskPalette::ONESHOT_KEY;
/// Primary keycap label ink on dark surfaces (`#ffffff`).
pub const KEY_TEXT: Color32 = SpOskPalette::KEY_INK;
/// Secondary keycap legend / muted hint ink (`#8b929a`).
pub const KEY_SECONDARY_TEXT: Color32 = SpPalette::GREYNEUTRAL_11;
/// Subtle panel & divider hairline stroke (`#3d4450`).
pub const BORDER_SUBTLE: Color32 = SpPalette::GREYNEUTRAL_8;

/// Resolved OSK color set for any [`OskThemePreset`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OskSkinColors {
    pub shell_bg: Color32,
    pub key_idle: Color32,
    pub key_modifier: Color32,
    pub key_focused: Color32,
    pub key_focus_text: Color32,
    pub key_accent: Color32,
    pub(super) touched_cap_override: Option<(Color32, Color32)>,
    pub key_oneshot_shift: Color32,
    pub(super) oneshot_shift_ink: Option<Color32>,
    pub(super) shift_label_ink: Option<(Color32, Color32)>,
    pub(super) reference_action_label: bool,
    pub key_text: Color32,
    pub key_secondary_text: Color32,
    pub border_subtle: Color32,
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
                touched_cap_override: Some((SpOskPalette::TOUCHED_KEY, SpOskPalette::TOUCHED_KEY_INK)),
                key_oneshot_shift: KEY_ONESHOT_SHIFT,
                oneshot_shift_ink: Some(SpOskPalette::ONESHOT_KEY_INK),
                shift_label_ink: Some((SpOskPalette::SHIFT_LABEL_INK, SpOskPalette::FOCUSED_SHIFT_LABEL_INK)),
                reference_action_label: true,
                key_text: KEY_TEXT,
                key_secondary_text: KEY_SECONDARY_TEXT,
                border_subtle: BORDER_SUBTLE,
            },
            OskThemePreset::NightShift => Self {
                shell_bg: Color32::from_rgb(0x24, 0x1f, 0x1b),
                key_idle: Color32::from_rgb(0x16, 0x13, 0x10),
                key_modifier: Color32::from_rgb(0x0d, 0x0b, 0x09),
                key_focused: Color32::from_rgb(0xff, 0xf5, 0xe6),
                key_focus_text: Color32::from_rgb(0x14, 0x10, 0x0c),
                key_accent: Color32::from_rgb(0xe8, 0x9b, 0x3c),
                touched_cap_override: None,
                oneshot_shift_ink: None,
                shift_label_ink: None,
                key_oneshot_shift: Color32::from_rgba_unmultiplied_const(96, 62, 24, 140),
                reference_action_label: false,
                key_text: Color32::from_rgb(0xf7, 0xed, 0xe0),
                key_secondary_text: Color32::from_rgb(0xb5, 0xa5, 0x92),
                border_subtle: Color32::from_rgb(0x4a, 0x3e, 0x33),
            },
            OskThemePreset::HighContrast => Self {
                shell_bg: Color32::BLACK,
                key_idle: Color32::BLACK,
                key_modifier: Color32::from_rgb(0x0a, 0x0a, 0x0a),
                key_focused: Color32::WHITE,
                key_focus_text: Color32::BLACK,
                key_accent: Color32::from_rgb(0x38, 0xb6, 0xff),
                touched_cap_override: None,
                oneshot_shift_ink: None,
                shift_label_ink: None,
                key_oneshot_shift: Color32::from_rgba_unmultiplied_const(0, 128, 128, 192),
                reference_action_label: false,
                key_text: Color32::WHITE,
                key_secondary_text: Color32::from_rgb(0xe0, 0xe0, 0xe0),
                border_subtle: Color32::WHITE,
            },
            OskThemePreset::OdinDark => Self {
                shell_bg: Color32::from_rgb(0x14, 0x17, 0x1d),
                key_idle: Color32::from_rgb(0x09, 0x0c, 0x11),
                key_modifier: Color32::BLACK,
                key_focused: Color32::WHITE,
                key_focus_text: Color32::from_rgb(0x09, 0x0c, 0x11),
                key_accent: KEY_ACCENT,
                touched_cap_override: None,
                oneshot_shift_ink: None,
                shift_label_ink: None,
                key_oneshot_shift: Color32::from_rgba_unmultiplied_const(10, 70, 73, 132),
                reference_action_label: false,
                key_text: Color32::WHITE,
                key_secondary_text: SpPalette::GREYNEUTRAL_11,
                border_subtle: Color32::from_rgb(0x2b, 0x31, 0x3d),
            },
        }
    }

    /// The reference preset has dedicated touch tokens. Other presets retain
    /// their existing accented touch feedback and contrasting ink.
    pub(super) fn touched_cap(&self) -> (Color32, Color32) {
        self.touched_cap_override
            .unwrap_or((self.key_accent, SpOskPalette::DARK_TEXT))
    }
}

#[inline]
fn rect_is_finite(r: Rect) -> bool {
    r.min.x.is_finite() && r.min.y.is_finite() && r.max.x.is_finite() && r.max.y.is_finite()
}

/// Compute `(fade_rect, edge_rect)` for the SteamOS OSK overlay backdrop scrim and border.
///
/// - Bottom-docked (`dock_top == false`): fade scrim sits above `panel.top()`, border along `panel.top()`.
/// - Top-docked (`dock_top == true`): fade scrim sits below `panel.bottom()`, border along `panel.bottom()`.
pub fn osk_backdrop_rects(screen: Rect, panel: Rect, scale: f32, dock_top: bool) -> (Rect, Rect) {
    if !rect_is_finite(screen) || !rect_is_finite(panel) { return (Rect::NOTHING, Rect::NOTHING); }
    let panel = panel.intersect(screen);
    if !panel.is_positive() { return (Rect::NOTHING, Rect::NOTHING); }
    let safe_scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let fade_h = 28.0 * safe_scale;
    let edge_h = (2.0 * safe_scale).max(1.5).min(panel.height().max(0.0));
    if dock_top {
        let fade = Rect::from_min_max(
            pos2(screen.left(), panel.bottom()),
            pos2(screen.right(), (panel.bottom() + fade_h).min(screen.bottom())),
        );
        let edge = Rect::from_min_size(
            pos2(panel.left(), (panel.bottom() - edge_h).max(panel.top())),
            vec2(panel.width(), edge_h),
        );
        (fade, edge)
    } else {
        let fade = Rect::from_min_max(
            pos2(screen.left(), (panel.top() - fade_h).max(screen.top())),
            pos2(screen.right(), panel.top()),
        );
        let edge = Rect::from_min_size(panel.min, vec2(panel.width(), edge_h));
        (fade, edge)
    }
}

/// Paint the SteamOS OSK overlay backdrop and transition scrim for `panel`.
///
/// Honors `dock_top`: when top-docked, paints the fade scrim below `panel.bottom()`
/// and the accent border along `panel.bottom()`.
pub fn paint_osk_overlay_backdrop(
    painter: &Painter,
    screen: Rect,
    panel: Rect,
    scale: f32,
    colors: &OskSkinColors,
    dock_top: bool,
) {
    if !rect_is_finite(screen) || !rect_is_finite(panel) { return; }
    // A partial repaint must not manufacture a second dock edge on the clip boundary.
    // Compute geometry in layout coordinates, then clip the finished primitives.
    let panel = panel.intersect(screen);
    let clip = screen.intersect(painter.clip_rect());
    if !panel.is_positive() || !clip.is_positive() { return; }
    let painter = painter.with_clip_rect(clip);
    let (fade, edge) = osk_backdrop_rects(screen, panel, scale, dock_top);
    let scrim_rgb = colors.key_idle;
    let transparent = Color32::from_rgba_unmultiplied(scrim_rgb.r(), scrim_rgb.g(), scrim_rgb.b(), 0);
    let opaque = Color32::from_rgba_unmultiplied(scrim_rgb.r(), scrim_rgb.g(), scrim_rgb.b(), 170);
    if fade.intersect(clip).is_positive() {
        let (top_col, bottom_col) = if dock_top {
            (opaque, transparent)
        } else {
            (transparent, opaque)
        };
        w::gradient(&painter, fade, top_col, bottom_col, false);
    }
    if !panel.intersect(clip).is_positive() { return; }
    painter.rect_filled(panel, CornerRadius::ZERO, colors.shell_bg);
    let edge_col = if dock_top { colors.key_accent } else { colors.border_subtle };
    if edge.intersect(clip).is_positive() {
        painter.rect_filled(edge, CornerRadius::ZERO, edge_col);
    }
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
    if count == 0 || !rect_is_finite(screen) || !rect_is_finite(anchor)
        || !screen.is_positive() || !screen.intersects(anchor) {
        return (Rect::NOTHING, Vec::new());
    }
    let safe_scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let pad = (6.0 * safe_scale).clamp(4.0, 10.0);
    let gap = (4.0 * safe_scale).clamp(3.0, 7.0);
    let pill_w = (44.0 * safe_scale).clamp(38.0, 56.0);
    let pill_h = (44.0 * safe_scale).clamp(40.0, 54.0);
    let hint_h = if has_hint { (16.0 * safe_scale).clamp(13.0, 20.0) } else { 0.0 };

    let total_pills_w = count as f32 * pill_w + count.saturating_sub(1) as f32 * gap;
    let max_popup_w = (screen.width() - 16.0).max(0.0);
    let popup_w = (total_pills_w + pad * 2.0).min(max_popup_w);
    let effective_pill_w = (popup_w - pad * 2.0 - count.saturating_sub(1) as f32 * gap) / count as f32;
    // On a very narrow host don't expose invisible hit targets beyond the panel.
    if effective_pill_w < 20.0 { return (Rect::NOTHING, Vec::new()); }
    let popup_h = pad * 2.0 + pill_h + hint_h;
    if popup_h + 8.0 > screen.height() { return (Rect::NOTHING, Vec::new()); }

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bigpicture::steam_skin::wcag_contrast_ratio;

    #[test]
    fn osk_presets_align_with_virtualkeyboard_css_and_wcag_contrast() {
        let default_colors = OskSkinColors::default();
        assert_eq!(default_colors, OskSkinColors::for_preset(OskThemePreset::SteamDeckDefault));
        assert_eq!(default_colors.shell_bg, SpOskPalette::SHELL);
        assert_eq!(default_colors.key_idle, SpOskPalette::NORMAL_KEY);
        assert_eq!(default_colors.key_modifier, SpOskPalette::MODIFIER_KEY);
        assert_eq!(default_colors.key_oneshot_shift, SpOskPalette::ONESHOT_KEY);
        assert_eq!(default_colors.key_focused, SpOskPalette::FOCUSED_KEY);
        assert_eq!(default_colors.key_focus_text, SpOskPalette::FOCUSED_KEY_INK);
        assert_eq!(default_colors.key_accent, SpOskPalette::ACTIVE_TOGGLE);

        for preset in [
            OskThemePreset::SteamDeckDefault,
            OskThemePreset::NightShift,
            OskThemePreset::HighContrast,
            OskThemePreset::OdinDark,
        ] {
            let c = OskSkinColors::for_preset(preset);
            assert!(wcag_contrast_ratio(c.key_text, c.key_idle) >= 7.0);
            assert!(wcag_contrast_ratio(c.key_focus_text, c.key_focused) >= 12.0);
        }
    }

    #[test]
    fn extended_keys_popup_layout_and_painters_handle_edges_and_nan() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let anchor = Rect::from_min_size(pos2(400.0, 520.0), vec2(60.0, 48.0));
        let variants = ['á', 'à', 'â', 'ä', 'ã'];

        let (popup, pills) = compute_extended_keys_popup_layout(screen, anchor, variants.len(), 1.0, true);
        assert!(screen.contains_rect(popup));
        assert!(popup.bottom() <= anchor.top());
        assert_eq!(pills.len(), variants.len());
        for pair in pills.windows(2) {
            assert!(pair[0].right() < pair[1].left());
        }

        // Anchor near top flips popup below anchor.
        let top_anchor = Rect::from_min_size(pos2(20.0, 10.0), vec2(60.0, 48.0));
        let (below_popup, _) = compute_extended_keys_popup_layout(screen, top_anchor, 3, 1.0, false);
        assert!(below_popup.top() >= top_anchor.bottom());

        // Degenerate / empty / NaN inputs return empty safely.
        let (empty_rect, empty_pills) = compute_extended_keys_popup_layout(screen, anchor, 0, f32::NAN, false);
        assert_eq!(empty_rect, Rect::NOTHING);
        assert!(empty_pills.is_empty());

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let colors = OskSkinColors::default();
        let panel = Rect::from_min_size(pos2(0.0, 460.0), vec2(1280.0, 340.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter();
            paint_osk_overlay_backdrop(p, screen, panel, 1.0, &colors, false);
            let (painted_popup, painted_pills) =
                paint_extended_keys_popup(p, screen, anchor, &variants, 1, 1.0, &colors, "Hold A");
            assert_eq!(painted_popup, popup);
            assert_eq!(painted_pills.len(), variants.len());
        });
        textures.finish(&mut out);
        assert!(!out.shapes.is_empty());
    }

    #[test]
    fn w27_partial_steam_repaint_does_not_reanchor_edge_or_change_fallback_popup() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let colors = OskSkinColors::default();
        for top in [false, true] {
            let panel = Rect::from_min_size(pos2(0.0, if top { 0.0 } else { 380.0 }), vec2(1280.0, 340.0));
            let clip = panel.shrink(24.0);
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_osk_overlay_backdrop(&ui.painter().with_clip_rect(clip), screen, panel, 1.5, &colors, top);
            });
            textures.finish(&mut out);
            assert!(out.shapes.iter().any(|c| matches!(&c.shape,
                egui::Shape::Rect(r) if r.rect == panel && r.fill == colors.shell_bg) && c.clip_rect == clip));
            let ink = if top { colors.key_accent } else { colors.border_subtle };
            assert!(!out.shapes.iter().any(|c| matches!(&c.shape, egui::Shape::Rect(r) if r.fill == ink)));
        }
        // Aurora's separate extended-key painter retains its stock metrics.
        let anchor = Rect::from_min_size(pos2(300.0, 400.0), vec2(54.0, 44.0));
        let (popup, keys) = compute_extended_keys_popup_layout(screen, anchor, 3, 1.0, true);
        assert_eq!(popup.size(), vec2(152.0, 72.0));
        assert_eq!(keys[0].size(), vec2(44.0, 44.0));
    }

    #[test]
    fn osk_top_dock_scrim_and_accent_border_anchor_to_panel_bottom() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let top_panel = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 340.0));
        let (fade_top_dock, edge_top_dock) = osk_backdrop_rects(screen, top_panel, 1.0, true);
        assert!((fade_top_dock.top() - top_panel.bottom()).abs() < 1e-4);
        assert!(fade_top_dock.bottom() > top_panel.bottom());
        assert!(fade_top_dock.bottom() <= screen.bottom());
        assert!((edge_top_dock.bottom() - top_panel.bottom()).abs() < 1e-4);

        let bottom_panel = Rect::from_min_size(pos2(0.0, 380.0), vec2(1280.0, 340.0));
        let (fade_bot_dock, edge_bot_dock) = osk_backdrop_rects(screen, bottom_panel, 1.0, false);
        assert!((fade_bot_dock.bottom() - bottom_panel.top()).abs() < 1e-4);
        assert!(fade_bot_dock.top() < bottom_panel.top());
        assert!((edge_bot_dock.top() - bottom_panel.top()).abs() < 1e-4);

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let colors = OskSkinColors::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_osk_overlay_backdrop(ui.painter(), screen, top_panel, 1.0, &colors, true);
        });
        textures.finish(&mut out);
        let has_accent_edge = out.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Rect(r) => r.rect == edge_top_dock && r.fill == colors.key_accent,
            _ => false,
        });
        assert!(has_accent_edge, "top-docked OSK must paint accent border along panel.bottom()");
    }

    #[test]
    fn m57e_popup_selection_return_repaints_only_live_caps_and_hint() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(840.0, 540.0));
        let colors = OskSkinColors::default();
        // The fallback accent painter consumes a current selection, never
        // owner identity. Exercise its true output before/after a retired
        // popup and a replacement (different cap count, anchor and alphabet).
        // Editor ownership, Symbols/Pinyin and B routing live in osk.rs.
        for scale in [1.0, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let old_anchor = Rect::from_min_size(pos2(280.0, 350.0), vec2(60.0, 48.0));
            let new_anchor = Rect::from_min_size(pos2(570.0, 30.0), vec2(60.0, 48.0));
            let old = ['á', 'à', 'â', 'ä', 'ã'];
            let new = ['é', 'è', 'ê'];
            let mut old_caps = Vec::new();
            for (frame, (anchor, variants, selected, hint)) in [
                (old_anchor, old.as_slice(), 4usize, "Hold A"),
                (old_anchor, old.as_slice(), 1usize, "Hold A"),
                (old_anchor, &[][..], 0usize, ""),
                (new_anchor, new.as_slice(), 0usize, "Choose"),
            ].into_iter().enumerate() {
                let mut geometry = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    geometry = Some(paint_extended_keys_popup(
                        ui.painter(), screen, anchor, variants, selected, scale, &colors, hint));
                });
                textures.finish(&mut out);
                let (popup, caps) = geometry.expect("real painter returns hit geometry");
                let fills: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                    egui::Shape::Rect(r) if r.fill == colors.key_focused => Some(r.rect),
                    _ => None,
                }).collect();
                let labels: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some((t.galley.text(), t.pos)),
                    _ => None,
                }).collect();
                if variants.is_empty() {
                    assert_eq!(popup, Rect::NOTHING);
                    assert!(caps.is_empty() && fills.is_empty() && labels.is_empty());
                    continue;
                }
                assert_eq!(caps.len(), variants.len());
                assert!(screen.contains_rect(popup));
                assert_eq!(fills, [caps[selected]], "focus ink and returned live hit cap must agree");
                for (idx, rect) in caps.iter().enumerate() {
                    assert!(popup.contains_rect(*rect));
                    assert_eq!(caps.iter().position(|r| r.contains(rect.center())), Some(idx));
                    assert!(labels.iter().any(|(text, pos)| *text == variants[idx].to_string()
                        && rect.contains(*pos)), "current cap label must be painted in its hit face");
                }
                assert!(labels.iter().any(|(text, _)| *text == hint));
                if frame == 0 { old_caps = caps.clone(); }
                if frame == 1 { assert_eq!(caps, old_caps, "selection alone must not move hit caps"); }
                if frame == 3 {
                    assert!(caps.iter().all(|r| !r.contains(old_caps[4].center())));
                    assert!(!labels.iter().any(|(text, _)| *text == "Hold A" || *text == "ã"));
                }
            }
        }
    }
}
