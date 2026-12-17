//! Exact SteamOS Game Mode / Big Picture CSS design tokens extracted from
//! real `steamui/css/sp.css` and `steamui/css/virtualkeyboard.css`.
//!
//! SteamOS Game Mode uses a calibrated cool-neutral grey ramp (`#060a0e` through
//! `#b8bcbf`) rather than the desktop Steam client's navy `#1b2838` palette,
//! paired with crisp `#ffffff` focus surfaces (`#0e141b` ink) and compact
//! `2px`/`4px` corner radii.

#![allow(dead_code)]

use egui::epaint::Shadow;
use egui::{Color32, CornerRadius, Mesh, Painter, Rect, Stroke, Visuals, pos2};

/// Verified neutral-grey ramp, focus tokens, and accent colors from `sp.css`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SpPalette;

impl SpPalette {
    // -------------------------------------------------------------------------
    // Neutral-grey ramp: --color-greyneutral-1..12
    // -------------------------------------------------------------------------

    /// `--color-greyneutral-1`: `#060a0e` (deepest inset / backdrop floor).
    pub const GREYNEUTRAL_1: Color32 = Color32::from_rgb(0x06, 0x0a, 0x0e);
    /// `--color-greyneutral-2`: `#0e141b` (darkest chrome / ink on white focus).
    pub const GREYNEUTRAL_2: Color32 = Color32::from_rgb(0x0e, 0x14, 0x1b);
    /// `--color-greyneutral-3`: `#141a21` (primary Game Mode canvas).
    pub const GREYNEUTRAL_3: Color32 = Color32::from_rgb(0x14, 0x1a, 0x21);
    /// `--color-greyneutral-4`: `#171d25` (subtle alternating row / recess).
    pub const GREYNEUTRAL_4: Color32 = Color32::from_rgb(0x17, 0x1d, 0x25);
    /// `--color-greyneutral-5`: `#1d1f23` (weak widget fill).
    pub const GREYNEUTRAL_5: Color32 = Color32::from_rgb(0x1d, 0x1f, 0x23);
    /// `--color-greyneutral-6`: `#23262e` (elevated surface / drawer / OSK shell).
    pub const GREYNEUTRAL_6: Color32 = Color32::from_rgb(0x23, 0x26, 0x2e);
    /// `--color-greyneutral-7`: `#2d323d` (hovered / raised control surface).
    pub const GREYNEUTRAL_7: Color32 = Color32::from_rgb(0x2d, 0x32, 0x3d);
    /// `--color-greyneutral-8`: `#3d4450` (hairline border & gradient divider peak).
    pub const GREYNEUTRAL_8: Color32 = Color32::from_rgb(0x3d, 0x44, 0x50);
    /// `--color-greyneutral-9`: `#48505e` (emphasized border / secondary track).
    pub const GREYNEUTRAL_9: Color32 = Color32::from_rgb(0x48, 0x50, 0x5e);
    /// `--color-greyneutral-10`: `#67707b` (muted icon / disabled label).
    pub const GREYNEUTRAL_10: Color32 = Color32::from_rgb(0x67, 0x70, 0x7b);
    /// `--color-greyneutral-11`: `#8b929a` (secondary text).
    pub const GREYNEUTRAL_11: Color32 = Color32::from_rgb(0x8b, 0x92, 0x9a);
    /// `--color-greyneutral-12`: `#b8bcbf` (primary body text on dark surfaces).
    pub const GREYNEUTRAL_12: Color32 = Color32::from_rgb(0xb8, 0xbc, 0xbf);

    /// Ordered 12-stop neutral-grey ramp (`--color-greyneutral-1` at index 0
    /// through `--color-greyneutral-12` at index 11).
    pub const GREYNEUTRAL: [Color32; 12] = [
        Self::GREYNEUTRAL_1,
        Self::GREYNEUTRAL_2,
        Self::GREYNEUTRAL_3,
        Self::GREYNEUTRAL_4,
        Self::GREYNEUTRAL_5,
        Self::GREYNEUTRAL_6,
        Self::GREYNEUTRAL_7,
        Self::GREYNEUTRAL_8,
        Self::GREYNEUTRAL_9,
        Self::GREYNEUTRAL_10,
        Self::GREYNEUTRAL_11,
        Self::GREYNEUTRAL_12,
    ];

    /// Desktop Steam navy (`#1b2838`), kept here strictly as a sentinel so
    /// tests can assert Game Mode visuals never regress to desktop blue.
    pub const DESKTOP_NAVY_SENTINEL: Color32 = Color32::from_rgb(0x1b, 0x28, 0x38);

    // -------------------------------------------------------------------------
    // High-emphasis / Focus
    // -------------------------------------------------------------------------

    /// High-emphasis text and focused control fill (`#ffffff`).
    pub const FOCUS_BG: Color32 = Color32::from_rgb(0xff, 0xff, 0xff);
    /// High-emphasis white ink (`#ffffff`).
    pub const HIGH_EMPHASIS: Color32 = Color32::from_rgb(0xff, 0xff, 0xff);
    /// Ink color rendered on top of `#ffffff` focus surfaces (`#0e141b`).
    pub const FOCUS_INK: Color32 = Self::GREYNEUTRAL_2;

    // -------------------------------------------------------------------------
    // Accents & semantic status colors
    // -------------------------------------------------------------------------

