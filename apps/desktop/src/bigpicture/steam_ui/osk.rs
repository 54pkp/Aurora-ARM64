//! M5 OSK visual primitives. The existing host owns geometry, IDs, Focus,
//! releases, extended keys, IME, KeyOp dispatch and draft semantics.

use egui::{Align2, Color32, Painter, Rect, Stroke, StrokeKind, pos2, vec2};
use i18n::t;
use ui::widgets as w;

use super::super::paint::{self, GlyphFamily};
use super::super::steam_skin::SpOskPalette;
use super::super::steam_skin_osk::OskSkinColors;
use super::glyphs::{GlyphStyle, SteamGlyph, paint_glyph};
use super::primitives::{rect_is_finite, sanitize_scale};

#[path = "osk_wash_paint.rs"]
pub(crate) mod wash;
#[path = "osk_extra_paint.rs"]
mod extra_paint;
#[allow(unused_imports)]
pub(crate) use extra_paint::{
    CANDIDATE_BANNER_YELLOW, CANDIDATE_BAR_HEIGHT_CSS, CandidateBarFocus, CandidateBarLayout,
    CandidateBarStatus,
    EMOJI_CATEGORY_BAR_HEIGHT_CSS, EMOJI_CATEGORY_COUNT, EMOJI_PANEL_HEIGHT_CSS,
    EMOJI_TAB_ACTIVE_BG, EMOJI_TAB_IDLE_BG, EMOJI_TAB_SEPARATOR_BG, EmojiPanelLayout,
    STEAM_EMOJI_KEYS, STEAM_OSK_SHIFT_LABEL_ALPHA, STEAM_SYMBOL_KEYS,
    SteamOskActionPlacement, SteamOskCapStyle, SteamOskShiftVisual, SteamOskUtilityIcon,
    layout_candidate_bar, layout_candidate_bar_measured, layout_emoji_panel, paint_candidate_bar, paint_emoji_panel_chrome,
    layout_emoji_tint_popup, paint_emoji_tint_popup,
    paint_steam_osk_utility_icon, steam_osk_badge_rect, steam_osk_label_anchor,
    steam_osk_shift_style,
};
#[allow(unused_imports)]
pub(crate) use wash::{
    OSK_CANDIDATE_BAR_HEIGHT_CSS, OSK_EMOJI_PANEL_HEIGHT_CSS, OSK_INNER_ROW_WIDTH_CSS,
    OSK_KEY_GAP_CSS, OSK_KEY_HEIGHT_CSS, OSK_KEY_RADIUS_CSS, OSK_PANEL_WIDTH_CSS,
    OSK_REFERENCE_DPR, OSK_ROW_PITCH_CSS, OSK_SHELL_BG, OSK_STANDARD_HEIGHT_CSS,
    OSK_WITH_CANDIDATE_HEIGHT_CSS, SteamOskPanelLayout, SteamOskPanelMode,
    layout_steam_osk_panel, paint_steam_osk_shell, steam_osk_single_css_scale,
};

#[derive(Clone, Copy)]
pub(crate) enum SteamOskKeyKind {
    Character,
    ExtraCharacter(Option<&'static str>),
    Modifier,
    OneShotShift,
    ToggleOn,
    UtilityIcon(SteamOskUtilityIcon),
}

pub(crate) struct SteamOskHostKey<'a> {
    pub label: &'a str,
    pub secondary_label: Option<&'a str>,
    pub badge: Option<SteamGlyph>,
    pub kind: SteamOskKeyKind,
    /// Actual IME paint face is smaller than its registered input cell.
    pub compact_ime_face: bool,
}

fn remap_face(glyph: SteamGlyph, family: GlyphFamily, swapped_ab: bool) -> SteamGlyph {
    // The Nintendo glyph backend already exchanges face A/B by convention.
    // Honor the actual host switch exactly once without relabeling X/Y.
    if swapped_ab == matches!(family, GlyphFamily::Nintendo) {
        return glyph;
    }
    match glyph {
        SteamGlyph::FaceConfirm => SteamGlyph::FaceBack,
        SteamGlyph::FaceBack => SteamGlyph::FaceConfirm,
        other => other,
    }
}

// A compact face (not its touch target) may not have room to stack two
// legends. Reserve a leading cell for its shortcut without moving focus.
fn inline_legend_gutter(width: f32, height: f32, scale: f32, has_legend: bool) -> f32 {
    if has_legend && height < 36.0 * scale {
        (16.0 * scale).min(width * 0.3)
    } else {
        0.0
    }
}

/// CSS animation-timing-function: ease (solve the x curve before sampling y).
fn osk_css_ease(progress: f32) -> f32 {
    if progress <= 0.0 || progress >= 1.0 {
        return progress.clamp(0.0, 1.0);
    }
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    for _ in 0..16 {
        let u = (lo + hi) * 0.5;
        let v = 1.0 - u;
        let x = 0.75 * v * v * u + 0.75 * v * u * u + u * u * u;
        if x < progress { lo = u; } else { hi = u; }
    }
    let u = (lo + hi) * 0.5;
    let v = 1.0 - u;
    0.3 * v * v * u + 3.0 * v * u * u + u * u * u
}

pub(crate) const OSK_MOTION_SECS: f64 = 0.30;
const OSK_ANIMATION_FRAME_SECS: f64 = 1.0 / 30.0;

/// Bound the next frame to the stop time; never request one after the clip ends.
pub(crate) fn osk_motion_tick(elapsed: f64) -> Option<std::time::Duration> {
    (0.0..OSK_MOTION_SECS).contains(&elapsed).then(|| {
        std::time::Duration::from_secs_f64(
            (OSK_MOTION_SECS - elapsed).min(OSK_ANIMATION_FRAME_SECS),
        )
    })
}

/// MT-28: 40→240 CSS px at the dock edge, fully opaque at the 75% keyframe.
/// Easing is evaluated separately over each property's keyframe interval.
pub(crate) fn dock_appearance(elapsed: f64, instant: bool) -> (f32, f32) {
    if instant || !elapsed.is_finite() {
        return (1.0, 1.0);
    }
    let t = (elapsed / OSK_MOTION_SECS).clamp(0.0, 1.0) as f32;
    (osk_css_ease(t), osk_css_ease((t / 0.75).min(1.0)))
}

fn key_shine_sample(elapsed: f64) -> Option<(f32, u8)> {
    if !(0.0..OSK_MOTION_SECS).contains(&elapsed) {
        return None;
    }
    let eased = osk_css_ease((elapsed / OSK_MOTION_SECS) as f32);
    let alpha = (204.0 * (1.0 - eased)).round() as u8;
    (alpha > 0).then_some((1.0 + 0.5 * eased, alpha))
}

/// MT-29: DefaultTheme's bounded white pseudo-element over the active cap.
/// Paint only; the expanded ink never becomes part of the hit rectangle.
pub(crate) fn paint_key_shine(p: &Painter, cap: Rect, elapsed: f64, scale: f32) -> bool {
    if !rect_is_finite(cap) || !cap.intersect(p.clip_rect()).is_positive() {
        return false;
    }
    let Some((growth, alpha)) = key_shine_sample(elapsed) else { return false; };
    let expanded = Rect::from_center_size(cap.center(), cap.size() * growth);
    p.rect_filled(
        expanded,
        paint::radius(6.0 * sanitize_scale(scale)),
        Color32::from_white_alpha(alpha),
    );
    true
}

fn cap_colors(
    kind: SteamOskKeyKind, focused: bool, touched: bool, colors: &OskSkinColors,
) -> (Color32, Color32, Color32, GlyphStyle) {
    // The host supplies Some(name) only for the Emoji grid, not the
    // Symbols grid. virtualkeyboard.css gives KeyboardEmojiKey its own
    // transparent idle surface, gray focus, and later touched override.
    // Keep other presets, caps and the shared glyph/fallback path intact.
    if colors.reference_action_label && matches!(kind, SteamOskKeyKind::ExtraCharacter(Some(_))) {
        let (fill, ink) = if touched {
            colors.touched_cap()
        } else if focused {
            (Color32::from_rgb(0x8b, 0x92, 0x9a), colors.key_focus_text)
        } else {
            (Color32::TRANSPARENT, colors.key_text)
        };
        return (fill, ink, ink, GlyphStyle::TabFlank);
    }
    if focused {
        return (colors.key_focused, colors.key_focus_text, colors.key_focus_text, GlyphStyle::TabFlank);
    }
    if touched {
        let (fill, ink) = colors.touched_cap();
        return (fill, ink, ink, GlyphStyle::TabFlank);
    }
    let (fill, ink, secondary) = match kind {
        SteamOskKeyKind::Character | SteamOskKeyKind::ExtraCharacter(_) => (colors.key_idle, colors.key_text, colors.key_secondary_text),
        SteamOskKeyKind::Modifier | SteamOskKeyKind::UtilityIcon(_) => (colors.key_modifier, colors.key_text, colors.key_secondary_text),
        SteamOskKeyKind::OneShotShift => (
            if colors.reference_action_label {
                SpOskPalette::SHELL
            } else {
                colors.key_oneshot_shift
            },
            colors.oneshot_shift_ink.unwrap_or(colors.key_text),
            colors.key_secondary_text,
        ),
        SteamOskKeyKind::ToggleOn => (colors.key_accent, SpOskPalette::DARK_TEXT, SpOskPalette::DARK_TEXT),
    };
    (fill, ink, secondary, GlyphStyle::TabFlank)
}

fn cap_legend_ink(
    shifted_symbol: bool, focused: bool, touched: bool,
    colors: &OskSkinColors, fallback: Color32,
) -> Color32 {
    match colors.shift_label_ink {
        Some((_, focused_ink)) if shifted_symbol && focused => focused_ink,
        Some((idle_ink, _)) if shifted_symbol && !touched => {
            if colors.reference_action_label {
                Color32::from_rgba_unmultiplied(
                    idle_ink.r(),
                    idle_ink.g(),
                    idle_ink.b(),
                    STEAM_OSK_SHIFT_LABEL_ALPHA,
                )
            } else {
                idle_ink
            }
        }
        _ => fallback,
    }
}

fn cap_primary_style(kind: SteamOskKeyKind, single: bool, default_skin: bool, s: f32) -> (f32, bool) {
    // Baseline for an action caption. The ordinary keyboard distinguishes idle
    // modifiers, Enter and active toggles when choosing the final font family.
    let medium = default_skin && !single
        && matches!(kind, SteamOskKeyKind::Modifier | SteamOskKeyKind::OneShotShift);
    let size = if default_skin && single && matches!(kind, SteamOskKeyKind::Character) {
        // Both qa-dsh46 Latin and zh-Pinyin key faces: CSS 16px regular.
        (16.0 * s).clamp(12.0, 24.0)
    } else if single {
        (20.0 * s).clamp(14.0, 26.0)
    } else {
        ((if medium { 12.0 } else { 14.0 }) * s).clamp(10.0, 18.0)
    };
    (size, medium)
}

fn reference_symbol_stack(
    rect: Rect,
    shift: &egui::Galley,
    primary: &egui::Galley,
) -> Option<(egui::Pos2, egui::Pos2)> {
    // qa-dsh46 Latin and zh-Pinyin: a 44px face centers the 14px
    // shifted legend at 10.5px and the 16px key at 29.75px. These
    // are CSS line-box centers relative to the cap, not ink bounds.
    let at = |g: &egui::Galley, y: f32| {
        pos2(rect.center().x, rect.top() + rect.height() * (y / 44.0)) - g.size() * 0.5
    };
    let a = at(shift, 10.5);
    let b = at(primary, 29.75);
    let upper = shift.mesh_bounds.translate(a.to_vec2());
    let lower = primary.mesh_bounds.translate(b.to_vec2());
    // Our installed fonts may have larger glyphs than the reference.
    // Reject this fixed placement if the actual ink would clip or overlap.
    (upper.is_positive() && lower.is_positive()
        && rect.contains_rect(upper) && rect.contains_rect(lower)
        && upper.bottom() <= lower.top())
        .then_some((a, b))
}

