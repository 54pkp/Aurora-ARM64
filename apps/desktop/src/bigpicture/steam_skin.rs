//! Canonical SteamOS Game Mode / Big Picture CSS design tokens extracted from
//! real `steamui/css/sp.css` and `steamui/css/virtualkeyboard.css`.
//!
//! This module is the single source of truth for [`SpPalette`] and [`SpOskPalette`].
//! SteamOS Game Mode uses a calibrated cool-neutral grey ramp (`#060a0e` through
//! `#b8bcbf`) rather than the desktop Steam client's navy `#1b2838` palette,
//! paired with crisp `#ffffff` focus surfaces (`#0e141b` ink).

use egui::Color32;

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
    /// Store price / purchase green (`#5c7e10`).
    pub const STORE_GREEN: Color32 = Color32::from_rgb(0x5c, 0x7e, 0x10);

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

    /// `.SliderTrack` unfilled bar color (`rgba(255, 255, 255, 0.15)`).
    pub const SLIDER_TRACK_UNFILLED: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 38);
    /// `.SliderTrack` focused vertical-line handle (`#99d4ff`).
    pub const SLIDER_HANDLE_FOCUSED: Color32 = Color32::from_rgb(0x99, 0xd4, 0xff);

    /// `ItemFocusAnim-darkGreySettings` focused row end color (`#383a41`).
    pub const SETTINGS_FOCUS_END: Color32 = Color32::from_rgb(0x38, 0x3a, 0x41);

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

/// Transitional Batch-A shim for `bigpicture/mod.rs:2901` (removed in Batch B).
pub(crate) struct SurfacePalette {
    pub(crate) canvas: Color32,
}

/// Transitional Batch-A shim for `bigpicture/mod.rs:2901` (removed in Batch B).
pub(crate) struct SteamSkinTokens {
    pub(crate) surfaces: SurfacePalette,
}

impl SteamSkinTokens {
    pub(crate) const fn steam_game_mode() -> Self {
        Self { surfaces: SurfacePalette { canvas: SpPalette::GREYNEUTRAL_3 } }
    }
}

/// Desktop Steam navy (`#1b2838`), kept strictly as a test sentinel so tests
/// can assert Game Mode visuals never regress to desktop blue.
#[cfg(test)]
pub(crate) const DESKTOP_NAVY_SENTINEL: Color32 = Color32::from_rgb(0x1b, 0x28, 0x38);