    /// Primary Steam accent blue (`--color-blue-8`: `#1a9fff`).
    pub const BLUE_8: Color32 = Color32::from_rgb(0x1a, 0x9f, 0xff);
    /// Hover/link Steam accent blue (`--color-blue-9`: `#3b9eff`).
    pub const BLUE_9: Color32 = Color32::from_rgb(0x3b, 0x9e, 0xff);
    /// Highlight Steam accent blue (`--color-blue-10`: `#56abff`).
    pub const BLUE_10: Color32 = Color32::from_rgb(0x56, 0xab, 0xff);

    /// Play button & active status green (`#59bf40`).
    pub const PLAY_GREEN: Color32 = Color32::from_rgb(0x59, 0xbf, 0x40);
    /// Hovered Play button green (`#6cd153`).
    pub const PLAY_GREEN_HOVER: Color32 = Color32::from_rgb(0x6c, 0xd1, 0x53);
    /// High-contrast dark ink on Play green CTA (`#0b1a08`).
    pub const PLAY_GREEN_TEXT: Color32 = Color32::from_rgb(0x0b, 0x1a, 0x08);
    /// Store price / purchase green (`#5c7e10`).
    pub const STORE_GREEN: Color32 = Color32::from_rgb(0x5c, 0x7e, 0x10);
    /// Store price / purchase bright hover green (`#799905`).
    pub const STORE_GREEN_BRIGHT: Color32 = Color32::from_rgb(0x79, 0x99, 0x05);

    /// Friend online indicator (`#57cbde`).
    pub const FRIEND_ONLINE: Color32 = Color32::from_rgb(0x57, 0xcb, 0xde);
    /// Friend in-game indicator (`#90ba3c`).
    pub const FRIEND_IN_GAME: Color32 = Color32::from_rgb(0x90, 0xba, 0x3c);
    /// Friend offline indicator (`#898989`).
    pub const FRIEND_OFFLINE: Color32 = Color32::from_rgb(0x89, 0x89, 0x89);

    /// Warning / caution amber (`#ffc53d`).
    pub const AMBER: Color32 = Color32::from_rgb(0xff, 0xc5, 0x3d);
    /// Secondary bright amber / yellow (`#ffca16`).
    pub const AMBER_BRIGHT: Color32 = Color32::from_rgb(0xff, 0xca, 0x16);

    /// Crimson highlight (`#e93d82`).
    pub const CRIMSON: Color32 = Color32::from_rgb(0xe9, 0x3d, 0x82);
    /// Destructive / danger red (`#d94126`).
    pub const DANGER: Color32 = Color32::from_rgb(0xd9, 0x41, 0x26);

    // -------------------------------------------------------------------------
    // Stage 3 sp.css glass, footer, slider, settings focus & overlay tokens
    // -------------------------------------------------------------------------

    /// Radial glass viewport backdrop center stop (`rgb(44, 50, 61)`).
    pub const GLASS_RADIAL_CENTER: Color32 = Color32::from_rgb(44, 50, 61);
    /// Radial glass viewport backdrop outer edge stop (`rgb(21, 22, 22)`).
    pub const GLASS_RADIAL_EDGE: Color32 = Color32::from_rgb(21, 22, 22);

    /// Translucent `.BasicFooter` fill (`rgba(0, 0, 0, 0.55)`).
    pub const FOOTER_TRANSLUCENT_BG: Color32 = Color32::from_rgba_unmultiplied_const(0, 0, 0, 140);
    /// Opaque `.QuickAccessFooter` / high-contrast footer fill (`#000000`).
    pub const FOOTER_QAM_BG: Color32 = Color32::BLACK;
    /// Subtle `.BasicFooter` top border gradient peak (`rgba(255, 255, 255, 0.05)`).
    pub const FOOTER_HAIRLINE_PEAK: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 13);

    /// `.SliderTrack` unfilled bar color (`rgba(255, 255, 255, 0.15)`).
    pub const SLIDER_TRACK_UNFILLED: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 38);
    /// `.SliderTrack` focused vertical-line handle (`#99d4ff`).
    pub const SLIDER_HANDLE_FOCUSED: Color32 = Color32::from_rgb(0x99, 0xd4, 0xff);

    /// `ItemFocusAnim-darkGreySettings` focused row end color (`#383a41`).
    pub const SETTINGS_FOCUS_END: Color32 = Color32::from_rgb(0x38, 0x3a, 0x41);

    /// Translucent top header glass fill (`#0e141b` at 90% alpha).
    pub const HEADER_GLASS_BG: Color32 = Color32::from_rgba_unmultiplied_const(0x0e, 0x14, 0x1b, 0xe6);
    /// Dimmed modal backdrop scrim (`#060a0e` at 72% alpha).
    pub const MODAL_SCRIM_BG: Color32 = Color32::from_rgba_unmultiplied_const(0x06, 0x0a, 0x0e, 0xb8);
    /// Soft ice-blue outer focus halo (`#1a9fff` at ~69% alpha).
    pub const FOCUS_RING_HALO: Color32 = Color32::from_rgba_unmultiplied_const(0x1a, 0x9f, 0xff, 0xb0);
    /// Translucent selection fill for lists and inputs (`#1a9fff` at ~28% alpha).
    pub const SELECTION_FILL: Color32 = Color32::from_rgba_unmultiplied_const(0x1a, 0x9f, 0xff, 0x47);
    /// Home hero gradient scrim top stop (`#141a21` at ~15% alpha).
    pub const HERO_SCRIM_TOP: Color32 = Color32::from_rgba_unmultiplied_const(0x14, 0x1a, 0x21, 0x26);
    /// Home hero gradient scrim mid stop (`#141a21` at ~60% alpha).
    pub const HERO_SCRIM_MID: Color32 = Color32::from_rgba_unmultiplied_const(0x14, 0x1a, 0x21, 0x99);
    /// Game detail hero gradient scrim top stop (`#141a21` at ~20% alpha).
    pub const DETAIL_HERO_SCRIM_TOP: Color32 = Color32::from_rgba_unmultiplied_const(0x14, 0x1a, 0x21, 0x33);

    // -------------------------------------------------------------------------
    // Canonical virtualkeyboard.css OSK tokens
    // -------------------------------------------------------------------------

    /// OSK outer shell background (`--background-color`: `#23262e`).
    pub const OSK_SHELL_BG: Color32 = Color32::from_rgb(0x23, 0x26, 0x2e);
    /// OSK standard alphanumeric key & spacebar background (`--key-background-color`: `#0e141b`).
    pub const OSK_KEY_BG: Color32 = Color32::from_rgb(0x0e, 0x14, 0x1b);
    /// OSK modifier / action key background (`--key-shift/caps/enter-background-color`: `#000000`).
    pub const OSK_MODIFIER_BG: Color32 = Color32::BLACK;
    /// OSK one-shot shift/modifier toggle background (`rgba(10, 70, 73, 0.439)`).
    pub const OSK_ONESHOT_BG: Color32 = Color32::from_rgba_unmultiplied_const(10, 70, 73, 112);

    /// Look up a 1-indexed neutral-grey stop (`1..=12`), clamping out-of-range
    /// indices to the nearest endpoint.
    #[inline]
    pub const fn greyneutral(stop: u8) -> Color32 {
        let idx = if stop <= 1 {
            0
        } else if stop >= 12 {
            11
        } else {
            (stop - 1) as usize
        };
        Self::GREYNEUTRAL[idx]
    }
}