/// Paint within the exact host rectangle and clip. Never registers a widget
/// or handles input; the existing renderer supplies focus and touch visuals.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_host_cap(
    p: &Painter,
    rect: Rect,
    cap: SteamOskHostKey<'_>,
    colors: &OskSkinColors,
    focused: bool,
    touched: bool,
    family: Option<GlyphFamily>,
    swapped_ab: bool,
    scale: f32,
) {
    paint_host_cap_with_shine(p, rect, cap, colors, focused, touched, family, swapped_ab, scale, None, true);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_host_cap_with_shine(
    panel_painter: &Painter,
    rect: Rect,
    cap: SteamOskHostKey<'_>,
    colors: &OskSkinColors,
    focused: bool,
    touched: bool,
    family: Option<GlyphFamily>,
    swapped_ab: bool,
    scale: f32,
    shine_elapsed: Option<f64>,
    show_badge: bool,
) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }
    let panel_clip = panel_painter.clip_rect();
    let clip = rect.intersect(panel_clip);
    if !clip.is_positive() {
        return;
    }
    let p = panel_painter.with_clip_rect(clip);
    let s = sanitize_scale(scale);
    let (fill, mut ink, secondary_ink, glyph_style) = cap_colors(cap.kind, focused, touched, colors);
    // Both standard Steam Default caps and the 24 CSS IME candidate strip are
    // square (`r = 0`) across all TB-1d-3 captures. Non-default presets retain rounding.
    let ordinary_reference = colors.reference_action_label && !cap.compact_ime_face;
    let shift_or_caps_lock = ordinary_reference
        && !focused
        && !touched
        && matches!(cap.kind, SteamOskKeyKind::ToggleOn)
        && matches!(cap.badge, Some(SteamGlyph::Lt | SteamGlyph::L3));
    if shift_or_caps_lock {
        // tb1d3.osk.symbols: Shift/Caps lock renders crisp bold #FFFFFF on solid #1A9FFF.
        ink = Color32::WHITE;
    }
    let radius = if colors.reference_action_label { egui::CornerRadius::ZERO }
        else { paint::radius((6.0 * s).min(rect.height().min(rect.width()) * 0.22)) };
    p.rect_filled(rect, radius, fill);
    if let Some(elapsed) = shine_elapsed {
        // The panel clip allows the 150% halo but never draws it across
        // the viewport. Keep ink above this source-over approximation of
        // the reference CSS overlay blend so shortcuts remain readable.
        paint_key_shine(panel_painter, rect, elapsed, s);
    }
    // Standard SteamOS focused caps use solid #FFFFFF inversion without a blue stroke
    // (0 blue border pixels across all 6 golden captures). Non-default presets & IME keep stroke.
    if focused && !ordinary_reference {
        p.rect_stroke(rect, radius, Stroke::new((2.0 * s).max(1.5), colors.key_accent), StrokeKind::Inside);
    }
    if let SteamOskKeyKind::UtilityIcon(icon) = cap.kind {
        paint_steam_osk_utility_icon(&p, rect, icon, ink, s);
        return;
    }
    if let SteamOskKeyKind::ExtraCharacter(fallback) = cap.kind {
        let family = w::font_semibold(14.0).family;
        if let Some(name) = fallback {
            paint_emoji_label(&p, rect, cap.label, name, s, ink);
        } else {
            extra_paint::paint_label(&p, rect, cap.label, None, s, ink, family);
        }
        return;
    }
    let single = cap.label.chars().count() == 1;
    let secondary = cap.secondary_label.filter(|label|
        !matches!(cap.kind, SteamOskKeyKind::Character) || *label != cap.label);
    let legend = inline_legend_gutter(rect.width(), rect.height(), s, secondary.is_some());
    if let Some(label) = secondary {
        // Only a dual-legend character key has a shifted symbol. Auxiliary
        // captions (IME/action hints, for example) keep their own styling.
        let shifted_symbol = matches!(cap.kind, SteamOskKeyKind::Character)
            && single && label.chars().count() == 1 && label != cap.label;
        let secondary_ink = cap_legend_ink(shifted_symbol, focused, touched, colors, secondary_ink);
        if ordinary_reference && shifted_symbol && legend == 0.0 && cap.badge.is_none() {
            let shift = p.layout_no_wrap(label.to_owned(), w::font(14.0 * s), secondary_ink);
            let (size, _) = cap_primary_style(cap.kind, true, true, s);
            let primary = p.layout_no_wrap(cap.label.to_owned(), w::font(size), ink);
            if let Some((shift_pos, primary_pos)) = reference_symbol_stack(rect, &shift, &primary) {
                p.galley(shift_pos, shift, secondary_ink);
                p.galley(primary_pos, primary, ink);
                return;
            }
            // The shared hit rectangle stays fixed. Reserve separate upper
            // and lower ink cells instead of painting a clipped upper-right
            // legend over the centered main glyph on compressed faces.
            let divide = rect.top() + rect.height() * (19.0 / 44.0);
            let seam = (0.7 * s).min(rect.height() * 0.02);
            let upper = Rect::from_min_max(rect.min, pos2(rect.right(), divide - seam));
            let lower = Rect::from_min_max(pos2(rect.left(), divide + seam), rect.max);
            if extra_paint::paint_fitted_osk_line(&p, lower, cap.label, w::font(size), ink) {
                extra_paint::paint_fitted_osk_line(&p, upper, label, w::font(14.0 * s), secondary_ink);
            } else {
                // Prefer the actual key if two independently readable
                // legends cannot fit in the available pixels.
                extra_paint::paint_fitted_osk_line(&p, rect, cap.label, w::font(size), ink);
            }
            return;
        }
        let (x, align, size) = if legend > 0.0 {
            (rect.left() + legend * 0.5, Align2::CENTER_CENTER, (11.0*s).min(legend))
        } else if shifted_symbol {
            (rect.right() - 6.0 * s, Align2::RIGHT_TOP, 14.0 * s)
        } else {
            (rect.left() + 6.0 * s, Align2::LEFT_TOP, (11.0 * s).clamp(9.0, 14.0))
        };
        let y = if legend > 0.0 { rect.center().y } else { rect.top() + 4.0*s };
        if legend > 0.0 {
            paint::line(&p, pos2(x, y), align, label, w::font_medium(size), secondary_ink, legend);
        } else {
            p.text(pos2(x, y), align, label, w::font_medium(size), secondary_ink);
        }
    }
    let family = family.filter(|family| *family != GlyphFamily::Keyboard);
    if ordinary_reference && cap.secondary_label.is_none()
        && matches!(cap.badge, Some(SteamGlyph::FaceBack))
        && (rect.width() < 54.0 * s || rect.height() < 24.0 * s)
    {
        // A compressed cap used to drop the controller badge below 34 CSS,
        // and the remaining caption could be clipped. Give the actual mapped
        // shortcut and its caption their own ink cells; keep the original hit.
        let padding = (2.0 * s).min(rect.width().min(rect.height()) * 0.10);
        let inner = rect.shrink(padding);
        let font = w::font((12.0 * s).clamp(10.0, 18.0));
        if let Some(family) = family {
            let side = (16.0 * s).min(inner.width()).min(inner.height() * 0.5);
            let caption = Rect::from_min_max(
                pos2(inner.left(), inner.top() + side + padding), inner.max,
            );
            let center_y = if extra_paint::paint_fitted_osk_line(&p, caption, cap.label, font, ink) {
                inner.top() + side * 0.5
            } else {
                inner.center().y
            };
            let badge = Rect::from_center_size(pos2(inner.center().x, center_y), vec2(side, side));
            let glyph = remap_face(SteamGlyph::FaceBack, family, swapped_ab);
            let badge_p = p.with_clip_rect(clip.intersect(badge));
            if !super::glyphs::paint_official_osk_badge(&badge_p, badge, glyph, family, focused) {
                paint_glyph(&badge_p, badge, glyph, family, glyph_style, s);
            }
        } else {
            extra_paint::paint_fitted_osk_line(&p, inner, cap.label, font, ink);
        }
        return;
    }
    let action_placement = if ordinary_reference && legend == 0.0 && cap.secondary_label.is_none() {
        match (cap.kind, cap.badge) {
            (SteamOskKeyKind::Character, Some(SteamGlyph::FaceY)) => SteamOskActionPlacement::Spacebar,
            (_, Some(SteamGlyph::L3)) => SteamOskActionPlacement::LeftModifier,
            (_, Some(SteamGlyph::Lt)) => {
                if rect.center().x < panel_clip.center().x {
                    SteamOskActionPlacement::LeftModifier
                } else {
                    SteamOskActionPlacement::RightModifier
                }
            }
            (_, Some(SteamGlyph::FaceX | SteamGlyph::Rt)) => SteamOskActionPlacement::RightModifier,
            (SteamOskKeyKind::Modifier, None) if matches!(cap.label, "Tab" | "⇧ Tab") => {
                SteamOskActionPlacement::LeftModifier
            }
            _ => SteamOskActionPlacement::Centered,
        }
    } else {
        SteamOskActionPlacement::Centered
    };
    let mut badge_w = 0.0;
    // Keep the original label placement and reserve even when only badge
    // ink is suppressed, e.g. when a native trigger belongs to a touchpad.
    let mut reserved_badge = false;
    if let Some((glyph, family)) = cap.badge.zip(family)
        && rect.width() >= 34.0 * s
    {
        reserved_badge = true;
        let box_rect = if ordinary_reference && action_placement != SteamOskActionPlacement::Centered {
            steam_osk_badge_rect(rect, action_placement, s)
        } else {
            let badge_dim = (if ordinary_reference { 20.0 * s } else { 18.0 * s })
                .min((rect.height() - 4.0 * s).max(rect.height() * 0.6))
                .min(rect.height())
                .min(rect.width() * 0.4)
                .max(1.0);
            badge_w = badge_dim + 4.0 * s;
            Rect::from_center_size(
                pos2(rect.left() + badge_w * 0.5 + 4.0 * s, rect.center().y),
                vec2(badge_dim, badge_dim),
            )
            .intersect(rect)
        };
        let badge_clip = clip.intersect(box_rect);
        if show_badge && badge_clip.is_positive() {
            let badge_p = p.with_clip_rect(badge_clip);
            let glyph = remap_face(glyph, family, swapped_ab);
            if !ordinary_reference || !super::glyphs::paint_official_osk_badge(&badge_p, box_rect, glyph, family, focused) {
                paint_glyph(&badge_p, box_rect, glyph, family, glyph_style, s);
            }
        }
    }
    let ordinary_character = ordinary_reference && single && matches!(cap.kind, SteamOskKeyKind::Character);
    let spacebar_caption = ordinary_reference && action_placement == SteamOskActionPlacement::Spacebar;
    // The 24–28px compact IME strip is not evidence for the ordinary cap's font.
    let reference_font = colors.reference_action_label && (!single
        || !matches!(cap.kind, SteamOskKeyKind::Character) || ordinary_character);
    let (mut size, medium) = cap_primary_style(cap.kind, single, reference_font, s);
    if spacebar_caption {
        // tb1d3.osk.{symbols-shift,emoji}: spacebar layout caption is 16 CSS regular centered.
        size = (16.0 * s).clamp(12.0, 24.0);
    }
    let shift_bold = ordinary_reference
        && !single
        && (matches!(cap.kind, SteamOskKeyKind::OneShotShift) || shift_or_caps_lock);
    if shift_bold {
        // tb1d3.osk.{shift,symbols}: 12/16 CSS w700 bold on active Shift/Caps caps.
        size = (12.0 * s).clamp(10.0, 18.0);
    }
    // Both official standard keyboard layouts use 12px regular for these idle
    // captions, not Enter's 12px medium. Use the host kind/shortcut so localized
    // Shift and Caps work unchanged; the Emoji Delete cap also carries FaceX.
    let idle_edit_caption = ordinary_reference && !focused && !touched
        && idle_reference_modifier_key(&cap, i18n::steam_loc_or);
    // Both stock Latin and Pinyin plain-letter faces use 16 CSS / 400. In
    // Heavy, Proportional is bold; opt into Regular for those plain characters
    // as well as idle edit captions. Keep the separately calibrated dual-label
    // stack, icon badges, compact IME, active modifiers and custom skins intact.
    let plain_character = ordinary_character && cap.secondary_label.is_none() && cap.badge.is_none();
    let regular_caption = idle_edit_caption || plain_character;
    // Bare egui/headless contexts may not have installed the named family.
    let regular = regular_caption.then(ui::theme::regular)
        .filter(|family| p.fonts_mut(|fonts| fonts.families().contains(family)));
    let font = |size| if regular_caption {
            regular.as_ref().map(|family| egui::FontId::new(size, family.clone())).unwrap_or_else(|| w::font(size))
        } else if ordinary_character || spacebar_caption { w::font(size) }
        else if shift_bold { w::font_bold(size) }
        else if medium { w::font_medium(size) } else { w::font_semibold(size) };
    let (anchor, align, text_area, max_w) =
        if ordinary_reference && action_placement != SteamOskActionPlacement::Centered {
            let (anchor, align, text_area) =
                steam_osk_label_anchor(rect, action_placement, reserved_badge, s);
            let avail_w = match action_placement {
                SteamOskActionPlacement::LeftModifier => text_area.right() - anchor.x,
                SteamOskActionPlacement::RightModifier => anchor.x - text_area.left(),
                SteamOskActionPlacement::Spacebar => {
                    2.0 * (anchor.x - text_area.left()).min(text_area.right() - anchor.x)
                }
                SteamOskActionPlacement::Centered => text_area.width() - 8.0 * s,
            }
            .max(1.0);
            (anchor, align, text_area, avail_w)
        } else {
            let text_area = Rect::from_min_max(
                pos2((rect.left() + badge_w + legend).min(rect.right()), rect.top()),
                rect.max,
            );
            let pad = if single && legend == 0.0 { 2.0 } else { 8.0 * s };
            let avail_w = (text_area.width() - pad).max(1.0);
            (text_area.center(), Align2::CENTER_CENTER, text_area, avail_w)
        };
    if !cap.label.is_empty() && (!single || legend > 0.0 || !cap.compact_ime_face) {
        let galley = p.layout_no_wrap(cap.label.to_owned(), font(size), ink);
        let width = if single && legend == 0.0 {
            galley.mesh_bounds.width()
        } else {
            galley.size().x.max(galley.mesh_bounds.width())
        };
        let height = galley.mesh_bounds.height();
        let max_h = text_area.height().max(1.0);
        let scale_w = if width > max_w { max_w / width } else { 1.0 };
        let scale_h = if height > max_h { max_h / height } else { 1.0 };
        let fit = scale_w.min(scale_h);
        if fit < 1.0 {
            let floor = if legend > 0.0 { 1.0 } else { 6.0 };
            size = (size * fit).clamp(floor, size);
        }
    }
    let text_clip = text_area.intersect(clip);
    if text_clip.is_positive() {
        // Long localized Cancel/Done labels and IME words must never paint over
        // the physical-key badge, candidate index, or outside the panel clip.
        p.with_clip_rect(text_clip).text(anchor, align, cap.label, font(size), ink);
    }
}

// The two ordinary keyboard layouts share these action captions. Semantic
// shortcut/kind tests preserve translated Shift/Caps, while the FaceX label
// distinguishes Backspace from Emoji Delete. Paste has no shortcut badge;
// compare the exact Steam-localized caption, like Backspace, never guessed text.
fn idle_reference_modifier_key(cap: &SteamOskHostKey<'_>, localize: impl Fn(&str, &str) -> String) -> bool {
    matches!(cap.kind, SteamOskKeyKind::Modifier) && cap.secondary_label.is_none()
        && match cap.badge {
            Some(SteamGlyph::Lt | SteamGlyph::L3) => true,
            Some(SteamGlyph::FaceX) => cap.label == localize("#Key_Backspace", "Backspace"),
            None => cap.label == "Tab" || cap.label == localize("#Key_Paste", "Paste"),
            _ => false,
        }
}