/// WCAG 2.1 relative luminance for an opaque sRGB `Color32`.
#[cfg(test)]
pub(crate) fn relative_luminance(color: Color32) -> f64 {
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
#[cfg(test)]
pub(crate) fn wcag_contrast_ratio(a: Color32, b: Color32) -> f64 {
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
        let ramp: [Color32; 12] = [
            SpPalette::GREYNEUTRAL_1,
            SpPalette::GREYNEUTRAL_2,
            SpPalette::GREYNEUTRAL_3,
            SpPalette::GREYNEUTRAL_4,
            SpPalette::GREYNEUTRAL_5,
            SpPalette::GREYNEUTRAL_6,
            SpPalette::GREYNEUTRAL_7,
            SpPalette::GREYNEUTRAL_8,
            SpPalette::GREYNEUTRAL_9,
            SpPalette::GREYNEUTRAL_10,
            SpPalette::GREYNEUTRAL_11,
            SpPalette::GREYNEUTRAL_12,
        ];
        let expected: [u32; 12] = [
            0x060a0e, 0x0e141b, 0x141a21, 0x171d25, 0x1d1f23, 0x23262e,
            0x2d323d, 0x3d4450, 0x48505e, 0x67707b, 0x8b929a, 0xb8bcbf,
        ];

        for (idx, (&color, &hex)) in ramp.iter().zip(expected.iter()).enumerate() {
            let stop = idx + 1;
            assert_eq!(to_hex(color), hex, "mismatch at --color-greyneutral-{stop}");
            assert_eq!(color.a(), 255, "greyneutral-{stop} must be opaque");
            assert_ne!(color, DESKTOP_NAVY_SENTINEL, "greyneutral-{stop} must not be desktop navy");
        }

        for pair in ramp.windows(2) {
            assert!(
                relative_luminance(pair[0]) < relative_luminance(pair[1]),
                "greyneutral ramp must be strictly monotonic in luminance"
            );
        }

        assert_eq!(SteamSkinTokens::steam_game_mode().surfaces.canvas, SpPalette::GREYNEUTRAL_3);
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
        assert_eq!(to_hex(SpPalette::FRIEND_ONLINE), 0x57cbde);
        assert_eq!(to_hex(SpPalette::FRIEND_IN_GAME), 0x90ba3c);
        assert_eq!(to_hex(SpPalette::FRIEND_OFFLINE), 0x898989);
        assert_eq!(to_hex(SpPalette::AMBER), 0xffc53d);
        assert_eq!(to_hex(SpPalette::AMBER_BRIGHT), 0xffca16);
        assert_eq!(to_hex(SpPalette::DANGER), 0xd94126);

        assert_eq!(to_hex(SpOskPalette::SHELL), 0x23262e);
        assert_eq!(to_hex(SpOskPalette::NORMAL_KEY), 0x0e141b);
        assert_eq!(to_hex(SpOskPalette::MODIFIER_KEY), 0x000000);
        assert_eq!(SpOskPalette::ONESHOT_KEY, SpPalette::OSK_ONESHOT_BG);
        assert_eq!(to_hex(SpOskPalette::FOCUSED_KEY), 0xffffff);
        assert_eq!(to_hex(SpOskPalette::FOCUSED_KEY_INK), 0x0e141b);
        assert_eq!(to_hex(SpOskPalette::ACTIVE_TOGGLE), 0x1a9fff);
        assert_eq!(to_hex(SpOskPalette::KEY_INK), 0xffffff);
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

        assert_eq!(SpPalette::OSK_SHELL_BG, SpPalette::GREYNEUTRAL_6);
        assert_eq!(SpPalette::OSK_KEY_BG, SpPalette::GREYNEUTRAL_2);
        assert_eq!(SpPalette::OSK_SHELL_BG, SpOskPalette::SHELL);
        assert_eq!(SpPalette::OSK_KEY_BG, SpOskPalette::NORMAL_KEY);
        assert_eq!(SpPalette::OSK_MODIFIER_BG, SpOskPalette::MODIFIER_KEY);
    }

    #[test]
    fn wcag_2_1_contrast_ratios_match_expected_thresholds() {
        let focus_ratio = wcag_contrast_ratio(SpPalette::FOCUS_INK, SpPalette::FOCUS_BG);
        assert!(focus_ratio >= 15.0, "expected #0e141b on #ffffff >= 15:1, got {focus_ratio:.2}:1");

        let body_ratio = wcag_contrast_ratio(SpPalette::GREYNEUTRAL_12, SpPalette::GREYNEUTRAL_3);
        assert!(body_ratio >= 7.0, "expected #b8bcbf on #141a21 >= 7:1, got {body_ratio:.2}:1");

        let white_on_blue = wcag_contrast_ratio(SpPalette::HIGH_EMPHASIS, SpPalette::BLUE_8);
        assert!((2.80..2.85).contains(&white_on_blue));
        let dark_on_blue = wcag_contrast_ratio(SpPalette::FOCUS_INK, SpPalette::BLUE_8);
        assert!(dark_on_blue >= 4.5);

        let white_on_green = wcag_contrast_ratio(SpPalette::HIGH_EMPHASIS, SpPalette::PLAY_GREEN);
        assert!((2.30..2.40).contains(&white_on_green));
        let dark_on_green = wcag_contrast_ratio(SpPalette::FOCUS_INK, SpPalette::PLAY_GREEN);
        assert!(dark_on_green >= 7.0);

        assert!(wcag_contrast_ratio(SpPalette::GREYNEUTRAL_11, SpPalette::GREYNEUTRAL_3) >= 4.5);
        assert!(wcag_contrast_ratio(SpPalette::GREYNEUTRAL_11, SpPalette::GREYNEUTRAL_6) >= 4.5);
        assert!(wcag_contrast_ratio(SpPalette::GREYNEUTRAL_12, SpPalette::GREYNEUTRAL_6) >= 4.5);
        assert!(wcag_contrast_ratio(SpPalette::BLUE_8, SpPalette::GREYNEUTRAL_3) >= 3.0);
        assert!(wcag_contrast_ratio(SpPalette::BLUE_8, SpPalette::GREYNEUTRAL_6) >= 3.0);
        assert!(wcag_contrast_ratio(SpPalette::PLAY_GREEN, SpPalette::GREYNEUTRAL_3) >= 3.0);
        assert!(wcag_contrast_ratio(SpPalette::PLAY_GREEN, SpPalette::GREYNEUTRAL_6) >= 3.0);
    }
}