/// Verified on-screen keyboard colors from `virtualkeyboard.css`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SpOskPalette;

impl SpOskPalette {
    /// OSK outer shell background (`#23262e`).
    pub const SHELL: Color32 = SpPalette::OSK_SHELL_BG;
    /// Standard alphanumeric key cap (`#0e141b`).
    pub const NORMAL_KEY: Color32 = SpPalette::OSK_KEY_BG;
    /// Modifier / action key cap (`#000000`).
    pub const MODIFIER_KEY: Color32 = SpPalette::OSK_MODIFIER_BG;
    /// One-shot shift/modifier key cap (`rgba(10, 70, 73, 0.439)`).
    pub const ONESHOT_KEY: Color32 = SpPalette::OSK_ONESHOT_BG;
    /// Focused key cap background (`#ffffff`).
    pub const FOCUSED_KEY: Color32 = SpPalette::FOCUS_BG;
    /// Ink color on focused key cap (`#0e141b`).
    pub const FOCUSED_KEY_INK: Color32 = SpPalette::FOCUS_INK;
    /// Active toggle key cap (Shift / Caps / Sym active, `#1a9fff`).
    pub const ACTIVE_TOGGLE: Color32 = SpPalette::BLUE_8;
    /// Standard key glyph ink (`#ffffff`).
    pub const KEY_INK: Color32 = SpPalette::HIGH_EMPHASIS;
}

/// Verified `sp.css` typography scale (`--text-size-1..9` + clock display).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SpTypography;

impl SpTypography {
    pub const TEXT_SIZE_1: f32 = 11.0;
    pub const TEXT_SIZE_2: f32 = 12.0;
    pub const TEXT_SIZE_3: f32 = 13.0;
    pub const TEXT_SIZE_4: f32 = 15.0;
    pub const TEXT_SIZE_5: f32 = 18.0;
    pub const TEXT_SIZE_6: f32 = 22.0;
    pub const TEXT_SIZE_7: f32 = 24.0;
    pub const TEXT_SIZE_8: f32 = 28.0;
    pub const TEXT_SIZE_9: f32 = 36.0;
    /// Top-bar / lock-screen large clock size (`48px`).
    pub const CLOCK: f32 = 48.0;

    /// Ordered `--text-size-1..9` scale in logical pixels.
    pub const SCALE: [f32; 9] = [
        Self::TEXT_SIZE_1,
        Self::TEXT_SIZE_2,
        Self::TEXT_SIZE_3,
        Self::TEXT_SIZE_4,
        Self::TEXT_SIZE_5,
        Self::TEXT_SIZE_6,
        Self::TEXT_SIZE_7,
        Self::TEXT_SIZE_8,
        Self::TEXT_SIZE_9,
    ];
}

/// Verified `sp.css` spacing scale (`--spacing-0..9`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SpSpacing;

impl SpSpacing {
    pub const SPACING_0: f32 = 0.0;
    pub const SPACING_1: f32 = 4.0;
    pub const SPACING_2: f32 = 8.0;
    pub const SPACING_3: f32 = 12.0;
    pub const SPACING_4: f32 = 16.0;
    pub const SPACING_5: f32 = 24.0;
    pub const SPACING_6: f32 = 32.0;
    pub const SPACING_7: f32 = 40.0;
    pub const SPACING_8: f32 = 48.0;
    pub const SPACING_9: f32 = 64.0;

    /// Ordered `--spacing-0..9` scale in logical pixels.
    pub const SCALE: [f32; 10] = [
        Self::SPACING_0,
        Self::SPACING_1,
        Self::SPACING_2,
        Self::SPACING_3,
        Self::SPACING_4,
        Self::SPACING_5,
        Self::SPACING_6,
        Self::SPACING_7,
        Self::SPACING_8,
        Self::SPACING_9,
    ];
}