pub(crate) fn paint_emoji_unavailable(p: &Painter, rect: Rect, s: f32) {
    paint_owned_asset_notice(p, rect, s, t!("Unavailable"));
}

pub(crate) fn paint_owned_asset_notice(p: &Painter, rect: Rect, s: f32, label: &str) {
    extra_paint::paint_osk_notice(p, rect, label,
        w::font_medium((16.0 * sanitize_scale(s)).clamp(12.0, 23.0)), Color32::from_white_alpha(184));
}

/// The host supplies only validated, account-owned names, never raw URLs.
/// The same managed texture/decode cache as native chat does the loading.
pub(crate) fn paint_owned_asset(ui: &egui::Ui, rect: Rect, name: &str, sticker: bool, s: f32) {
    let clip = ui.clip_rect().intersect(rect);
    if !rect_is_finite(rect) || !clip.is_positive() || !ui.is_visible() {
        return;
    }
    let s = sanitize_scale(s);
    let painter = ui.painter().with_clip_rect(clip);
    if sticker {
        // Passive preview, deliberately not a numeric or synthetic glyph
        // and not registered as a selectable chat insertion key.
        painter.rect_filled(rect, egui::CornerRadius::ZERO, Color32::from_white_alpha(16));
    }
    let url = if sticker { ui::steam_text::sticker_url(name) }
        else { ui::steam_text::emoticon_url(name, true) };
    let inset = (8.0 * s).min(rect.width().min(rect.height()) / 4.0);
    if !w::paint_contain(ui, rect.shrink(inset), &url, Align2::CENTER_CENTER) {
        // A concrete owned name remains legible while its art is unavailable.
        // It never looks like the generic Unicode tab.
        let label = if sticker { format!("[{name}]") } else { format!(":{name}:") };
        let caption = Rect::from_center_size(rect.center(),
            vec2((rect.width() - 2.0 * inset).max(1.0), (24.0 * s).min(rect.height())));
        painter.rect_filled(caption, paint::radius(3.0 * s), Color32::from_black_alpha(180));
        paint::line(&painter, caption.center(), Align2::CENTER_CENTER, &label,
            w::font_medium((14.0 * s).clamp(10.0, 22.0)),
            Color32::from_white_alpha(226), (caption.width() - 4.0 * s).max(1.0));
    }
}

pub(crate) fn paint_emoji_inactive_arrow(p: &Painter, rect: Rect, label: &str, s: f32, colors: &OskSkinColors) {
    let p = p.with_clip_rect(rect.intersect(p.clip_rect()));
    p.rect_filled(rect, egui::CornerRadius::ZERO, colors.key_modifier);
    p.text(rect.center(), Align2::CENTER_CENTER, label,
        w::font_medium((16.0 * sanitize_scale(s)).clamp(12.0, 23.0)), colors.key_text.gamma_multiply(0.4));
}

/// Use the identical platform glyph/fitted name fallback in caps and holds.
/// A joined emoji is never painted as separate misleading scalar fragments.
pub(crate) fn paint_emoji_label(p: &Painter, rect: Rect, glyph: &str, name: &str, s: f32, ink: Color32) {
    paint_emoji_label_for_language(p, rect, glyph, name, s, ink, i18n::language());
}

fn paint_emoji_label_for_language(
    p: &Painter, rect: Rect, glyph: &str, name: &str, s: f32, ink: Color32, lang: i18n::Lang,
) {
    let family = w::font_semibold(14.0).family;
    if let Some((localized, compact)) = joined_emoji_labels(glyph, lang) {
        // The installed bitmap rasterizer can return just the first scalar or
        // its variation-selector glyph for a whole cluster. Color/ink alone
        // therefore cannot prove a ZWJ sequence or selected tone. Until a
        // renderer attests to the exact item, paint its name, not that bitmap.
        extra_paint::paint_label_with_compact(p, rect, "", Some(&localized), Some(&compact), s, ink, family);
        return;
    }
    if paint_emoji_color_scalar(p, rect, glyph, s, ink, &family) { return; }
    let label = if glyph.chars().count() > 1 { "" } else { glyph };
    extra_paint::paint_label(p, rect, label, Some(name), s, ink, family);
}

/// Only combinations in our key/pill catalog have these abbreviated names.
/// Match the complete token: an unexpected tail must never borrow a label.
fn joined_emoji_labels(glyph: &str, lang: i18n::Lang) -> Option<(String, String)> {
    let mut chars = glyph.chars();
    let first = chars.next()?;
    let second = chars.next()?;
    let suffix = chars.as_str();
    let tone = matches!(second, '\u{1f3fb}'..='\u{1f3ff}')
        .then(|| (b'1' + (second as u32 - 0x1f3fb) as u8) as char);
    let (key, compact, tone) = match (first, second, suffix) {
        ('\u{2764}', '\u{fe0f}', "") => ("Heart", "HT", None),
        ('\u{1f1e8}', '\u{1f1f3}', "") => ("China flag", "CN", None),
        ('\u{1f3f3}', '\u{fe0f}', "\u{200d}\u{1f308}") => ("Pride flag", "PF", None),
        ('\u{1f469}', '\u{200d}', "\u{1f4bb}") => ("Dev", "DV", None),
        ('\u{1f469}', _, "\u{200d}\u{1f4bb}") if tone.is_some() => ("Dev", "P", tone),
        ('\u{1f44b}', _, "") if tone.is_some() => ("Wave", "W", tone),
        ('\u{1f44d}', _, "") if tone.is_some() => ("Thumb up", "U", tone),
        ('\u{1f44e}', _, "") if tone.is_some() => ("Thumb down", "D", tone),
        ('\u{1f44f}', _, "") if tone.is_some() => ("Clap", "C", tone),
        ('\u{1f64f}', _, "") if tone.is_some() => ("Thanks", "T", tone),
        _ => return None,
    };
    let mut localized = i18n::tr_for_language(lang, key).to_owned();
    let mut compact = compact.to_owned();
    if let Some(tone) = tone {
        localized.push(tone);
        compact.push(tone);
    }
    Some((localized, compact))
}

fn paint_emoji_color_scalar(
    p: &Painter, rect: Rect, label: &str, s: f32, ink: Color32, fallback: &egui::FontFamily,
) -> bool {
    let mut chars = label.chars();
    let Some(ch) = chars.next() else { return false };
    if chars.next().is_some() || ch.is_ascii() {
        return false;
    }
    let size = (16.0 * sanitize_scale(s)).clamp(12.0, 24.0);
    let primary = egui::FontFamily::Proportional;
    for family in std::iter::once(&primary).chain((fallback != &primary).then_some(fallback)) {
        if !p.fonts_mut(|fonts| fonts.families().contains(family)) { continue; }
        let galley = p.layout_no_wrap(label.to_owned(), egui::FontId::new(size, family.clone()), ink);
        let mut glyphs = galley.rows.iter().flat_map(|row| row.row.glyphs.iter());
        let colored = glyphs.next().is_some_and(|g| g.chr == ch && g.is_color && !g.uv_rect.is_nothing())
            && glyphs.next().is_none();
        let bounds = galley.mesh_bounds;
        if colored && !galley.elided && bounds.is_positive()
            && bounds.width() <= rect.width() - 4.0 && bounds.height() <= rect.height() - 2.0
        {
            let origin = rect.center() - bounds.center().to_vec2();
            p.with_clip_rect(rect.intersect(p.clip_rect())).galley(origin, galley, ink);
            return true;
        }
    }
    false
}

/// Steam KeyboardExtendedRow: five ordinary key rows remain unchanged.
/// Attach the accent choices directly above their owner (below for TopRow).
fn extended_row_layout(
    screen: Rect, anchor: Rect, count: usize, scale: f32, first_key_row: bool,
) -> (Rect, Vec<Rect>) {
    if count == 0 || !rect_is_finite(screen) || !rect_is_finite(anchor)
        || !screen.intersect(anchor).is_positive()
    {
        return (Rect::NOTHING, Vec::new());
    }
    let s = sanitize_scale(scale);
    let n = count as f32;
    let h = (44.0 * s).max(paint::MIN_HIT_TARGET_PX).min(screen.height());
    let key_w = (48.0 * s).max(paint::MIN_HIT_TARGET_PX);
    // Eight choices can exceed a very narrow viewport. Keep all of them
    // visible rather than letting the last touch target extend outside.
    let gap = (3.0 * s).min(screen.width() / (2.0 * n));
    let width = (key_w * n + gap * (n - 1.0)).min(screen.width());
    let cell = (width - gap * (n - 1.0)) / n;
    let x = (anchor.center().x - 0.5 * width)
        .clamp(screen.left(), (screen.right() - width).max(screen.left()));
    let above = anchor.top() - h;
    let below = anchor.bottom();
    let (preferred, alternate) = if first_key_row { (below, above) } else { (above, below) };
    let fits = |y: f32| y >= screen.top() && y + h <= screen.bottom();
    let y = if fits(preferred) {
        preferred
    } else if fits(alternate) {
        alternate
    } else {
        preferred.clamp(screen.top(), (screen.bottom() - h).max(screen.top()))
    };
    let row = Rect::from_min_max(
        pos2(x, y), pos2((x + width).min(screen.right()), (y + h).min(screen.bottom())),
    );
    let cells = (0..count).map(|i| {
        let left = (row.left() + i as f32 * (cell + gap)).min(row.right());
        let right = if i + 1 == count { row.right() } else { (left + cell).min(row.right()) };
        Rect::from_min_max(pos2(left, row.top()), pos2(right, row.bottom()))
    }).collect();
    (row, cells)
}

/// Paint Steam's accent choices within the same cells used for touch. The
/// caller still owns long-press, cancel and selection; AuroraDefault keeps
/// its own popup. This change does not replace any accessibility colors.
pub(crate) fn paint_extended_row(
    painter: &Painter,
    screen: Rect,
    anchor: Rect,
    variants: &[char],
    selected: usize,
    scale: f32,
    first_key_row: bool,
    colors: &OskSkinColors,
) -> (Rect, Vec<Rect>) {
    let screen = screen.intersect(painter.clip_rect());
    let (row, cells) = extended_row_layout(screen, anchor, variants.len(), scale, first_key_row);
    let s = sanitize_scale(scale);
    for (i, (&ch, &rect)) in variants.iter().zip(&cells).enumerate() {
        let p = painter.with_clip_rect(rect);
        let focused = i == selected;
        let (fill, ink) = if focused {
            (colors.key_focused, colors.key_focus_text)
        } else {
            (colors.key_idle, colors.key_text)
        };
        let radius = if colors.reference_action_label {
            egui::CornerRadius::ZERO
        } else {
            paint::radius((6.0 * s).min(rect.height().min(rect.width()) * 0.22))
        };
        p.rect_filled(rect, radius, fill);
        if focused && !colors.reference_action_label {
            p.rect_stroke(rect, radius, Stroke::new((2.0 * s).max(1.5), colors.key_accent), StrokeKind::Inside);
        }
        let mut label = [0; 4];
        paint::line(
            &p, rect.center(), Align2::CENTER_CENTER, ch.encode_utf8(&mut label),
            w::font_medium((20.0 * s).clamp(15.0, 26.0)), ink, (rect.width() - 4.0).max(1.0),
        );
    }
    (row, cells)
}