/// Verified `sp.css` border-radius tokens.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SpRadii;

impl SpRadii {
    pub const NONE: f32 = 0.0;
    pub const SM: f32 = 2.0;
    pub const MD: f32 = 4.0;
    pub const LG: f32 = 8.0;
    pub const FULL: f32 = 9999.0;

    #[inline]
    pub const fn none_corner() -> CornerRadius {
        CornerRadius::ZERO
    }

    #[inline]
    pub const fn sm_corner() -> CornerRadius {
        CornerRadius::same(2)
    }

    #[inline]
    pub const fn md_corner() -> CornerRadius {
        CornerRadius::same(4)
    }

    #[inline]
    pub const fn lg_corner() -> CornerRadius {
        CornerRadius::same(8)
    }

    #[inline]
    pub const fn full_corner() -> CornerRadius {
        CornerRadius::same(u8::MAX)
    }
}

/// Verified SteamOS Game Mode chrome layout metrics from `sp.css`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SpChromeMetrics;

impl SpChromeMetrics {
    /// Top header bar height (`56px`).
    pub const TOP_BAR_HEIGHT: f32 = 56.0;

    /// Left Steam Menu drawer width (`320px`).
    pub const LEFT_MENU_WIDTH: f32 = 320.0;
    /// Left Steam Menu item row height (`48px`).
    pub const LEFT_MENU_ROW_HEIGHT: f32 = 48.0;
    /// Left Steam Menu item icon size (`20px`).
    pub const LEFT_MENU_ICON_SIZE: f32 = 20.0;
    /// Left Steam Menu item font size (`18px`, `--text-size-5`).
    pub const LEFT_MENU_FONT_SIZE: f32 = SpTypography::TEXT_SIZE_5;

    /// Right Quick Access Menu total width (`380px` = `332px` content + `48px` rail).
    pub const QAM_WIDTH: f32 = 380.0;
    /// Right Quick Access Menu content column width (`332px`).
    pub const QAM_CONTENT_WIDTH: f32 = 332.0;
    /// Right Quick Access Menu icon rail width (`48px`).
    pub const QAM_RAIL_WIDTH: f32 = 48.0;
    /// Right Quick Access Menu rail tab height (`64px`).
    pub const QAM_TAB_HEIGHT: f32 = 64.0;

    /// Bottom controller-glyph footer height (`48px`).
    pub const BOTTOM_FOOTER_HEIGHT: f32 = 48.0;

    /// Settings left category rail width (`280px`).
    pub const SETTINGS_LEFT_RAIL_WIDTH: f32 = 280.0;
    /// Settings right content column max width (`1100px`).
    pub const SETTINGS_RIGHT_MAX_WIDTH: f32 = 1100.0;

    /// Horizontal gradient divider height (`.epKcT3YIMkAfZsebmsrdl`, `2px`).
    pub const DIVIDER_HEIGHT: f32 = 2.0;
}

/// Build an `egui::Visuals` calibrated to the real SteamOS Game Mode `sp.css`
/// neutral-grey ramp (strictly NOT the desktop `#1b2838` navy palette), with
/// `2px`/`4px` radii and crisp white focus treatment.
pub fn build_steam_game_mode_visuals() -> Visuals {
    let mut v = Visuals::dark();
    v.dark_mode = true;

    // Core canvas & elevated surfaces
    v.panel_fill = SpPalette::GREYNEUTRAL_3;
    v.window_fill = SpPalette::GREYNEUTRAL_6;
    v.extreme_bg_color = SpPalette::GREYNEUTRAL_1;
    v.faint_bg_color = SpPalette::GREYNEUTRAL_4;
    v.code_bg_color = SpPalette::GREYNEUTRAL_2;

    // Typography & links
    v.override_text_color = Some(SpPalette::GREYNEUTRAL_12);
    v.hyperlink_color = SpPalette::BLUE_9;

    // Crisp 2px/4px radii & neutral-grey borders
    v.window_corner_radius = SpRadii::md_corner();
    v.menu_corner_radius = SpRadii::sm_corner();
    v.window_stroke = Stroke::new(1.0, SpPalette::GREYNEUTRAL_8);
    v.window_shadow = Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: Color32::from_black_alpha(180),
    };
    v.popup_shadow = Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(160),
    };

    // Selection & caret
    v.selection.bg_fill = SpPalette::BLUE_8;
    v.selection.stroke = Stroke::new(1.0, SpPalette::FOCUS_BG);
    v.text_cursor.stroke = Stroke::new(2.0, SpPalette::BLUE_8);

    // Widget states: 2px corners for controls, 4px for open popups, crisp
    // `#ffffff` focus ring on hover and `#ffffff` fill + `#0e141b` ink on active.
    let sm = SpRadii::sm_corner();
    let md = SpRadii::md_corner();
    let w = &mut v.widgets;

    w.noninteractive.bg_fill = SpPalette::GREYNEUTRAL_3;
    w.noninteractive.weak_bg_fill = SpPalette::GREYNEUTRAL_3;
    w.noninteractive.bg_stroke = Stroke::new(1.0, SpPalette::GREYNEUTRAL_8);
    w.noninteractive.fg_stroke = Stroke::new(1.0, SpPalette::GREYNEUTRAL_11);
    w.noninteractive.corner_radius = sm;
    w.noninteractive.expansion = 0.0;

    w.inactive.bg_fill = SpPalette::GREYNEUTRAL_6;
    w.inactive.weak_bg_fill = SpPalette::GREYNEUTRAL_5;
    w.inactive.bg_stroke = Stroke::new(1.0, SpPalette::GREYNEUTRAL_8);
    w.inactive.fg_stroke = Stroke::new(1.0, SpPalette::GREYNEUTRAL_12);
    w.inactive.corner_radius = sm;
    w.inactive.expansion = 0.0;

    w.hovered.bg_fill = SpPalette::GREYNEUTRAL_7;
    w.hovered.weak_bg_fill = SpPalette::GREYNEUTRAL_7;
    w.hovered.bg_stroke = Stroke::new(1.5, SpPalette::FOCUS_BG);
    w.hovered.fg_stroke = Stroke::new(1.5, SpPalette::FOCUS_BG);
    w.hovered.corner_radius = sm;
    w.hovered.expansion = 0.0;

    w.active.bg_fill = SpPalette::FOCUS_BG;
    w.active.weak_bg_fill = SpPalette::FOCUS_BG;
    w.active.bg_stroke = Stroke::new(2.0, SpPalette::FOCUS_BG);
    w.active.fg_stroke = Stroke::new(2.0, SpPalette::FOCUS_INK);
    w.active.corner_radius = sm;
    w.active.expansion = 0.0;

    w.open.bg_fill = SpPalette::GREYNEUTRAL_7;
    w.open.weak_bg_fill = SpPalette::GREYNEUTRAL_6;
    w.open.bg_stroke = Stroke::new(1.0, SpPalette::BLUE_8);
    w.open.fg_stroke = Stroke::new(1.5, SpPalette::FOCUS_BG);
    w.open.corner_radius = md;
    w.open.expansion = 0.0;

    v
}