/// True when vector hints were painted. Return false for keyboard input,
/// invalid geometry or an insufficient strip; the host keeps its old hints.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_host_hints(
    p: &Painter,
    rect: Rect,
    colors: &OskSkinColors,
    family: Option<GlyphFamily>,
    swapped_ab: bool,
    go_label: Option<&str>,
    back_label: &str,
    scale: f32,
) -> bool {
    let Some(family) = family.filter(|family| *family != GlyphFamily::Keyboard) else {
        return false;
    };
    let clip = rect.intersect(p.clip_rect());
    if !rect_is_finite(rect) || !clip.is_positive() {
        return false;
    }

    let s = sanitize_scale(scale);
    let font = w::font((13.0 * s).clamp(10.0, 17.0));
    let badge = (18.0 * s).clamp(12.0, 24.0);
    let gap = 6.0 * s;
    let item_gap = 18.0 * s;
    let mut items: Vec<(&[SteamGlyph], &str)> = vec![
        (&[SteamGlyph::FaceY], t!("Space")),
        (&[SteamGlyph::Lb, SteamGlyph::Rb], t!("Move cursor")),
        (&[SteamGlyph::FaceX], t!("Delete")),
        (&[SteamGlyph::FaceBack], back_label),
    ];
    if let Some(go) = go_label { items.push((&[SteamGlyph::Rt], go)); }
    let widths: Vec<_> = items.iter().map(|(glyphs, label)| {
        glyphs.len() as f32 * (badge + 2.0 * s) + gap
            + p.layout_no_wrap((*label).to_owned(), font.clone(), colors.key_secondary_text).size().x
    }).collect();
    let total = widths.iter().sum::<f32>() + item_gap * items.len().saturating_sub(1) as f32;
    if total > rect.width() || badge > rect.height() {
        return false;
    }
    // Keep hint positions anchored to the panel across touch/pad transitions;
    // clipping limits ink, not the available layout width.
    let p = p.with_clip_rect(clip);
    let mut x = rect.center().x - total * 0.5;
    for ((glyphs, label), width) in items.into_iter().zip(widths) {
        let cy = rect.center().y;
        let mut at = x;
        for &glyph in glyphs {
            let badge_rect = Rect::from_center_size(pos2(at + badge * 0.5, cy), vec2(badge, badge));
            paint_glyph(&p, badge_rect, remap_face(glyph, family, swapped_ab), family, GlyphStyle::TabFlank, s);
            at += badge + 2.0 * s;
        }
        p.text(pos2(at + gap, cy), Align2::LEFT_CENTER, label, font.clone(), colors.key_secondary_text);
        x += width + item_gap;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m49r_repage_shortened_pinyin_repaints_the_current_ordinal() {
        use crate::bigpicture::pinyin::Pinyin;

        for (width, dpr, text_factor) in [(620.0, 1.0, 1.0), (560.0, 1.42, 1.0), (540.0, 1.5, 1.5)] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let bar = Rect::from_min_size(pos2(15.25, 20.5), vec2(width, 32.0));
            let screen = bar.expand(12.0);
            let mut ime = Pinyin::default();
            assert!(ime.push('h') && ime.push('e') && ime.next_page());
            let paint = |ime: &Pinyin| {
                let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                let mut measured = None;
                let mut out = ctx.run_ui(raw, |ui| {
                    let words = ime.candidates();
                    let p = ui.painter().with_clip_rect(bar);
                    let layout = layout_candidate_bar_measured(
                        &p, bar, words, ime.page(), ime.page_count(), 1.0, text_factor,
                    );
                    let _ = paint_candidate_bar(
                        &p, &layout, CandidateBarStatus::Editing { spelling: ime.preedit(), limit: None },
                        words, 0, Some(CandidateBarFocus::Word(1)), ime.page(), ime.page_count(), 1.0,
                    );
                    measured = Some(layout);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                (measured.unwrap(), out.shapes)
            };
            let inside_ink = |shapes: &[egui::epaint::ClippedShape], label: &str, cell: Rect| {
                shapes.iter().any(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.text() == label && !t.galley.elided => {
                        let ink = t.galley.mesh_bounds.translate(t.pos.to_vec2());
                        ink.is_positive() && cell.contains_rect(ink) && shape.clip_rect.contains_rect(ink)
                    }
                    _ => false,
                })
            };
            let (old, old_ink) = paint(&ime);
            assert_eq!((ime.page(), ime.page_count(), ime.candidates()[1]), (2, 9, "\u{8377}"));
            assert_eq!(old.candidate_rects.len(), 5);
            assert!(inside_ink(&old_ink, "2/9", old.page_rect));
            assert!(inside_ink(&old_ink, "\u{8377}", old.candidate_rects[1]));

            let old_revision = ime.revision();
            assert!(ime.backspace());
            assert_ne!(ime.revision(), old_revision);
            let (current, current_ink) = paint(&ime);
            assert_eq!((ime.preedit(), ime.page(), ime.page_count()), ("h", 1, 2));
            assert_eq!(ime.candidates()[1], "\u{8fd8}");
            assert_eq!(current.candidate_rects.len(), 5);
            assert!(current.candidate_rects.iter().all(|r| r.is_positive() && bar.contains_rect(*r)));
            assert!(current.candidate_rects.windows(2).all(|r| r[0].right() < r[1].left()));
            let second = current.candidate_rects[1];
            assert!(inside_ink(&current_ink, "2", second));
            assert!(inside_ink(&current_ink, "\u{8fd8}", second));
            assert!(!inside_ink(&current_ink, "\u{8377}", second));
            assert!(inside_ink(&current_ink, "1/2", current.page_rect));
            assert!(!inside_ink(&current_ink, "2/9", current.page_rect));

            ime.clear();
            let (empty, empty_ink) = paint(&ime);
            assert_eq!((ime.page(), ime.page_count()), (0, 0));
            assert!(empty.candidate_rects.is_empty() && ime.commit(1).is_none());
            assert!(!inside_ink(&empty_ink, "\u{8fd8}", bar));
            assert!(!inside_ink(&empty_ink, "1/2", bar));
        }
    }

    #[test]
    fn w53_emoji_joined_key_and_tint_have_distinguishable_ink() {
        use std::{collections::HashSet, sync::Arc};

        let dev = "\u{1f469}\u{200d}\u{1f4bb}";
        let flag = "\u{1f3f3}\u{fe0f}\u{200d}\u{1f308}";
        let fixed = [("\u{2764}\u{fe0f}", "Heart"), ("\u{1f1e8}\u{1f1f3}", "China"),
            (dev, "Developer"), (flag, "Rainbow flag")];
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::empty();
        fonts.font_data.insert("text".into(), Arc::new(egui::FontData::from_static(
            include_bytes!("../../../../../crates/ui/assets/fonts/Inter-Regular.ttf"),
        )));
        fonts.families.insert(egui::FontFamily::Proportional, vec!["text".into()]);
        ctx.set_fonts(fonts);
        // Like the installed Linux rasterizer, many different exact clusters
        // can return one identical colored bitmap. It is not identity proof.
        ctx.add_glyph_rasterizer(egui::GlyphRasterizer::new("w53-shared-first-scalar", |req| {
            let first = req.cluster.chars().next()?;
            if !matches!(first, '\u{1f469}' | '\u{1f44b}' | '\u{1f642}') {
                return None;
            }
            Some(egui::RasterizedGlyph {
                bitmap: egui::GlyphBitmap {
                    image: egui::ColorImage::filled([7, 8], Color32::RED),
                    offset_px: vec2(0.0, -7.0),
                    is_color: true,
                },
                advance_px: req.font_size_px,
            })
        }));
        let mut textures = crate::test_textures::FrameTextures::default();
        assert_eq!(joined_emoji_labels(dev, i18n::Lang::SimplifiedChinese).unwrap().0, "开发者");
        assert_eq!(joined_emoji_labels(flag, i18n::Lang::SimplifiedChinese).unwrap().0, "彩虹旗");
        assert!(joined_emoji_labels("\u{1f469}\u{1f3fb}\u{200d}\u{1f4bb}X", i18n::Lang::English).is_none());
        // Force the compact-code fit itself in a much smaller cap. With only
        // Inter available the CJK name cannot lend either tofu or colored art.
        let cap = Rect::from_min_size(pos2(8.0, 8.0), vec2(11.0, 14.0));
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            paint_emoji_label_for_language(ui.painter(), cap, "\u{1f469}\u{1f3ff}\u{200d}\u{1f4bb}", "Developer 5", 1.5, Color32::WHITE, i18n::Lang::SimplifiedChinese);
            paint_emoji_label(ui.painter(), cap.translate(vec2(20.0, 0.0)), "\u{1f642}", "Smile", 1.0, Color32::WHITE);
        });
        textures.finish(&mut out);
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
            if t.galley.job.text == "P5" && shape.clip_rect == cap
                && cap.contains_rect(t.galley.mesh_bounds.translate(t.pos.to_vec2())))));
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t)
            if t.galley.job.text == "\u{1f642}" && t.galley.rows[0].row.glyphs[0].is_color)));
        for (width, scale, lang) in [
            (1353.5, 1.0, i18n::Lang::English),
            (390.0, 1.5, i18n::Lang::SimplifiedChinese),
        ] {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 600.0));
            let panel = Rect::from_min_max(pos2(0.0, 330.0), screen.max);
            let grid = layout_emoji_panel(panel, 8, scale);
            let mut families: Vec<Vec<(String, String)>> =
                vec![fixed.into_iter().map(|(glyph, name)| (glyph.to_owned(), name.to_owned())).collect()];
            for (base, names) in [
                ('\u{1f44b}', ["Light wave", "Light-mid", "Mid wave", "Mid-dark", "Dark wave"]),
                ('\u{1f44d}', ["Like 1", "Like 2", "Like 3", "Like 4", "Like 5"]),
                ('\u{1f44e}', ["Dislike 1", "Dislike 2", "Dislike 3", "Dislike 4", "Dislike 5"]),
                ('\u{1f44f}', ["Clap 1", "Clap 2", "Clap 3", "Clap 4", "Clap 5"]),
                ('\u{1f64f}', ["Thanks 1", "Thanks 2", "Thanks 3", "Thanks 4", "Thanks 5"]),
                ('\u{1f469}', ["Developer 1", "Developer 2", "Developer 3", "Developer 4", "Developer 5"]),
            ] {
                families.push(('\u{1f3fb}'..='\u{1f3ff}').zip(names).map(|(tone, name)| {
                    let item = if base == '\u{1f469}' { format!("{base}{tone}\u{200d}\u{1f4bb}") }
                        else { format!("{base}{tone}") };
                    (item, name.to_owned())
                }).collect());
            }
            let anchor = grid.grid_slots[0];
            let tints = layout_emoji_tint_popup(anchor, screen, scale).unwrap();
            let mut seen = HashSet::new();
            for (family, items) in families.into_iter().enumerate() {
                let caps = if family == 0 { &grid.grid_slots } else { &tints.pills };
                let expected: Vec<_> = items.iter().zip(caps).map(|((item, name), cap)| {
                    // The actual popup gives the painter its inset cap.
                    let cap = if family == 0 { *cap } else { cap.shrink2(vec2(3.0*scale, 5.0*scale)) };
                    (item, name, cap, joined_emoji_labels(item, lang).unwrap())
                }).collect();
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    if family == 0 {
                        let sample = ui.painter().layout_no_wrap(dev.to_owned(), egui::FontId::proportional(14.0), Color32::WHITE);
                        assert!(sample.rows.iter().flat_map(|r| &r.row.glyphs).any(|g| g.is_color));
                    }
                    for (item, name, cap, _) in &expected {
                        paint_emoji_label_for_language(ui.painter(), *cap, item, name, scale, Color32::WHITE, lang);
                    }
                });
                textures.finish(&mut out);
                for (item, _, cap, (localized, compact)) in expected {
                    let text = out.shapes.iter().find_map(|shape| {
                        let egui::Shape::Text(text) = &shape.shape else { return None };
                        (shape.clip_rect == cap).then_some(text)
                    }).expect("every registered joined item has visible ink");
                    assert!(text.galley.job.text == localized || text.galley.job.text == compact, "{item}");
                    assert!(cap.contains_rect(text.galley.mesh_bounds.translate(text.pos.to_vec2())));
                    assert!(seen.insert(text.galley.job.text.clone()), "different items must not borrow the same label");
                }
            }
        }

    }

    #[test]
    fn mt28_dock_fraction_and_opacity_follow_distinct_keyframes() {
        assert_eq!(dock_appearance(0.0, false), (0.0, 0.0));
        let (slide_mid, alpha_mid) = dock_appearance(0.15, false);
        assert!((slide_mid - 0.8024).abs() < 0.001);
        assert!(alpha_mid > slide_mid && alpha_mid < 1.0);
        let (slide_75, alpha_75) = dock_appearance(OSK_MOTION_SECS * 0.75, false);
        assert!(slide_75 < 1.0);
        assert_eq!(alpha_75, 1.0);
        assert_eq!(dock_appearance(OSK_MOTION_SECS, false), (1.0, 1.0));
        assert_eq!(dock_appearance(0.0, true), (1.0, 1.0));
        assert_eq!(dock_appearance(f64::NAN, false), (1.0, 1.0));
        assert!((0.033..=0.034).contains(&osk_motion_tick(0.0).unwrap().as_secs_f64()));
        assert!(osk_motion_tick(0.29).unwrap().as_secs_f64() < 0.011);
        assert!(osk_motion_tick(OSK_MOTION_SECS).is_none());
        assert!(osk_motion_tick(f64::NAN).is_none());
    }

    #[test]
    fn mt29_key_shine_expands_and_fades_once_without_painting_offscreen() {
        assert_eq!(key_shine_sample(0.0), Some((1.0, 204)));
        let (growth, alpha) = key_shine_sample(0.15).unwrap();
        assert!((growth - 1.4012).abs() < 0.001);
        assert!(alpha > 0 && alpha < 204);
        assert_eq!(key_shine_sample(OSK_MOTION_SECS), None);
        assert_eq!(key_shine_sample(-0.01), None);
        assert_eq!(key_shine_sample(f64::NAN), None);

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let cap = Rect::from_min_size(pos2(80.0, 80.0), vec2(30.0, 40.0));
        let clip = cap.expand(25.0);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.painter().with_clip_rect(clip);
            assert!(paint_key_shine(&painter, cap, 0.15, 1.0));
            assert!(!paint_key_shine(&painter, cap.translate(vec2(200.0, 0.0)), 0.15, 1.0));
            assert!(!paint_key_shine(&painter, cap, OSK_MOTION_SECS, 1.0));
        });
        textures.finish(&mut output);
        let expected = Rect::from_center_size(cap.center(), cap.size() * growth);
        let shapes = output.shapes.iter().filter(|item| item.clip_rect == clip && matches!(
            &item.shape, egui::Shape::Rect(shape)
                if shape.rect == expected && shape.fill == Color32::from_white_alpha(alpha)
        )).count();
        assert_eq!(shapes, 1);
    }

    #[test]
    fn touched_cap_uses_reference_tokens_without_recoloring_other_states_or_presets() {
        use super::super::super::osk_prefs::OskThemePreset;

        let palette = |kind, focused, touched, colors: &OskSkinColors| {
            let (fill, ink, secondary, _) = cap_colors(kind, focused, touched, colors);
            (fill, ink, secondary)
        };
        let colors = OskSkinColors::default();
        for kind in [SteamOskKeyKind::Character, SteamOskKeyKind::Modifier, SteamOskKeyKind::ToggleOn] {
            assert_eq!(palette(kind, false, true, &colors), (Color32::WHITE, Color32::BLACK, Color32::BLACK));
            assert_eq!(palette(kind, true, true, &colors), (colors.key_focused, colors.key_focus_text, colors.key_focus_text));
        }
        assert_eq!(palette(SteamOskKeyKind::ToggleOn, false, false, &colors).0, colors.key_accent);

        for preset in [OskThemePreset::NightShift, OskThemePreset::HighContrast, OskThemePreset::OdinDark] {
            let colors = OskSkinColors::for_preset(preset);
            assert_eq!(
                palette(SteamOskKeyKind::Character, false, true, &colors),
                (colors.key_accent, SpOskPalette::DARK_TEXT, SpOskPalette::DARK_TEXT),
            );
        }
    }

    #[test]
    fn default_emoji_cell_uses_its_own_palette_without_recoloring_symbols_or_shift() {
        use super::super::super::osk_prefs::OskThemePreset;

        let emoji = SteamOskKeyKind::ExtraCharacter(Some(STEAM_EMOJI_KEYS[0][0].1));
        let symbol = SteamOskKeyKind::ExtraCharacter(None);
        let triple = |kind, focused, touched, colors: &OskSkinColors| {
            let (fill, ink, secondary, _) = cap_colors(kind, focused, touched, colors);
            (fill, ink, secondary)
        };
        let colors = OskSkinColors::default();
        assert_eq!(
            triple(emoji, false, false, &colors),
            (Color32::TRANSPARENT, Color32::WHITE, Color32::WHITE),
        );
        assert_eq!(
            triple(emoji, true, false, &colors),
            (Color32::from_rgb(0x8b, 0x92, 0x9a), SpOskPalette::DARK_TEXT, SpOskPalette::DARK_TEXT),
        );
        for focused in [false, true] {
            assert_eq!(
                triple(emoji, focused, true, &colors),
                (Color32::WHITE, Color32::BLACK, Color32::BLACK),
            );
            for touched in [false, true] {
                assert_eq!(
                    triple(symbol, focused, touched, &colors),
                    triple(SteamOskKeyKind::Character, focused, touched, &colors),
                );
            }
        }
        assert_eq!(
            triple(SteamOskKeyKind::OneShotShift, false, false, &colors).0,
            SpOskPalette::SHELL,
        );
        for preset in [OskThemePreset::NightShift, OskThemePreset::HighContrast, OskThemePreset::OdinDark] {
            let colors = OskSkinColors::for_preset(preset);
            for focused in [false, true] {
                for touched in [false, true] {
                    assert_eq!(triple(emoji, focused, touched, &colors), triple(symbol, focused, touched, &colors));
                }
            }
        }
    }

    #[test]
    fn reference_shift_ink_distinguishes_one_shot_symbols_and_auxiliary_hints() {
        use super::super::super::osk_prefs::OskThemePreset;

        let colors = OskSkinColors::default();
        let (fill, ink, _, _) = cap_colors(SteamOskKeyKind::OneShotShift, false, false, &colors);
        assert_eq!(fill, SpOskPalette::SHELL);
        assert_eq!(ink, Color32::from_rgb(0x1a, 0x9f, 0xff));
        assert_eq!(cap_colors(SteamOskKeyKind::OneShotShift, false, true, &colors).1, Color32::BLACK);
        assert_eq!(cap_colors(SteamOskKeyKind::OneShotShift, true, false, &colors).1, colors.key_focus_text);

        let legend = |shifted, focused, touched, colors: &OskSkinColors| {
            let fallback = cap_colors(SteamOskKeyKind::Character, focused, touched, colors).2;
            cap_legend_ink(shifted, focused, touched, colors, fallback)
        };
        assert_eq!(legend(true, false, false, &colors), Color32::from_rgba_unmultiplied(255, 255, 255, STEAM_OSK_SHIFT_LABEL_ALPHA));
        assert_eq!(legend(true, true, false, &colors), Color32::BLACK);
        assert_eq!(legend(true, false, true, &colors), Color32::BLACK);
        assert_eq!(legend(false, false, false, &colors), colors.key_secondary_text);
        assert_eq!(legend(false, true, false, &colors), colors.key_focus_text);

        for preset in [OskThemePreset::NightShift, OskThemePreset::HighContrast, OskThemePreset::OdinDark] {
            let colors = OskSkinColors::for_preset(preset);
            assert_eq!(cap_colors(SteamOskKeyKind::OneShotShift, false, false, &colors).0, colors.key_oneshot_shift);
            assert_eq!(cap_colors(SteamOskKeyKind::OneShotShift, false, false, &colors).1, colors.key_text);
            assert_eq!(legend(true, false, false, &colors), colors.key_secondary_text);
            assert_eq!(legend(true, true, false, &colors), colors.key_focus_text);
        }
    }

    #[test]
    fn w52w_reference_character_font_uses_golden_16_without_changing_other_presets() {
        for (s, reference_size, legacy_size) in [(1.0, 16.0, 20.0), (1.25, 20.0, 25.0), (1.5, 24.0, 26.0)] {
            assert_eq!(cap_primary_style(SteamOskKeyKind::Character, true, true, s), (reference_size, false));
            assert_eq!(cap_primary_style(SteamOskKeyKind::Character, true, false, s), (legacy_size, false));
            assert_eq!(cap_primary_style(SteamOskKeyKind::Modifier, false, true, s), (12.0 * s, true));
        }
    }

    #[test]
    fn w110_osk_idle_modifier_weight_uses_actual_painted_font_and_preserves_other_states() {
        use SteamOskKeyKind::{Modifier, OneShotShift, ToggleOn};
        use super::super::super::osk_prefs::OskThemePreset;

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
        for family in [w::font_medium(12.0).family, w::font_semibold(14.0).family, w::font_bold(12.0).family] {
            fonts.families.insert(family, proportional.clone());
        }
        ctx.set_fonts(fonts);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 480.0));
        let default = OskSkinColors::default();
        let contrast = OskSkinColors::for_preset(OskThemePreset::HighContrast);
        let backspace = i18n::steam_loc_or("#Key_Backspace", "Backspace");
        let paste = i18n::steam_loc_or("#Key_Paste", "Paste");
        let lt = Some(SteamGlyph::Lt);
        let l3 = Some(SteamGlyph::L3);
        let x = Some(SteamGlyph::FaceX);
        let rt = Some(SteamGlyph::Rt);
        for (label, kind, badge, left, compact, focused, touched, skin, expected) in [
            ("Shift", Modifier, lt, true, false, false, false, &default, w::font(12.0)),
            ("Shift", Modifier, lt, false, false, false, false, &default, w::font(12.0)),
            ("Tab", Modifier, None, true, false, false, false, &default, w::font(12.0)),
            (paste.as_str(), Modifier, None, false, false, false, false, &default, w::font(12.0)),
            ("Caps", Modifier, l3, true, false, false, false, &default, w::font(12.0)),
            (backspace.as_str(), Modifier, x, false, false, false, false, &default, w::font(12.0)),
            ("Enter", Modifier, rt, false, false, false, false, &default, w::font_medium(12.0)),
            ("Shift", OneShotShift, lt, true, false, false, false, &default, w::font_bold(12.0)),
            ("Shift", ToggleOn, lt, false, false, false, false, &default, w::font_bold(12.0)),
            ("Caps", ToggleOn, l3, true, false, false, false, &default, w::font_bold(12.0)),
            ("Shift", Modifier, lt, true, false, true, false, &default, w::font_medium(12.0)),
            ("Shift", Modifier, lt, true, false, false, true, &default, w::font_medium(12.0)),
            ("Pick 1st", ToggleOn, rt, false, true, false, false, &default, w::font_semibold(14.0)),
            ("Delete", Modifier, x, false, false, false, false, &default, w::font_medium(12.0)),
            ("Ctrl", Modifier, None, true, false, false, false, &default, w::font_medium(12.0)),
            ("Shift", Modifier, lt, true, false, false, false, &contrast, w::font_semibold(14.0)),
        ] {
            let rect = Rect::from_min_size(pos2(if left { 40.0 } else { 720.0 }, 200.0),
                vec2(192.0, if compact { 24.0 } else { 44.0 }));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_host_cap(ui.painter(), rect, SteamOskHostKey {
                    label, secondary_label: None, badge, kind, compact_ime_face: compact,
                }, skin, focused, touched, None, false, 1.0);
            });
            textures.finish(&mut out);
            let painted = out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == label =>
                    t.galley.job.sections.first().map(|section| &section.format.font_id),
                _ => None,
            });
            assert_eq!(painted, Some(&expected), "{label} left={left} focused={focused} touched={touched}");
        }
    }

    #[test]
    fn w114_osk_idle_modifier_caption_matches_english_and_zh_pinyin_layouts() {
        use SteamOskKeyKind::{Modifier, OneShotShift, ToggleOn, Character};
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            let localize = |token: &str, fallback: &str| i18n::steam_loc_for_lang(lang, token, fallback);
            let backspace=localize("#Key_Backspace","Backspace");
            let paste=localize("#Key_Paste","Paste");
            let shift=localize("#Key_Shift","Shift");
            let caps=localize("#Key_Caps","Caps");
            let enter=localize("#Key_Enter","Enter");
            let lt=Some(SteamGlyph::Lt);
            let l3=Some(SteamGlyph::L3);
            let x=Some(SteamGlyph::FaceX);
            let rt=Some(SteamGlyph::Rt);
            for (label,kind,badge,secondary,want) in [
                (shift.as_str(),Modifier,lt,None,true),
                (caps.as_str(),Modifier,l3,None,true),
                (backspace.as_str(),Modifier,x,None,true),
                ("Tab",Modifier,None,None,true),
                (paste.as_str(),Modifier,None,None,true),
                (enter.as_str(),Modifier,rt,None,false),
                (enter.as_str(),ToggleOn,rt,None,false), // composing Pinyin Enter
                (shift.as_str(),OneShotShift,lt,None,false),
                (caps.as_str(),ToggleOn,l3,None,false),
                ("Delete",Modifier,x,None,false),
                ("Ctrl",Modifier,None,None,false),
                ("Tab",Modifier,None,Some("Hint"),false),
                ("q",Character,None,None,false),
            ] {
                let cap=SteamOskHostKey{label,secondary_label:secondary,badge,kind,compact_ime_face:false};
                assert_eq!(idle_reference_modifier_key(&cap,localize),want,"{lang:?} {label}");
            }
        }
    }

    #[test]
    fn w114_osk_heavy_theme_paints_only_idle_edits_with_true_regular_family() {
        use SteamOskKeyKind::{Character, Modifier, OneShotShift, ToggleOn};
        use super::super::super::osk_prefs::OskThemePreset;
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts_for_theme(&ctx,false,ui::WeightPreset::Heavy,None);
        let default=OskSkinColors::default();
        let other=OskSkinColors::for_preset(OskThemePreset::HighContrast);
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(960.0,480.0));
        let regular=ui::theme::regular();
        let regular_font=egui::FontId::new(12.0,regular.clone());
        let backspace=i18n::steam_loc_or("#Key_Backspace","Backspace");
        let paste=i18n::steam_loc_or("#Key_Paste","Paste");
        let enter=i18n::steam_loc_or("#Key_Enter","Enter");
        let lt=Some(SteamGlyph::Lt);
        let l3=Some(SteamGlyph::L3);
        let x=Some(SteamGlyph::FaceX);
        let rt=Some(SteamGlyph::Rt);
        for (label,kind,badge,compact,focused,touched,colors,expected) in [
            ("Shift",Modifier,lt,false,false,false,&default,regular_font.clone()),
            ("Caps",Modifier,l3,false,false,false,&default,regular_font.clone()),
            ("Tab",Modifier,None,false,false,false,&default,regular_font.clone()),
            (backspace.as_str(),Modifier,x,false,false,false,&default,regular_font.clone()),
            (paste.as_str(),Modifier,None,false,false,false,&default,regular_font.clone()),
            (enter.as_str(),Modifier,rt,false,false,false,&default,w::font_medium(12.0)),
            (enter.as_str(),ToggleOn,rt,false,false,false,&default,w::font_semibold(14.0)), // Pinyin composing
            ("Shift",OneShotShift,lt,false,false,false,&default,w::font_bold(12.0)),
            ("Caps",ToggleOn,l3,false,false,false,&default,w::font_bold(12.0)),
            ("Shift",Modifier,lt,false,true,false,&default,w::font_medium(12.0)),
            ("Shift",Modifier,lt,false,false,true,&default,w::font_medium(12.0)),
            ("Shift",Modifier,lt,true,false,false,&default,w::font_medium(12.0)),
            ("Shift",Modifier,lt,false,false,false,&other,w::font_semibold(14.0)),
            ("Delete",Modifier,x,false,false,false,&default,w::font_medium(12.0)),
            // W118: the source DOM has the same 16px/400 plain q/a faces
            // on both layouts. Focus/touch must not bring back Heavy's 700.
            ("q",Character,None,false,false,false,&default,egui::FontId::new(16.0,regular.clone())),
            ("a",Character,None,false,true,false,&default,egui::FontId::new(16.0,regular.clone())),
            ("Q",Character,None,false,false,true,&default,egui::FontId::new(16.0,regular.clone())),
            ("a",Character,None,true,false,false,&default,w::font_semibold(20.0)),
            ("q",Character,None,false,false,false,&other,w::font_semibold(20.0)),
        ] {
            let rect=Rect::from_min_size(pos2(40.0,200.0),vec2(192.0,if compact {24.0}else{44.0}));
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|egui_ui| {
                let p=egui_ui.painter();
                p.fonts_mut(|fonts| {
                    let defs=fonts.definitions();
                    assert_eq!(defs.families[&regular].first().map(String::as_str),Some("inter-regular"));
                    assert!(defs.font_data.contains_key("inter-regular"));
                    assert_eq!(defs.families[&w::font(12.0).family].first().map(String::as_str),Some("geist-bold"));
                    assert_eq!(defs.families[&w::font_medium(12.0).family].first().map(String::as_str),Some("geist-bold"));
                });
                // Evidence at the reference 1.42x font size: compare real
                // galley advances for the two measured Latin captions, not
                // a fake FontId alias or a change to cap geometry/size.
                if label=="Shift" && expected==regular_font {
                    let sizes=|font:egui::FontId| ["Shift","Backspace"].into_iter().map(|word|
                        p.layout_no_wrap(word.to_owned(),font.clone(),Color32::WHITE).size().x).sum::<f32>();
                    let fine=sizes(egui::FontId::new(12.0*OSK_REFERENCE_DPR,regular.clone()));
                    let heavy=sizes(w::font_medium(12.0*OSK_REFERENCE_DPR));
                    assert!(fine.is_finite() && heavy.is_finite() && fine>0.0 && fine<heavy,
                        "real edit-caption total advance {fine} vs Heavy {heavy}");
                }
                paint_host_cap(p,rect,SteamOskHostKey{label,secondary_label:None,badge,kind,compact_ime_face:compact},
                    colors,focused,touched,None,false,1.0);
            });
            textures.finish(&mut out);
            let painted=out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text()==label=>t.galley.job.sections.first().map(|section|&section.format.font_id),
                _=>None,
            });
            assert_eq!(painted,Some(&expected),"{label} compact={compact} focused={focused} touched={touched}");
        }
    }

    #[test]
    fn w114_osk_idle_named_family_falls_back_in_bare_egui_context() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(360.0,240.0));
        let rect=Rect::from_min_size(pos2(24.0,100.0),vec2(192.0,44.0));
        // No install_fonts_for_theme or synthetic named-family registration.
        // The idle action previously used plain Proportional, so this must
        // remain safe even in an otherwise untouched context.
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|egui_ui| {
            let p=egui_ui.painter();
            assert!(!p.fonts_mut(|f|f.families().contains(&ui::theme::regular())));
            paint_host_cap(p,rect,SteamOskHostKey{label:"Tab",secondary_label:None,badge:None,kind:SteamOskKeyKind::Modifier,compact_ime_face:false},
                &OskSkinColors::default(),false,false,None,false,1.0);
            paint_host_cap(p,rect.translate(vec2(0.0,-48.0)),SteamOskHostKey{label:"q",secondary_label:None,badge:None,kind:SteamOskKeyKind::Character,compact_ime_face:false},
                &OskSkinColors::default(),false,false,None,false,1.0);
        });
        textures.finish(&mut out);
        for (label,expected) in [("Tab",w::font(12.0)),("q",w::font(16.0))] {
            assert!(out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.text()==label
                && t.galley.job.sections.first().is_some_and(|section|section.format.font_id==expected))));
        }
    }

    #[test]
    fn w114_osk_regular_family_retains_configured_custom_primary() {
        let source=egui::Context::default();
        let mut source_textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts_for_theme(&source,false,ui::WeightPreset::Heavy,None);
        let mut bundled=None;
        let mut source_out=source.run_ui(egui::RawInput::default(),|egui_ui| {
            bundled=Some(egui_ui.painter().fonts_mut(|f|f.definitions().font_data["inter-bold"].bytes().to_vec()));
        });
        source_textures.finish(&mut source_out);
        // Use only existing in-memory bundled bytes as a synthetic custom
        // font (no external assets, paths or global font changes).
        let custom=ui::CustomFonts{regular:bundled,..Default::default()};
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts_for_theme(&ctx,false,ui::WeightPreset::Heavy,Some(&custom));
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(360.0,240.0));
        let rect=Rect::from_min_size(pos2(24.0,100.0),vec2(192.0,44.0));
        let family=ui::theme::regular();
        let expected=egui::FontId::new(12.0,family.clone());
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|egui_ui| {
            let p=egui_ui.painter();
            p.fonts_mut(|f|assert_eq!(f.definitions().families[&family].first().map(String::as_str),Some("custom-regular")));
            paint_host_cap(p,rect,SteamOskHostKey{label:"Tab",secondary_label:None,badge:None,kind:SteamOskKeyKind::Modifier,compact_ime_face:false},
                &OskSkinColors::default(),false,false,None,false,1.0);
            paint_host_cap(p,rect.translate(vec2(0.0,-48.0)),SteamOskHostKey{label:"a",secondary_label:None,badge:None,kind:SteamOskKeyKind::Character,compact_ime_face:false},
                &OskSkinColors::default(),false,false,None,false,1.0);
        });
        textures.finish(&mut out);
        for (label,expected) in [("Tab",expected),("a",egui::FontId::new(16.0,family))] {
            assert!(out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.text()==label
                && t.galley.job.sections.first().is_some_and(|section|section.format.font_id==expected))));
        }
    }

    #[test]
    fn w118_osk_plain_regular_does_not_change_heavy_dual_legends_or_the_unlabeled_space() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts_for_theme(&ctx,false,ui::WeightPreset::Heavy,None);
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(480.0,300.0));
        let rect=Rect::from_min_size(pos2(24.0,100.0),vec2(84.5,44.0));
        let colors=OskSkinColors::default();
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|egui_ui| {
            let p=egui_ui.painter();
            paint_host_cap(p,rect,SteamOskHostKey{label:"1",secondary_label:Some("!"),badge:None,kind:SteamOskKeyKind::Character,compact_ime_face:false},
                &colors,false,false,None,false,1.0);
            paint_host_cap(p,rect.translate(vec2(0.0,48.0)),SteamOskHostKey{label:"",secondary_label:None,badge:Some(SteamGlyph::FaceY),kind:SteamOskKeyKind::Character,compact_ime_face:false},
                &colors,false,false,None,false,1.0);
        });
        textures.finish(&mut out);
        for label in ["1","!"] {
            let text=out.shapes.iter().find_map(|s|match &s.shape {egui::Shape::Text(t) if t.galley.text()==label=>Some(t),_=>None})
                .expect("both reference legends still paint");
            assert!(text.galley.job.sections.iter().all(|s|s.format.font_id.family!=ui::theme::regular()));
            assert!(rect.contains_rect(text.galley.mesh_bounds.translate(text.pos.to_vec2())));
        }
        assert!(!out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if !t.galley.text().is_empty() && t.pos.y>=rect.bottom()+4.0)));
    }

    #[test]
    fn w25_compact_candidate_legend_only_uses_a_bounded_noninteractive_gutter() {
        for s in [1.0, 1.25, 1.5] {
            assert_eq!(inline_legend_gutter(62.0*s,28.0*s,s,true), 16.0*s);
            assert_eq!(inline_legend_gutter(62.0*s,44.0*s,s,true), 0.0);
            assert_eq!(inline_legend_gutter(62.0*s,28.0*s,s,false), 0.0);
            assert!(inline_legend_gutter(20.0*s,28.0*s,s,true) <= 6.01*s);
        }
    }

    fn has_text(shape: &egui::Shape, target: &str) -> bool {
        match shape {
            egui::Shape::Text(s) => s.galley.text() == target,
            egui::Shape::Vec(shapes) => shapes.iter().any(|shape| has_text(shape, target)),
            _ => false,
        }
    }

    #[test]
    fn w52_text_board_owned_notice_wraps_within_real_passive_grid() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts.families.insert(w::font_medium(16.0).family, proportional);
        ctx.set_fonts(fonts);
        let label = "Status: no locally available example content";
        let mut rects = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 480.0))),
            ..Default::default()
        }, |ui| {
            for (i, scale) in [1.0_f32, 1.42, 1.5].into_iter().enumerate() {
                let rect = Rect::from_min_size(pos2(20.37 + i as f32 * 190.0, 30.81),
                    vec2(105.0 * scale, 98.0 * scale));
                paint_owned_asset_notice(ui.painter(), rect, scale, label);
                rects.push(rect);
            }
        });
        textures.finish(&mut out);
        for rect in rects {
            assert!(out.shapes.iter().any(|shape| {
                let egui::Shape::Text(t) = &shape.shape else { return false };
                t.galley.job.text == label && !t.galley.elided && t.galley.rows.len() > 1
                    && shape.clip_rect == rect
                    && rect.contains_rect(t.galley.mesh_bounds.translate(t.pos.to_vec2()))
            }), "passive notice must wrap its actual label inside the same grid");
        }
    }

    #[test]
    fn w10_steam_osk_extended_row_uses_css_geometry_on_both_rows_and_docks() {
        let screen = Rect::from_min_size(pos2(17.0, 9.0), vec2(1280.0, 720.0));
        for y in [12.0, 111.0, 495.0, 610.0] {
            let anchor = Rect::from_min_size(pos2(1150.0, y), vec2(75.0, 44.0));
            let first = matches!(y as i32, 12 | 495);
            let (row, cells) = extended_row_layout(screen, anchor, 8, 1.0, first);
            assert_eq!(if first { row.top() } else { row.bottom() },
                       if first { anchor.bottom() } else { anchor.top() });
            assert!(screen.contains_rect(row));
            assert!(cells.iter().all(|r| row.contains_rect(*r) && r.size() == vec2(48.0, 44.0)));
            assert!(cells.windows(2).all(|pair| pair[0].right() + 3.0 == pair[1].left()));
        }

        let narrow = Rect::from_min_size(pos2(17.25, 7.75), vec2(319.75, 370.0));
        let anchor = Rect::from_min_size(pos2(22.0, 275.0), vec2(65.0, 66.0));
        let (row, cells) = extended_row_layout(narrow, anchor, 8, 1.5, true);
        // There is no room beneath this key at 150%; use the other side
        // without hiding the first or last target or creating overlapping hits.
        assert_eq!(row.bottom(), anchor.top());
        assert_eq!(row.height(), 66.0);
        assert!(narrow.contains_rect(row));
        assert_eq!(cells.len(), 8);
        assert!(cells.iter().all(|r| r.is_positive() && narrow.contains_rect(*r)));
        assert!(cells.windows(2).all(|pair| pair[0].right() < pair[1].left()));

        let offscreen = anchor.translate(vec2(1200.0, 0.0));
        let invalid = Rect::from_min_max(pos2(f32::NAN, 0.0), pos2(10.0, 10.0));
        assert!(extended_row_layout(narrow, offscreen, 3, 1.0, false).1.is_empty());
        assert!(extended_row_layout(narrow, invalid, 3, 1.0, false).1.is_empty());
    }

    #[test]
    fn w10_steam_osk_extended_labels_are_clipped_to_their_own_touch_cells() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts.families.insert(w::font_medium(20.0).family, proportional);
        ctx.set_fonts(fonts);
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let anchor = Rect::from_min_size(pos2(100.0, 490.0), vec2(80.0, 44.0));
        let colors = OskSkinColors::default();
        let mut cells = Vec::new();
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(viewport), ..Default::default() },
            |ui| {
                cells = paint_extended_row(
                    ui.painter(), viewport, anchor, &['\u{00e0}', '\u{00e1}', '\u{00e2}'], 1, 1.0, false, &colors,
                ).1;
            },
        );
        textures.finish(&mut out);
        assert_eq!(cells.len(), 3);
        for (i, cell) in cells.iter().enumerate() {
            let label = ['\u{00e0}', '\u{00e1}', '\u{00e2}'][i].to_string();
            let fill = if i == 1 { colors.key_focused } else { colors.key_idle };
            assert!(out.shapes.iter().any(|s| s.clip_rect == *cell && matches!(
                &s.shape, egui::Shape::Rect(r) if r.rect == *cell && r.fill == fill
            )));
            assert!(out.shapes.iter().any(|s| s.clip_rect == *cell && has_text(&s.shape, &label)));
            assert_eq!(cells.iter().filter(|r| r.contains(cell.center())).count(), 1);
        }
    }

    #[test]
    fn w52x_steam_osk_dual_legend_matches_golden_and_preserves_alternate_layouts() {
        fn painted_text(shape: &egui::Shape, target: &str) -> Option<(Rect, Rect, egui::FontId)> {
            match shape {
                egui::Shape::Text(t) if t.galley.text() == target => Some((
                    Rect::from_min_size(t.pos, t.galley.size()),
                    t.galley.mesh_bounds.translate(t.pos.to_vec2()),
                    t.galley.job.sections.first()?.format.font_id.clone(),
                )),
                egui::Shape::Vec(children) => children.iter().find_map(|s| painted_text(s, target)),
                _ => None,
            }
        }
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
        for family in [w::font_medium(14.0).family, w::font_semibold(20.0).family] {
            fonts.families.insert(family, proportional.clone());
        }
        ctx.set_fonts(fonts);
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let colors = OskSkinColors::default();
        let other_colors = OskSkinColors::for_preset(super::super::super::osk_prefs::OskThemePreset::HighContrast);
        for (s, focused) in [(1.0, false), (1.0, true), (1.25, false), (1.5, true)] {
            let key = Rect::from_min_size(pos2(100.0, 200.0), vec2(64.0 * s, 44.0 * s));
            let action = key.translate(vec2(120.0, 0.0));
            let other_key = key.translate(vec2(360.0, 0.0));
            let ime = Rect::from_min_size(pos2(540.0, 200.0), vec2(64.0 * s, 28.0 * s));
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(viewport), ..Default::default() },
                |ui| {
                    for (rect, cap) in [
                        (key, SteamOskHostKey {
                            label: "1", secondary_label: Some("!"), badge: None,
                            kind: SteamOskKeyKind::Character, compact_ime_face: false,
                        }),
                        (action, SteamOskHostKey {
                            label: "Go", secondary_label: Some("Hint"), badge: None,
                            kind: SteamOskKeyKind::Modifier, compact_ime_face: false,
                        }),
                    ] {
                        paint_host_cap(ui.painter(), rect, cap, &colors, focused, false, None, false, s);
                    }
                    paint_host_cap(ui.painter(), action.translate(vec2(120.0, 0.0)), SteamOskHostKey {
                        label: "Legacy", secondary_label: None, badge: None,
                        kind: SteamOskKeyKind::Modifier, compact_ime_face: false,
                    }, &other_colors, focused, false, None, false, s);
                    paint_host_cap(ui.painter(), other_key, SteamOskHostKey {
                        label: "2", secondary_label: Some("@"), badge: None,
                        kind: SteamOskKeyKind::Character, compact_ime_face: false,
                    }, &other_colors, focused, false, None, false, s);
                    paint_host_cap(ui.painter(), ime, SteamOskHostKey {
                        label: "3", secondary_label: Some("#"), badge: None,
                        kind: SteamOskKeyKind::Character, compact_ime_face: true,
                    }, &colors, focused, false, None, false, s);
                },
            );
            textures.finish(&mut out);
            let painted = |name: &str| {
                out.shapes.iter().find_map(|v| painted_text(&v.shape, name)).expect("painted legend")
            };
            let (main, main_ink, main_font) = painted("1");
            let (label, _, label_font) = painted("Go");
            let (_, _, other_font) = painted("Legacy");
            assert_eq!(main_font, w::font((16.0 * s).clamp(12.0, 24.0)));
            assert_eq!(label_font.size, 12.0 * s);
            assert_eq!(other_font.size, (14.0 * s).clamp(10.0, 18.0));
            assert!(action.contains_rect(label));
            let (shift, shift_ink, shift_font) = painted("!");
            let (hint, _, hint_font) = painted("Hint");
            assert_eq!(shift_font, w::font(14.0 * s));
            for (text, dy) in [(shift, 10.5), (main, 29.75)] {
                assert!((text.center().x - key.center().x).abs() <= 1.0);
                assert!((text.center().y - (key.top() + dy * s)).abs() <= 1.0);
            }
            assert!(key.contains_rect(shift_ink) && key.contains_rect(main_ink));
            assert!(shift_ink.bottom() <= main_ink.top());
            let (other_shift, _, other_shift_font) = painted("@");
            assert_eq!(other_shift_font, w::font_medium(14.0 * s));
            assert!((other_shift.right() - (other_key.right() - 6.0 * s)).abs() <= 1.0);
            let (ime_legend, _, ime_font) = painted("#");
            assert_eq!(ime_font, w::font_medium(11.0 * s));
            assert!(ime_legend.right() <= ime.left() + 16.0 * s + 1.0);
            assert_eq!(hint_font.size, (11.0 * s).clamp(9.0, 14.0));
            assert!((hint.left() - (action.left() + 6.0 * s)).abs() <= 1.0 && action.contains_rect(hint));
        }
    }

    #[test]
    fn w52_search_osk_narrow_default_dual_legends_keep_both_meshes_inside_the_cap() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(950.0, 640.0));
        let colors = OskSkinColors::default();
        for s in [1.0_f32, 1.25, 1.42, 1.5] {
            for (y, focused) in [(15.37, false), (520.25, true)] {
                let key = Rect::from_min_size(pos2(11.23, y), vec2(11.0 * s, 42.0 * s));
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    let p = ui.painter();
                    let shift = p.layout_no_wrap("@".to_owned(), w::font(14.0 * s), Color32::WHITE);
                    let primary = p.layout_no_wrap("W".to_owned(), w::font(16.0 * s), Color32::WHITE);
                    assert!(reference_symbol_stack(key, &shift, &primary).is_none());
                    paint_host_cap(p, key, SteamOskHostKey {
                        label: "W", secondary_label: Some("@"), badge: None,
                        kind: SteamOskKeyKind::Character, compact_ime_face: false,
                    }, &colors, focused, false, None, false, s);
                });
                textures.finish(&mut out);
                let ink = |label: &str| {
                    out.shapes.iter().find_map(|s| match &s.shape {
                        egui::Shape::Text(t) if t.galley.text() == label => {
                            let mesh = t.galley.mesh_bounds.translate(t.pos.to_vec2());
                            assert!(mesh.is_positive() && s.clip_rect.contains_rect(mesh));
                            Some(mesh)
                        }
                        _ => None,
                    }).expect("complete dual legend")
                };
                let shifted = ink("@");
                let primary = ink("W");
                assert!(key.contains_rect(shifted) && key.contains_rect(primary));
                assert!(shifted.bottom() < primary.top());
            }
        }
    }

    #[test]
    fn w52_search_osk_narrow_back_cap_preserves_the_mapped_badge_and_caption() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(950.0, 640.0));
        let colors = OskSkinColors::default();
        for s in [1.0_f32, 1.25, 1.42, 1.5] {
            for (swapped, key, focused) in [
                (false, pos2(11.23, 15.37), false),
                (true, pos2(11.23, 520.25), true),
            ] {
                let key = Rect::from_min_size(key, vec2(27.0 * s, 40.0 * s));
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    paint_host_cap(ui.painter(), key, SteamOskHostKey {
                        label: "Back", secondary_label: None,
                        badge: Some(SteamGlyph::FaceBack), kind: SteamOskKeyKind::Modifier,
                        compact_ime_face: false,
                    }, &colors, focused, false, Some(GlyphFamily::Xbox), swapped, s);
                });
                textures.finish(&mut out);
                let expected = if swapped { "A" } else { "B" };
                let wrong = if swapped { "B" } else { "A" };
                assert!(out.shapes.iter().any(|s| has_text(&s.shape, expected)));
                assert!(!out.shapes.iter().any(|s| has_text(&s.shape, wrong)));
                assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                    if t.galley.text() == "Back" && key.contains_rect(s.clip_rect)
                        && s.clip_rect.contains_rect(t.galley.mesh_bounds.translate(t.pos.to_vec2())))));
            }
        }
    }

    #[test]
    fn host_cap_and_hint_paint_the_same_back_mapping_and_leave_keyboard_fallback() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let cap = Rect::from_min_size(pos2(100.0, 480.0), vec2(140.0, 44.0));
        let hint = Rect::from_min_size(pos2(100.0, 440.0), vec2(840.0, 28.0));
        let colors = OskSkinColors::default();
        assert_eq!(cap_colors(SteamOskKeyKind::Modifier, false, false, &colors).0, Color32::BLACK);
        assert_eq!(cap_colors(SteamOskKeyKind::Character, false, false, &colors).0, colors.key_idle);
        assert_eq!(cap_colors(SteamOskKeyKind::OneShotShift, false, false, &colors).0, SpOskPalette::SHELL);
        assert_eq!(cap_colors(SteamOskKeyKind::ToggleOn, false, false, &colors).0, colors.key_accent);
        for swapped in [false, true] {
            for hints in [false, true] {
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(viewport), ..Default::default() },
                    |ui| {
                        let p = ui.painter();
                        if hints {
                            assert!(!paint_host_hints(p, hint, &colors, None, swapped, None, "Cancel", 1.0));
                            assert!(!paint_host_hints(p, cap, &colors, Some(GlyphFamily::Xbox), swapped, None, "Cancel", 1.0));
                            assert!(paint_host_hints(p, hint, &colors, Some(GlyphFamily::Xbox), swapped, Some("Done"), "Cancel", 1.0));
                        } else {
                            paint_host_cap(p, cap, SteamOskHostKey {
                                label: "Hide", secondary_label: None,
                                badge: Some(SteamGlyph::FaceBack), kind: SteamOskKeyKind::Modifier, compact_ime_face: false,
                            }, &colors, false, false, Some(GlyphFamily::Xbox), swapped, 1.0);
                        }
                    },
                );
                textures.finish(&mut out);
                let expected = if swapped { "A" } else { "B" };
                let wrong = if swapped { "B" } else { "A" };
                assert!(out.shapes.iter().any(|shape| has_text(&shape.shape, expected)));
                assert!(!out.shapes.iter().any(|shape| has_text(&shape.shape, wrong)));
                if hints {
                    assert!(out.shapes.iter().any(|shape| has_text(&shape.shape, "Cancel")));
                    assert!(out.shapes.iter().any(|shape| has_text(&shape.shape, "X")));
                    assert!(out.shapes.iter().any(|shape| has_text(&shape.shape, "Y")));
                }
            }
        }
    }

    #[test]
    fn tb1d3_host_cap_shift_lock_oneshot_and_borderless_white_focus() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
        for family in [w::font_bold(12.0).family, w::font_medium(12.0).family, w::font_semibold(14.0).family] {
            fonts.families.insert(family, proportional.clone());
        }
        ctx.set_fonts(fonts);
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(1353.5, 761.5));
        let colors = OskSkinColors::default();
        let r_oneshot = Rect::from_min_size(pos2(38.0, 667.5), vec2(179.0, 44.0));
        let r_lock = Rect::from_min_size(pos2(240.0, 667.5), vec2(179.0, 44.0));
        let r_focus = Rect::from_min_size(pos2(526.0, 620.5), vec2(88.5, 44.0));
        let r_pick = Rect::from_min_size(pos2(1165.0, 620.5), vec2(150.0, 44.0));

        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            let p = ui.painter();
            paint_host_cap(p, r_oneshot, SteamOskHostKey {
                label: "Shift", secondary_label: None, badge: Some(SteamGlyph::Lt),
                kind: SteamOskKeyKind::OneShotShift, compact_ime_face: false,
            }, &colors, false, false, Some(GlyphFamily::Xbox), false, 1.0);
            paint_host_cap(p, r_lock, SteamOskHostKey {
                label: "ShiftLock", secondary_label: None, badge: Some(SteamGlyph::Lt),
                kind: SteamOskKeyKind::ToggleOn, compact_ime_face: false,
            }, &colors, false, false, Some(GlyphFamily::Xbox), false, 1.0);
            paint_host_cap(p, r_focus, SteamOskHostKey {
                label: "G", secondary_label: None, badge: None,
                kind: SteamOskKeyKind::Character, compact_ime_face: false,
            }, &colors, true, false, Some(GlyphFamily::Xbox), false, 1.0);
            paint_host_cap(p, r_pick, SteamOskHostKey {
                label: "Pick 1st", secondary_label: None, badge: Some(SteamGlyph::Rt),
                kind: SteamOskKeyKind::ToggleOn, compact_ime_face: false,
            }, &colors, false, false, Some(GlyphFamily::Xbox), false, 1.0);
        });
        textures.finish(&mut out);

        // One-shot Shift: #23262E fill, r=0
        assert!(out.shapes.iter().any(|s| matches!(
            &s.shape, egui::Shape::Rect(r) if r.rect == r_oneshot && r.fill == SpOskPalette::SHELL && r.corner_radius == egui::CornerRadius::ZERO
        )));
        // Shift Lock: #1A9FFF fill + #FFFFFF text
        assert!(out.shapes.iter().any(|s| matches!(
            &s.shape, egui::Shape::Rect(r) if r.rect == r_lock && r.fill == colors.key_accent && r.corner_radius == egui::CornerRadius::ZERO
        )));
        let text_color = |target: &str| {
            out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.job.text == target => Some(
                    t.override_text_color.unwrap_or_else(|| {
                        let c = t.galley.job.sections[0].format.color;
                        if c == Color32::PLACEHOLDER { t.fallback_color } else { c }
                    }),
                ),
                _ => None,
            })
        };
        assert_eq!(text_color("Shift"), Some(Color32::from_rgb(0x1a, 0x9f, 0xff)));
        assert_eq!(text_color("ShiftLock"), Some(Color32::WHITE));
        // Focused G: #FFFFFF fill, r=0, zero blue border stroke
        assert!(out.shapes.iter().any(|s| matches!(
            &s.shape, egui::Shape::Rect(r) if r.rect == r_focus && r.fill == Color32::WHITE && r.corner_radius == egui::CornerRadius::ZERO
        )));
        assert!(!out.shapes.iter().any(|s| matches!(
            &s.shape, egui::Shape::Rect(r) if r.rect == r_focus && r.stroke.width > 0.0
        )));
        // Pick 1st retains DARK_TEXT for WCAG parity
        assert_eq!(text_color("Pick 1st"), Some(SpOskPalette::DARK_TEXT));
    }

    #[test]
    fn w92_b7_host_cap_steamos_action_alignment_and_spacebar_centering() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let colors = OskSkinColors::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1353.5, 761.5));
        let r_tab = Rect::from_min_size(pos2(38.0, 574.0), vec2(89.5, 44.0));
        let r_bksp = Rect::from_min_size(pos2(1165.0, 527.0), vec2(150.0, 44.0));
        let r_space = Rect::from_min_size(pos2(254.0, 715.0), vec2(629.5, 44.0));
        let r_shift_l = Rect::from_min_size(pos2(38.0, 668.0), vec2(179.0, 44.0));
        let r_shift_r = Rect::from_min_size(pos2(1136.0, 668.0), vec2(179.0, 44.0));

        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter();
            paint_host_cap(p, r_tab, SteamOskHostKey {
                label: "Tab", secondary_label: None, badge: None,
                kind: SteamOskKeyKind::Modifier, compact_ime_face: false,
            }, &colors, false, false, Some(GlyphFamily::SteamDeck), false, 1.0);
            paint_host_cap(p, r_bksp, SteamOskHostKey {
                label: "Backspace", secondary_label: None, badge: Some(SteamGlyph::FaceX),
                kind: SteamOskKeyKind::Modifier, compact_ime_face: false,
            }, &colors, false, false, Some(GlyphFamily::SteamDeck), false, 1.0);
            paint_host_cap(p, r_space, SteamOskHostKey {
                label: "English (QWERTY)", secondary_label: None, badge: Some(SteamGlyph::FaceY),
                kind: SteamOskKeyKind::Character, compact_ime_face: false,
            }, &colors, false, false, Some(GlyphFamily::SteamDeck), false, 1.0);
            paint_host_cap(p, r_shift_l, SteamOskHostKey {
                label: "ShiftL", secondary_label: None, badge: Some(SteamGlyph::Lt),
                kind: SteamOskKeyKind::OneShotShift, compact_ime_face: false,
            }, &colors, false, false, Some(GlyphFamily::Xbox), false, 1.0);
            paint_host_cap(p, r_shift_r, SteamOskHostKey {
                label: "ShiftR", secondary_label: None, badge: Some(SteamGlyph::Lt),
                kind: SteamOskKeyKind::OneShotShift, compact_ime_face: false,
            }, &colors, false, false, Some(GlyphFamily::Xbox), false, 1.0);
        });
        textures.finish(&mut out);

        let text_rect = |target: &str| {
            out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.job.text == target => {
                    Some(Rect::from_min_size(t.pos, t.galley.size()))
                }
                _ => None,
            })
        };
        let tab = text_rect("Tab").expect("Tab label");
        assert!(tab.left() < r_tab.center().x && tab.bottom() > r_tab.center().y, "Tab bottom-left: {tab:?}");
        let bksp = text_rect("Backspace").expect("Backspace label");
        assert!(bksp.right() > r_bksp.center().x && bksp.bottom() > r_bksp.center().y, "Backspace bottom-right: {bksp:?}");
        let space = text_rect("English (QWERTY)").expect("Space caption");
        assert!((space.center().x - r_space.center().x).abs() < 2.0, "Space caption dead-centered: {space:?}");
        let sl = text_rect("ShiftL").expect("Left Shift label");
        let sr = text_rect("ShiftR").expect("Right Shift label");
        assert!(sl.left() < r_shift_l.center().x, "Left Shift bottom-left: {sl:?}");
        assert!(sr.right() > r_shift_r.center().x, "Right Shift bottom-right: {sr:?}");
    }

    #[test]
    fn w52_m28o_clipped_host_cap_never_escapes_panel_clip_and_fits_high_scale_modifiers() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
        for family in [w::font_bold(12.0).family, w::font_medium(12.0).family, w::font_semibold(14.0).family] {
            fonts.families.insert(family, proportional.clone());
        }
        ctx.set_fonts(fonts);
        let colors = OskSkinColors::default();

        // Part 1: partially clipped right-edge caps must never paint text past panel_clip.
        let screen = Rect::from_min_size(pos2(17.37, 11.23), vec2(800.0, 480.0));
        let panel_clip = Rect::from_min_size(pos2(17.37, 240.0), vec2(620.0, 200.0));
        let right_edge_caps = || [
            (Rect::from_min_size(pos2(570.0, 250.0), vec2(110.0, 44.0)), SteamOskHostKey {
                label: "Backspace", secondary_label: None, badge: Some(SteamGlyph::FaceX),
                kind: SteamOskKeyKind::Modifier, compact_ime_face: false,
            }),
            (Rect::from_min_size(pos2(570.0, 300.0), vec2(110.0, 44.0)), SteamOskHostKey {
                label: "Caps", secondary_label: None, badge: Some(SteamGlyph::L3),
                kind: SteamOskKeyKind::Modifier, compact_ime_face: false,
            }),
            (Rect::from_min_size(pos2(540.0, 350.0), vec2(160.0, 44.0)), SteamOskHostKey {
                label: "English (QWERTY)", secondary_label: None, badge: Some(SteamGlyph::FaceY),
                kind: SteamOskKeyKind::Character, compact_ime_face: false,
            }),
            (Rect::from_min_size(pos2(605.0, 400.0), vec2(60.0, 44.0)), SteamOskHostKey {
                label: "g", secondary_label: None, badge: None,
                kind: SteamOskKeyKind::Character, compact_ime_face: false,
            }),
        ];
        let mut clipped_out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(panel_clip);
            for (rect, cap) in right_edge_caps() {
                paint_host_cap(&p, rect, cap, &colors, false, false, Some(GlyphFamily::Xbox), false, 1.5);
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut clipped_out);
        assert!(!clipped_out.shapes.is_empty());
        assert!(clipped_out.shapes.iter().all(|s| panel_clip.expand(1e-3).contains_rect(s.clip_rect)));

        // Part 2: narrow high-scale modifier caps keep readable labels disjoint from their badges.
        let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 540.0));
        let r_caps = Rect::from_min_size(pos2(20.0, 300.0), vec2(52.0, 44.0));
        let r_bksp = Rect::from_min_size(pos2(100.0, 300.0), vec2(74.0, 44.0));
        let r_enter = Rect::from_min_size(pos2(200.0, 300.0), vec2(74.0, 44.0));
        let r_space = Rect::from_min_size(pos2(300.0, 300.0), vec2(180.0, 44.0));
        let mut narrow_out = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
            let p = ui.painter();
            for (rect, label, badge, kind) in [
                (r_caps, "Caps", SteamGlyph::L3, SteamOskKeyKind::Modifier),
                (r_bksp, "Backspace", SteamGlyph::FaceX, SteamOskKeyKind::Modifier),
                (r_enter, "Enter", SteamGlyph::Rt, SteamOskKeyKind::Modifier),
                (r_space, "English (QWERTY)", SteamGlyph::FaceY, SteamOskKeyKind::Character),
            ] {
                paint_host_cap(p, rect, SteamOskHostKey {
                    label, secondary_label: None, badge: Some(badge),
                    kind, compact_ime_face: false,
                }, &colors, false, false, Some(GlyphFamily::Xbox), false, 1.5);
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut narrow_out);
        for (label, rect, placement) in [
            ("Caps", r_caps, SteamOskActionPlacement::LeftModifier),
            ("Backspace", r_bksp, SteamOskActionPlacement::RightModifier),
            ("Enter", r_enter, SteamOskActionPlacement::RightModifier),
            ("English (QWERTY)", r_space, SteamOskActionPlacement::Spacebar),
        ] {
            let badge = steam_osk_badge_rect(rect, placement, 1.5);
            let shape = narrow_out.shapes.iter().find(|s| matches!(&s.shape,
                egui::Shape::Text(t) if t.galley.job.text == label)).expect("painted action label");
            assert!(rect.expand(1e-3).contains_rect(shape.clip_rect));
            assert!(!shape.clip_rect.intersect(badge).is_positive(), "{label} clip overlapped badge");
            let egui::Shape::Text(t) = &shape.shape else { unreachable!() };
            let mesh = t.galley.mesh_bounds.translate(t.pos.to_vec2());
            assert!(mesh.is_positive() && shape.clip_rect.intersect(mesh).is_positive(),
                "{label} must retain visible ink inside its clip");
        }
    }

    #[test]
    fn w52_m28o_extended_row_stays_inside_moved_fractional_screen_at_both_docks() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts.families.insert(w::font_medium(20.0).family, proportional);
        ctx.set_fonts(fonts);
        let screen = Rect::from_min_size(pos2(137.37, 23.25), vec2(480.1, 320.2));
        let variants = ['\u{00e0}', '\u{00e1}', '\u{00e2}', '\u{00e3}', '\u{00e4}', '\u{00e5}', '\u{00e6}', '\u{0101}'];
        let colors = OskSkinColors::default();
        for s in [1.25_f32, 1.42, 1.5] {
            for (first_key_row, anchor_y) in [(true, screen.top() + 8.0), (false, screen.bottom() - 52.0)] {
                let anchor = Rect::from_min_size(pos2(screen.right() - 42.0, anchor_y), vec2(42.0, 44.0));
                let mut layout = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    layout = Some(paint_extended_row(
                        ui.painter(), screen, anchor, &variants, 7, s, first_key_row, &colors,
                    ));
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let (row, cells) = layout.expect("extended row layout");
                assert_eq!(cells.len(), variants.len());
                assert!(screen.contains_rect(row));
                assert!(cells.iter().all(|c| c.is_positive() && row.contains_rect(*c)));
                assert!(cells.windows(2).all(|pair| pair[0].right() <= pair[1].left()));
                assert!(out.shapes.iter().all(|shape| row.expand(1e-3).contains_rect(shape.clip_rect)));
            }
        }
    }

    #[test]
    fn m48k_extended_row_hit_cells_keep_distinct_painted_ink_at_native_dpr() {
        let variants = ['à', 'á', 'â', 'ã', 'ä', 'å', 'æ', 'ā'];
        for scale in [1.0_f32, 1.42, 1.5] {
            for dock_top in [true, false] {
                let ctx = egui::Context::default();
                let mut fonts = egui::FontDefinitions::default();
                fonts.families.insert(w::font_medium(20.0).family,
                    fonts.families[&egui::FontFamily::Proportional].clone());
                ctx.set_fonts(fonts);
                let screen = Rect::from_min_size(pos2(13.25, 27.5), vec2(390.0, 640.0));
                let clip = screen.shrink(5.0);
                let anchor = Rect::from_min_size(pos2(clip.right() - 64.0,
                    if dock_top { clip.top() + 10.5 } else { clip.bottom() - 65.25 }),
                    vec2(54.0, 44.0));
                let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                let mut geometry = None;
                let mut out = ctx.run_ui(input, |ui| {
                    assert!((ui.ctx().pixels_per_point() - scale).abs() < 1e-5);
                    geometry = Some(paint_extended_row(&ui.painter().with_clip_rect(clip),
                        screen, anchor, &variants, 7, scale, dock_top, &OskSkinColors::default()));
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let (row, cells) = geometry.unwrap();
                assert!(clip.contains_rect(row));
                assert_eq!(cells.len(), variants.len());
                for (i, (cell, variant)) in cells.iter().zip(variants).enumerate() {
                    assert!(cell.is_positive() && row.contains_rect(*cell));
                    assert_eq!(cells.iter().filter(|c|c.contains(cell.center())).count(),1);
                    let label = variant.to_string();
                    let matching: Vec<_> = out.shapes.iter().filter_map(|p| {
                        let egui::Shape::Text(t) = &p.shape else { return None; };
                        (t.galley.text() == label).then_some((p.clip_rect,t))
                    }).collect();
                    assert_eq!(matching.len(),1,"{scale} {dock_top} {label}");
                    let (ink_clip,t) = matching[0];
                    assert_eq!(ink_clip,*cell);
                    let ink = t.galley.mesh_bounds.translate(t.pos.to_vec2());
                    assert!(!t.galley.elided && ink.is_positive() && cell.contains_rect(ink));
                    if let Some(next) = cells.get(i+1) {
                        assert!(cell.right() < next.left());
                        let between = pos2((cell.right() + next.left()) * 0.5, row.center().y);
                        assert!(!cells.iter().any(|c|c.contains(between)));
                    }
                }
            }
        }
    }

}


#[test]
fn w53_m51l_final_six_clusters_have_distinct_visible_labels_at_english_and_chinese_scale() {
    let ctx=egui::Context::default();
    let mut fonts=egui::FontDefinitions::empty();
    for (family,name,bytes) in [
        (egui::FontFamily::Proportional,"m51l-regular",&include_bytes!("../../../../../crates/ui/assets/fonts/Inter-Regular.ttf")[..]),
        (w::font_semibold(14.0).family,"m51l-semib",&include_bytes!("../../../../../crates/ui/assets/fonts/Inter-SemiBold.ttf")[..]),
    ] {
        fonts.font_data.insert(name.into(),std::sync::Arc::new(egui::FontData::from_static(bytes)));
        fonts.families.insert(family,vec![name.into()]);
    }
    ctx.set_fonts(fonts);
    ctx.add_glyph_rasterizer(egui::GlyphRasterizer::new("m51l-shared-scalar",|req|{
        let first=req.cluster.chars().next()?;
        if !matches!(first,'\u{1f44b}'|'\u{1f469}') {return None;}
        Some(egui::RasterizedGlyph{bitmap:egui::GlyphBitmap{
            image:egui::ColorImage::filled([6,8],Color32::RED),offset_px:vec2(0.0,-7.0),is_color:true},
            advance_px:req.font_size_px})
    }));
    let final_page=[
        ("\u{1f44b}\u{1f3fd}","Mid wave"),
        ("\u{1f469}\u{200d}\u{1f4bb}","Developer"),
        ("\u{1f44b}\u{1f3fb}","Light wave"),
        ("\u{1f44b}\u{1f3fc}","Light-mid"),
        ("\u{1f44b}\u{1f3fe}","Mid-dark"),
        ("\u{1f44b}\u{1f3ff}","Dark wave"),
    ];
    let mut textures=crate::test_textures::FrameTextures::default();
    for (width,scale,lang) in [(660.0,1.0,i18n::Lang::English),(390.0,1.5,i18n::Lang::SimplifiedChinese),
        (245.0,0.85,i18n::Lang::English),(660.0,1.25,i18n::Lang::SimplifiedChinese)] {
        let panel=Rect::from_min_size(pos2(19.0,13.0),vec2(width,230.0*scale));
        let grid=layout_emoji_panel(panel,8,scale);
        assert_eq!(grid.grid_slots.len(),24);
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(panel),..Default::default()},|ui|{
            for ((glyph,name),rect) in final_page.iter().zip(&grid.grid_slots) {
                paint_emoji_label_for_language(ui.painter(),*rect,glyph,name,scale,Color32::WHITE,lang);
            }
        });
        textures.finish(&mut out);
        let mut shown=std::collections::HashSet::new();
        for ((glyph,_),rect) in final_page.iter().zip(&grid.grid_slots) {
            let (label,compact)=joined_emoji_labels(glyph,lang).unwrap();
            let ink=out.shapes.iter().find_map(|s| match &s.shape{
                egui::Shape::Text(text) if s.clip_rect==*rect=>Some(text),_=>None
            }).expect("each last-page key retains an honest visible label");
            assert!(ink.galley.job.text==label || ink.galley.job.text==compact);
            assert!(rect.contains_rect(ink.galley.mesh_bounds.translate(ink.pos.to_vec2())));
            assert!(shown.insert(ink.galley.job.text.clone()),"no indistinguishable tint label");
        }
        for blank in &grid.grid_slots[final_page.len()..] {
            assert!(!out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(_))&&s.clip_rect==*blank),
                "blank final-page slot must not borrow a text label");
        }
    }
}