/// Paint the SteamOS Game Mode 2px horizontal gradient divider
/// (`.epKcT3YIMkAfZsebmsrdl`), fading `transparent -> #3d4450 -> transparent`.
///
/// If `rect` is taller than `2px`, the 2px hairline is centered vertically
/// inside `rect`. Non-positive or non-finite rects are ignored safely.
pub fn paint_steam_gradient_divider(painter: &Painter, rect: Rect) {
    if !rect.is_positive()
        || !rect.min.x.is_finite()
        || !rect.min.y.is_finite()
        || !rect.max.x.is_finite()
        || !rect.max.y.is_finite()
    {
        return;
    }

    let h = rect.height().min(SpChromeMetrics::DIVIDER_HEIGHT);
    let cy = rect.center().y;
    let top = cy - h * 0.5;
    let bottom = cy + h * 0.5;
    let left = rect.left();
    let mid = rect.center().x;
    let right = rect.right();

    // `Color32` is premultiplied alpha, so interpolating between
    // `Color32::TRANSPARENT` (0, 0, 0, 0) and `#3d4450` (61, 68, 80, 255)
    // yields exact `#3d4450` at alpha `t` with no dark fringing.
    let edge = Color32::TRANSPARENT;
    let peak = SpPalette::GREYNEUTRAL_8;

    let mut mesh = Mesh::default();
    mesh.colored_vertex(pos2(left, top), edge);      // 0
    mesh.colored_vertex(pos2(mid, top), peak);       // 1
    mesh.colored_vertex(pos2(right, top), edge);     // 2
    mesh.colored_vertex(pos2(left, bottom), edge);   // 3
    mesh.colored_vertex(pos2(mid, bottom), peak);    // 4
    mesh.colored_vertex(pos2(right, bottom), edge);  // 5

    // Left fade: transparent -> #3d4450
    mesh.add_triangle(0, 1, 4);
    mesh.add_triangle(0, 4, 3);
    // Right fade: #3d4450 -> transparent
    mesh.add_triangle(1, 2, 5);
    mesh.add_triangle(1, 5, 4);

    painter.add(mesh);
}

/// WCAG 2.1 relative luminance for an opaque sRGB `Color32`.
pub fn relative_luminance(color: Color32) -> f64 {
    fn channel(c: u8) -> f64 {
        let s = f64::from(c) / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(color.r()) + 0.7152 * channel(color.g()) + 0.0722 * channel(color.b())
}

/// WCAG 2.1 contrast ratio between two opaque colors (always in `[1.0, 21.0]`).
pub fn wcag_contrast_ratio(a: Color32, b: Color32) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_hex(c: Color32) -> u32 {
        (u32::from(c.r()) << 16) | (u32::from(c.g()) << 8) | u32::from(c.b())
    }

    #[test]
    fn greyneutral_ramp_matches_verified_sp_css_hex_values() {
        let expected: [u32; 12] = [
            0x060a0e,
            0x0e141b,
            0x141a21,
            0x171d25,
            0x1d1f23,
            0x23262e,
            0x2d323d,
            0x3d4450,
            0x48505e,
            0x67707b,
            0x8b929a,
            0xb8bcbf,
        ];

        assert_eq!(SpPalette::GREYNEUTRAL.len(), 12);
        for (idx, &hex) in expected.iter().enumerate() {
            let stop = (idx + 1) as u8;
            let color = SpPalette::GREYNEUTRAL[idx];
            assert_eq!(
                to_hex(color),
                hex,
                "mismatch at --color-greyneutral-{stop}"
            );
            assert_eq!(color.a(), 255, "greyneutral-{stop} must be opaque");
            assert_eq!(SpPalette::greyneutral(stop), color);
        }

        // Clamping behavior at bounds
        assert_eq!(SpPalette::greyneutral(0), SpPalette::GREYNEUTRAL_1);
        assert_eq!(SpPalette::greyneutral(99), SpPalette::GREYNEUTRAL_12);

        // Luminance must strictly increase from stop 1 to stop 12
        for pair in SpPalette::GREYNEUTRAL.windows(2) {
            assert!(
                relative_luminance(pair[0]) < relative_luminance(pair[1]),
                "greyneutral ramp must be strictly monotonic in luminance"
            );
        }
    }

    #[test]
    fn accent_and_osk_tokens_match_verified_css_hex_values() {
        assert_eq!(to_hex(SpPalette::FOCUS_BG), 0xffffff);
        assert_eq!(to_hex(SpPalette::FOCUS_INK), 0x0e141b);
        assert_eq!(to_hex(SpPalette::BLUE_8), 0x1a9fff);
        assert_eq!(to_hex(SpPalette::BLUE_9), 0x3b9eff);
        assert_eq!(to_hex(SpPalette::BLUE_10), 0x56abff);
        assert_eq!(to_hex(SpPalette::PLAY_GREEN), 0x59bf40);
        assert_eq!(to_hex(SpPalette::STORE_GREEN), 0x5c7e10);
        assert_eq!(to_hex(SpPalette::STORE_GREEN_BRIGHT), 0x799905);
        assert_eq!(to_hex(SpPalette::FRIEND_ONLINE), 0x57cbde);
        assert_eq!(to_hex(SpPalette::FRIEND_IN_GAME), 0x90ba3c);
        assert_eq!(to_hex(SpPalette::FRIEND_OFFLINE), 0x898989);
        assert_eq!(to_hex(SpPalette::AMBER), 0xffc53d);
        assert_eq!(to_hex(SpPalette::AMBER_BRIGHT), 0xffca16);
        assert_eq!(to_hex(SpPalette::CRIMSON), 0xe93d82);
        assert_eq!(to_hex(SpPalette::DANGER), 0xd94126);

        assert_eq!(to_hex(SpOskPalette::SHELL), 0x23262e);
        assert_eq!(to_hex(SpOskPalette::NORMAL_KEY), 0x0e141b);
        assert_eq!(to_hex(SpOskPalette::MODIFIER_KEY), 0x000000);
        assert_eq!(SpOskPalette::ONESHOT_KEY, SpPalette::OSK_ONESHOT_BG);
        assert_eq!(to_hex(SpOskPalette::FOCUSED_KEY), 0xffffff);
        assert_eq!(to_hex(SpOskPalette::FOCUSED_KEY_INK), 0x0e141b);
        assert_eq!(to_hex(SpOskPalette::ACTIVE_TOGGLE), 0x1a9fff);
    }

    #[test]
    fn contract_b1_sp_css_and_virtualkeyboard_tokens_exact() {
        assert_eq!(SpPalette::GLASS_RADIAL_CENTER, Color32::from_rgb(44, 50, 61));
        assert_eq!(SpPalette::GLASS_RADIAL_EDGE, Color32::from_rgb(21, 22, 22));
        assert_eq!(
            SpPalette::FOOTER_TRANSLUCENT_BG,
            Color32::from_rgba_unmultiplied(0, 0, 0, 140)
        );
        assert_eq!(SpPalette::FOOTER_QAM_BG, Color32::BLACK);
        assert_eq!(
            SpPalette::SLIDER_TRACK_UNFILLED,
            Color32::from_rgba_unmultiplied(255, 255, 255, 38)
        );
        assert_eq!(SpPalette::SLIDER_HANDLE_FOCUSED, Color32::from_rgb(0x99, 0xd4, 0xff));
        assert_eq!(SpPalette::SETTINGS_FOCUS_END, Color32::from_rgb(0x38, 0x3a, 0x41));
        assert_eq!(SpPalette::OSK_SHELL_BG, Color32::from_rgb(0x23, 0x26, 0x2e));
        assert_eq!(SpPalette::OSK_KEY_BG, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(SpPalette::OSK_MODIFIER_BG, Color32::BLACK);
        assert_eq!(
            SpPalette::OSK_ONESHOT_BG,
            Color32::from_rgba_unmultiplied(10, 70, 73, 112)
        );

        // OSK tokens stay strictly aligned with neutral-grey ramp & SpOskPalette.
        assert_eq!(SpPalette::OSK_SHELL_BG, SpPalette::GREYNEUTRAL_6);
        assert_eq!(SpPalette::OSK_KEY_BG, SpPalette::GREYNEUTRAL_2);
        assert_eq!(SpPalette::OSK_SHELL_BG, SpOskPalette::SHELL);
        assert_eq!(SpPalette::OSK_KEY_BG, SpOskPalette::NORMAL_KEY);
        assert_eq!(SpPalette::OSK_MODIFIER_BG, SpOskPalette::MODIFIER_KEY);
    }

    #[test]
    fn scale_radii_and_chrome_metrics_match_verified_sp_css() {
        assert_eq!(
            SpTypography::SCALE,
            [11.0, 12.0, 13.0, 15.0, 18.0, 22.0, 24.0, 28.0, 36.0]
        );
        assert_eq!(SpTypography::CLOCK, 48.0);

        assert_eq!(
            SpSpacing::SCALE,
            [0.0, 4.0, 8.0, 12.0, 16.0, 24.0, 32.0, 40.0, 48.0, 64.0]
        );

        assert_eq!(SpRadii::NONE, 0.0);
        assert_eq!(SpRadii::SM, 2.0);
        assert_eq!(SpRadii::MD, 4.0);
        assert_eq!(SpRadii::LG, 8.0);
        assert_eq!(SpRadii::FULL, 9999.0);

        assert_eq!(SpChromeMetrics::TOP_BAR_HEIGHT, 56.0);
        assert_eq!(SpChromeMetrics::LEFT_MENU_WIDTH, 320.0);
        assert_eq!(SpChromeMetrics::LEFT_MENU_ROW_HEIGHT, 48.0);
        assert_eq!(SpChromeMetrics::LEFT_MENU_ICON_SIZE, 20.0);
        assert_eq!(SpChromeMetrics::LEFT_MENU_FONT_SIZE, 18.0);
        assert_eq!(
            SpChromeMetrics::QAM_CONTENT_WIDTH + SpChromeMetrics::QAM_RAIL_WIDTH,
            SpChromeMetrics::QAM_WIDTH
        );
        assert_eq!(SpChromeMetrics::QAM_WIDTH, 380.0);
        assert_eq!(SpChromeMetrics::QAM_TAB_HEIGHT, 64.0);
        assert_eq!(SpChromeMetrics::BOTTOM_FOOTER_HEIGHT, 48.0);
        assert_eq!(SpChromeMetrics::SETTINGS_LEFT_RAIL_WIDTH, 280.0);
        assert_eq!(SpChromeMetrics::SETTINGS_RIGHT_MAX_WIDTH, 1100.0);
        assert_eq!(SpChromeMetrics::DIVIDER_HEIGHT, 2.0);
    }

    #[test]
    fn wcag_2_1_contrast_ratios_match_expected_thresholds() {
        // Focus ink (#0e141b) on white focus surface (#ffffff): ~18.51:1 (>= 15:1)
        let focus_ratio = wcag_contrast_ratio(SpPalette::FOCUS_INK, SpPalette::FOCUS_BG);
        assert!(
            focus_ratio >= 15.0,
            "expected #0e141b on #ffffff >= 15:1, got {focus_ratio:.2}:1"
        );

        // Primary body text (#b8bcbf) on canvas (#141a21): ~9.16:1 (>= 7:1 WCAG AAA)
        let body_ratio = wcag_contrast_ratio(SpPalette::GREYNEUTRAL_12, SpPalette::GREYNEUTRAL_3);
        assert!(
            body_ratio >= 7.0,
            "expected #b8bcbf on #141a21 >= 7:1, got {body_ratio:.2}:1"
        );

        // White (#ffffff) on Blue8 (#1a9fff): ~2.82:1; dark ink (#0e141b) achieves ~6.56:1 (AA)
        let white_on_blue = wcag_contrast_ratio(SpPalette::HIGH_EMPHASIS, SpPalette::BLUE_8);
        assert!(
            (2.80..2.85).contains(&white_on_blue),
            "expected #ffffff on #1a9fff ~2.82:1, got {white_on_blue:.3}:1"
        );
        let dark_on_blue = wcag_contrast_ratio(SpPalette::FOCUS_INK, SpPalette::BLUE_8);
        assert!(
            dark_on_blue >= 4.5,
            "expected #0e141b on #1a9fff >= 4.5:1, got {dark_on_blue:.2}:1"
        );

        // White (#ffffff) on Play Green (#59bf40): ~2.35:1; dark ink (#0e141b) achieves ~7.89:1 (AAA)
        let white_on_green = wcag_contrast_ratio(SpPalette::HIGH_EMPHASIS, SpPalette::PLAY_GREEN);
        assert!(
            (2.30..2.40).contains(&white_on_green),
            "expected #ffffff on #59bf40 ~2.35:1, got {white_on_green:.3}:1"
        );
        let dark_on_green = wcag_contrast_ratio(SpPalette::FOCUS_INK, SpPalette::PLAY_GREEN);
        assert!(
            dark_on_green >= 7.0,
            "expected #0e141b on #59bf40 >= 7:1, got {dark_on_green:.2}:1"
        );

        // Secondary text (#8b929a) on canvas (#141a21) and elevated surface (#23262e): >= 4.5:1 (AA)
        assert!(wcag_contrast_ratio(SpPalette::GREYNEUTRAL_11, SpPalette::GREYNEUTRAL_3) >= 4.5);
        assert!(wcag_contrast_ratio(SpPalette::GREYNEUTRAL_11, SpPalette::GREYNEUTRAL_6) >= 4.5);
        // Primary body text (#b8bcbf) on elevated surface (#23262e): >= 4.5:1 (AA/AAA)
        assert!(wcag_contrast_ratio(SpPalette::GREYNEUTRAL_12, SpPalette::GREYNEUTRAL_6) >= 4.5);
        // Interactive accents (#1a9fff, #59bf40) on dark surfaces (#141a21, #23262e): >= 3.0:1 UI contrast
        assert!(wcag_contrast_ratio(SpPalette::BLUE_8, SpPalette::GREYNEUTRAL_3) >= 3.0);
        assert!(wcag_contrast_ratio(SpPalette::BLUE_8, SpPalette::GREYNEUTRAL_6) >= 3.0);
        assert!(wcag_contrast_ratio(SpPalette::PLAY_GREEN, SpPalette::GREYNEUTRAL_3) >= 3.0);
        assert!(wcag_contrast_ratio(SpPalette::PLAY_GREEN, SpPalette::GREYNEUTRAL_6) >= 3.0);
    }

    #[test]
    fn build_steam_game_mode_visuals_preserves_dark_mode_invariants() {
        let v = build_steam_game_mode_visuals();

        assert!(v.dark_mode, "Game Mode visuals must be dark mode");
        assert_eq!(v.panel_fill, SpPalette::GREYNEUTRAL_3);
        assert_eq!(v.window_fill, SpPalette::GREYNEUTRAL_6);
        assert_eq!(v.extreme_bg_color, SpPalette::GREYNEUTRAL_1);
        assert_eq!(v.faint_bg_color, SpPalette::GREYNEUTRAL_4);
        assert_eq!(v.override_text_color, Some(SpPalette::GREYNEUTRAL_12));
        assert_eq!(v.hyperlink_color, SpPalette::BLUE_9);
        assert_eq!(v.window_corner_radius, CornerRadius::same(4));
        assert_eq!(v.menu_corner_radius, CornerRadius::same(2));
        assert_eq!(v.widgets.inactive.corner_radius, CornerRadius::same(2));
        assert_eq!(v.widgets.hovered.corner_radius, CornerRadius::same(2));
        assert_eq!(v.widgets.active.corner_radius, CornerRadius::same(2));
        assert_eq!(v.widgets.open.corner_radius, CornerRadius::same(4));

        // Crisp SteamOS focus treatment
        assert_eq!(v.widgets.hovered.bg_stroke.color, SpPalette::FOCUS_BG);
        assert_eq!(v.widgets.active.bg_fill, SpPalette::FOCUS_BG);
        assert_eq!(v.widgets.active.fg_stroke.color, SpPalette::FOCUS_INK);

        // Never regress to desktop Steam navy (#1b2838)
        for fill in [
            v.panel_fill,
            v.window_fill,
            v.extreme_bg_color,
            v.faint_bg_color,
            v.code_bg_color,
            v.widgets.noninteractive.bg_fill,
            v.widgets.inactive.bg_fill,
            v.widgets.hovered.bg_fill,
            v.widgets.active.bg_fill,
            v.widgets.open.bg_fill,
        ] {
            assert_ne!(
                fill,
                SpPalette::DESKTOP_NAVY_SENTINEL,
                "Game Mode visuals must not use desktop Steam #1b2838"
            );
        }

        // Verify dark-surface text contrast invariant
        let text = v.override_text_color.expect("override text color set");
        assert!(wcag_contrast_ratio(text, v.panel_fill) >= 7.0);
        assert!(
            wcag_contrast_ratio(v.widgets.active.fg_stroke.color, v.widgets.active.bg_fill) >= 15.0
        );
    }

    #[test]
    fn gradient_divider_emits_two_quad_fade_mesh_and_ignores_degenerate_rects() {
        let ctx = egui::Context::default();
        let output = ctx.run_ui(Default::default(), |ui| {
            let painter = ui.painter();
            paint_steam_gradient_divider(
                painter,
                Rect::from_min_size(pos2(10.0, 20.0), egui::vec2(200.0, 12.0)),
            );
            // Degenerate rects must emit nothing
            paint_steam_gradient_divider(
                painter,
                Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(0.0, 2.0)),
            );
        });

        let meshes: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Mesh(mesh) => Some(mesh),
                _ => None,
            })
            .collect();

        assert_eq!(meshes.len(), 1, "expected exactly one divider mesh");
        let mesh = &meshes[0];
        assert_eq!(mesh.vertices.len(), 6);
        assert_eq!(mesh.indices.len(), 12);

        // Edges are transparent, center vertices are #3d4450
        assert_eq!(mesh.vertices[0].color, Color32::TRANSPARENT);
        assert_eq!(mesh.vertices[1].color, SpPalette::GREYNEUTRAL_8);
        assert_eq!(mesh.vertices[2].color, Color32::TRANSPARENT);
        assert_eq!(mesh.vertices[3].color, Color32::TRANSPARENT);
        assert_eq!(mesh.vertices[4].color, SpPalette::GREYNEUTRAL_8);
        assert_eq!(mesh.vertices[5].color, Color32::TRANSPARENT);

        // Centered 2px hairline inside the 12px tall rect (y = 20..32 -> cy = 26 -> 25..27)
        assert_eq!(mesh.vertices[0].pos, pos2(10.0, 25.0));
        assert_eq!(mesh.vertices[1].pos, pos2(110.0, 25.0));
        assert_eq!(mesh.vertices[2].pos, pos2(210.0, 25.0));
        assert_eq!(mesh.vertices[3].pos, pos2(10.0, 27.0));
        assert_eq!(mesh.vertices[4].pos, pos2(110.0, 27.0));
        assert_eq!(mesh.vertices[5].pos, pos2(210.0, 27.0));
    }

    #[test]
    fn gradient_divider_ignores_non_finite_rects_without_panicking() {
        let ctx = egui::Context::default();
        let output = ctx.run_ui(Default::default(), |ui| {
            let painter = ui.painter();
            paint_steam_gradient_divider(
                painter,
                Rect::from_min_size(pos2(f32::NAN, 10.0), egui::vec2(100.0, 2.0)),
            );
            paint_steam_gradient_divider(
                painter,
                Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(f32::INFINITY, 2.0)),
            );
        });
        assert!(output.shapes.is_empty(), "non-finite divider rects must emit zero shapes");
    }
}
