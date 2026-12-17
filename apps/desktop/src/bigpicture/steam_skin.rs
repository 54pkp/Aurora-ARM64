//! Steam Game Mode skin specification and visual design tokens for Big Picture.
//!
//! Stage-3 groundwork module: defines the persisted [`BigPictureSkin`] selector,
//! the SteamOS / Steam Deck Game Mode visual token system ([`SteamSkinTokens`])
//! for all non-web Big Picture surfaces (Library, Sidebars, QAM, Settings, and
//! Footer bar), and [`apply_steam_skin_visuals`] for pushing the skin's spacing,
//! rounding, focus/selection visuals, and typography hierarchy into [`egui::Style`].

#![allow(dead_code)]

use egui::{Color32, CornerRadius, FontFamily, FontId, Margin, Shadow, Stroke, Style, TextStyle, Visuals, vec2};
use i18n::Lang;
use serde::{Deserialize, Serialize};

/// Persisted Big Picture visual skin selector.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BigPictureSkin {
    /// Aurora's default Big Picture look and theme tokens.
    #[default]
    AuroraDefault,
    /// SteamOS / Steam Deck Game Mode visual skin.
    SteamGameMode,
}

impl BigPictureSkin {
    /// All selectable skins in presentation order.
    pub const ALL: [Self; 2] = [Self::AuroraDefault, Self::SteamGameMode];

    /// Whether this skin activates Steam Game Mode tokens and visuals.
    pub const fn is_steam_game_mode(self) -> bool {
        matches!(self, Self::SteamGameMode)
    }

    /// Simplified Chinese (`zh-CN`) display name.
    pub const fn display_name_zh(self) -> &'static str {
        match self {
            Self::AuroraDefault => "Aurora 默认",
            Self::SteamGameMode => "Steam 游戏模式",
        }
    }

    /// English (`en`) display name.
    pub const fn display_name_en(self) -> &'static str {
        match self {
            Self::AuroraDefault => "Aurora Default",
            Self::SteamGameMode => "Steam Game Mode",
        }
    }

    /// Display name for the given UI language (`zh-CN` gets Chinese, others get English).
    pub const fn display_name_for(self, lang: Lang) -> &'static str {
        match lang {
            Lang::SimplifiedChinese => self.display_name_zh(),
            _ => self.display_name_en(),
        }
    }

    /// Display name for the currently active `i18n` language.
    pub fn display_name(self) -> &'static str {
        self.display_name_for(i18n::language())
    }

    /// Stable serialized slug matching `serde(rename_all = "snake_case")`.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::AuroraDefault => "aurora_default",
            Self::SteamGameMode => "steam_game_mode",
        }
    }

    /// Parse a persisted slug (case-insensitive, trimmed).
    pub fn from_slug(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "aurora_default" | "aurora-default" | "default" => Some(Self::AuroraDefault),
            "steam_game_mode" | "steam-game-mode" | "steam" => Some(Self::SteamGameMode),
            _ => None,
        }
    }

    /// Cycle to the next skin option.
    pub const fn next(self) -> Self {
        match self {
            Self::AuroraDefault => Self::SteamGameMode,
            Self::SteamGameMode => Self::AuroraDefault,
        }
    }
}

/// Surface and text colors for SteamOS / Steam Deck Game Mode (`sp.css` neutral-grey ramp).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfacePalette {
    /// Primary viewport / card recess (`#141a21`, `--color-greyneutral-3`).
    pub canvas: Color32,
    /// Elevated card, QAM and dialog shell surface (`#23262e`, `--color-greyneutral-6`).
    pub elevated_card: Color32,
    /// Hovered card / secondary button surface (`#2d323d`, `--color-greyneutral-7`).
    pub elevated_card_hover: Color32,
    /// Translucent header glass bar (`#0e141b` at 90% alpha).
    pub header_glass: Color32,
    /// Elevated pane / Settings sidebar base (`#171d25`, `--color-greyneutral-4`).
    pub header_solid: Color32,
    /// Left Steam Menu sidebar fill (`#0e141b`, `--color-greyneutral-2` / `--menu-background`).
    pub left_sidebar: Color32,
    /// Right Quick Access Menu (QAM) sidebar fill (`#23262e`, `--color-greyneutral-6`).
    pub right_qam_sidebar: Color32,
    /// Bottom button-prompt footer bar fill (`#0e141b`, `--color-greyneutral-2`).
    pub footer_bar: Color32,
    /// Dimmed modal backdrop scrim (`#060a0e` at 72% alpha, `--color-greyneutral-1`).
    pub modal_scrim: Color32,
    /// Subtle hairline divider between groups and chrome surfaces (`#3d4450`, `--color-greyneutral-8`).
    pub divider: Color32,
    /// High-contrast primary foreground text (`#ffffff`).
    pub text_primary: Color32,
    /// Primary body / secondary label text (`#b8bcbf`, `--color-greyneutral-12`).
    pub text_secondary: Color32,
    /// Muted metadata / footer hint text (`#8b929a`, `--color-greyneutral-11`).
    pub text_muted: Color32,
    /// Dark foreground text used on bright focused CTAs (`#0e141b`).
    pub text_on_light_focus: Color32,
}

/// Interactive accent, focus ring, and call-to-action colors.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InteractivePalette {
    /// Inner crisp white focus ring (`#ffffff`).
    pub focus_ring_inner: Color32,
    /// Soft ice-blue outer halo paired with the focus ring.
    pub focus_ring_halo: Color32,
    /// Steam signature focus ring stroke width in logical px (`2.0`).
    pub focus_ring_width: f32,
    /// Outer halo spread in logical px (`4.0`).
    pub focus_halo_spread: f32,
    /// Active/focused CTA button fill (`#ffffff`).
    pub focused_button_fill: Color32,
    /// Dark foreground text on focused CTA buttons (`#0e141b`).
    pub focused_button_text: Color32,
    /// Primary "Play" green CTA fill (`#59bf40`).
    pub play_green: Color32,
    /// Hovered "Play" green CTA fill (`#6cd153`).
    pub play_green_hover: Color32,
    /// High-contrast foreground text on Play green (`#0b1a08`).
    pub play_green_text: Color32,
    /// Primary "Download / Install" blue CTA fill (`#1a9fff`).
    pub install_blue: Color32,
    /// Hovered "Download / Install" blue CTA fill (`#3db0ff`).
    pub install_blue_hover: Color32,
    /// High-contrast foreground text on Install blue (`#0e141b`).
    pub install_blue_text: Color32,
    /// Translucent selection fill for lists and text inputs.
    pub selection_fill: Color32,
    /// Solid selection outline (`#1a9fff`).
    pub selection_stroke: Color32,
    /// Resting control well fill (`#1d1f23`, `--color-greyneutral-5`).
    pub inactive_control_fill: Color32,
    /// Hovered control fill (`#2d323d`, `--color-greyneutral-7`).
    pub hovered_control_fill: Color32,
}

/// Fixed chrome dimensions for Header, Steam Menu sidebar, QAM sidebar, and Footer bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChromeGeometry {
    /// Top header bar height in logical px (`56.0`).
    pub header_height: f32,
    /// Left Steam Menu sidebar width in logical px (`320.0`).
    pub left_sidebar_width: f32,
    /// Right Quick Access Menu (QAM) sidebar width in logical px (`380.0`).
    pub right_qam_width: f32,
    /// Bottom button-prompt footer bar height in logical px (`48.0`).
    pub footer_height: f32,
    /// Inner horizontal/vertical padding for sidebars (`16.0`).
    pub sidebar_padding: f32,
    /// Horizontal gap between controller prompt pills in the footer bar (`20.0`).
    pub footer_hint_gap: f32,
}

/// Library grid, Home hero carousel, and tab strip geometry tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LibraryGeometry {
    /// Canonical Steam vertical library capsule width (`600.0`).
    pub cover_source_width: f32,
    /// Canonical Steam vertical library capsule height (`900.0`).
    pub cover_source_height: f32,
    /// Canonical 2:3 vertical cover aspect ratio (`width / height = 600.0 / 900.0`).
    pub cover_aspect_ratio: f32,
    /// Gap between grid cover tiles in logical px (`16.0`).
    pub cover_grid_gap: f32,
    /// Corner radius for cover tiles in logical px (`4.0`).
    pub cover_corner_radius: f32,
    /// Subtle scale multiplier on the focused cover tile (`1.06`).
    pub cover_focus_scale: f32,
    /// Home hero carousel height in logical px (`340.0`).
    pub home_hero_height: f32,
    /// Top stop of the Home hero gradient scrim (subtle dark tint).
    pub home_hero_scrim_top: Color32,
    /// Mid stop of the Home hero gradient scrim.
    pub home_hero_scrim_mid: Color32,
    /// Bottom stop of the Home hero gradient scrim (blends into canvas `#0e141b`).
    pub home_hero_scrim_bottom: Color32,
    /// Horizontal gap between tab strip pills (`8.0`).
    pub tab_strip_pill_gap: f32,
    /// Horizontal padding inside each tab pill (`16.0`).
    pub tab_strip_pill_padding_x: f32,
    /// Vertical padding inside each tab pill (`8.0`).
    pub tab_strip_pill_padding_y: f32,
    /// Corner radius for tab pills (`18.0`).
    pub tab_strip_pill_radius: f32,
    /// Total height of the tab strip bar (`44.0`).
    pub tab_strip_height: f32,
}

/// Game detail Hero banner and overlaid title / Play / Manage action bar metrics.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GameDetailGeometry {
    /// Full-bleed Hero banner height in logical px (`360.0`).
    pub hero_banner_height: f32,
    /// Top stop of the detail Hero gradient scrim.
    pub hero_scrim_top: Color32,
    /// Bottom stop of the detail Hero gradient scrim (blends into canvas `#0e141b`).
    pub hero_scrim_bottom: Color32,
    /// Overlaid action bar height in logical px (`64.0`).
    pub action_bar_height: f32,
    /// Vertical overlap of the title + Play/Manage action bar over the Hero banner bottom (`28.0`).
    pub action_bar_overlay_offset: f32,
    /// Horizontal padding of the overlaid action bar (`28.0`).
    pub action_bar_padding_x: f32,
    /// Gap between Play, Manage, and secondary action buttons (`12.0`).
    pub action_bar_gap: f32,
    /// Minimum width of the primary Play/Install CTA (`168.0`).
    pub primary_cta_min_width: f32,
    /// Height of the primary Play/Install CTA (`48.0`).
    pub primary_cta_height: f32,
    /// Square icon button size for Manage / Controller / Info (`48.0`).
    pub manage_button_size: f32,
    /// Game title display font size on the Hero overlay (`32.0`).
    pub title_font_size: f32,
}

/// Shared rounding, spacing, and typography scale tokens for egui widgets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutTokens {
    /// Window / drawer panel corner radius (`6.0`).
    pub panel_radius: f32,
    /// Card corner radius (`4.0`).
    pub card_radius: f32,
    /// Standard button / input corner radius (`4.0`).
    pub control_radius: f32,
    /// Pill badge / tab corner radius (`18.0`).
    pub pill_radius: f32,
    /// Default widget `item_spacing` (`[10.0, 10.0]`).
    pub item_spacing: [f32; 2],
    /// Default widget `button_padding` (`[16.0, 9.0]`).
    pub button_padding: [f32; 2],
    /// Minimum touch / gamepad interactive row height (`44.0`).
    pub interact_min_height: f32,
    /// Popup menu inner margin (`12.0`).
    pub menu_margin: f32,
    /// Floating scrollbar width (`6.0`).
    pub scroll_bar_width: f32,
    /// Typography sizes: Heading, Body, Button, Small, Monospace.
    pub heading_size: f32,
    pub body_size: f32,
    pub button_size: f32,
    pub small_size: f32,
    pub monospace_size: f32,
}

/// Complete SteamOS / Steam Deck Game Mode visual design token set.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SteamSkinTokens {
    pub surfaces: SurfacePalette,
    pub interactive: InteractivePalette,
    pub chrome: ChromeGeometry,
    pub library: LibraryGeometry,
    pub detail: GameDetailGeometry,
    pub layout: LayoutTokens,
}

impl SteamSkinTokens {
    /// Canonical SteamOS / Steam Deck Game Mode design tokens (calibrated to Odin 3 `sp.css`).
    pub fn steam_game_mode() -> Self {
        Self {
            surfaces: SurfacePalette {
                canvas: Color32::from_rgb(0x14, 0x1a, 0x21),
                elevated_card: Color32::from_rgb(0x23, 0x26, 0x2e),
                elevated_card_hover: Color32::from_rgb(0x2d, 0x32, 0x3d),
                header_glass: Color32::from_rgba_unmultiplied(0x0e, 0x14, 0x1b, 0xe6),
                header_solid: Color32::from_rgb(0x17, 0x1d, 0x25),
                left_sidebar: Color32::from_rgb(0x0e, 0x14, 0x1b),
                right_qam_sidebar: Color32::from_rgb(0x23, 0x26, 0x2e),
                footer_bar: Color32::from_rgb(0x0e, 0x14, 0x1b),
                modal_scrim: Color32::from_rgba_unmultiplied(0x06, 0x0a, 0x0e, 0xb8),
                divider: Color32::from_rgb(0x3d, 0x44, 0x50),
                text_primary: Color32::WHITE,
                text_secondary: Color32::from_rgb(0xb8, 0xbc, 0xbf),
                text_muted: Color32::from_rgb(0x8b, 0x92, 0x9a),
                text_on_light_focus: Color32::from_rgb(0x0e, 0x14, 0x1b),
            },
            interactive: InteractivePalette {
                focus_ring_inner: Color32::WHITE,
                focus_ring_halo: Color32::from_rgba_unmultiplied(0x1a, 0x9f, 0xff, 0xb0),
                focus_ring_width: 2.0,
                focus_halo_spread: 4.0,
                focused_button_fill: Color32::WHITE,
                focused_button_text: Color32::from_rgb(0x0e, 0x14, 0x1b),
                play_green: Color32::from_rgb(0x59, 0xbf, 0x40),
                play_green_hover: Color32::from_rgb(0x6c, 0xd1, 0x53),
                play_green_text: Color32::from_rgb(0x0b, 0x1a, 0x08),
                install_blue: Color32::from_rgb(0x1a, 0x9f, 0xff),
                install_blue_hover: Color32::from_rgb(0x3b, 0x9e, 0xff),
                install_blue_text: Color32::from_rgb(0x0e, 0x14, 0x1b),
                selection_fill: Color32::from_rgba_unmultiplied(0x1a, 0x9f, 0xff, 0x47),
                selection_stroke: Color32::from_rgb(0x1a, 0x9f, 0xff),
                inactive_control_fill: Color32::from_rgb(0x1d, 0x1f, 0x23),
                hovered_control_fill: Color32::from_rgb(0x2d, 0x32, 0x3d),
            },
            chrome: ChromeGeometry {
                header_height: 56.0,
                left_sidebar_width: 320.0,
                right_qam_width: 380.0,
                footer_height: 48.0,
                sidebar_padding: 16.0,
                footer_hint_gap: 20.0,
            },
            library: LibraryGeometry {
                cover_source_width: 600.0,
                cover_source_height: 900.0,
                cover_aspect_ratio: 600.0 / 900.0,
                cover_grid_gap: 16.0,
                cover_corner_radius: 2.0,
                cover_focus_scale: 1.04,
                home_hero_height: 340.0,
                home_hero_scrim_top: Color32::from_rgba_unmultiplied(0x14, 0x1a, 0x21, 0x26),
                home_hero_scrim_mid: Color32::from_rgba_unmultiplied(0x14, 0x1a, 0x21, 0x99),
                home_hero_scrim_bottom: Color32::from_rgb(0x14, 0x1a, 0x21),
                tab_strip_pill_gap: 8.0,
                tab_strip_pill_padding_x: 16.0,
                tab_strip_pill_padding_y: 8.0,
                tab_strip_pill_radius: 18.0,
                tab_strip_height: 44.0,
            },
            detail: GameDetailGeometry {
                hero_banner_height: 360.0,
                hero_scrim_top: Color32::from_rgba_unmultiplied(0x14, 0x1a, 0x21, 0x33),
                hero_scrim_bottom: Color32::from_rgb(0x14, 0x1a, 0x21),
                action_bar_height: 64.0,
                action_bar_overlay_offset: 28.0,
                action_bar_padding_x: 28.0,
                action_bar_gap: 12.0,
                primary_cta_min_width: 168.0,
                primary_cta_height: 48.0,
                manage_button_size: 48.0,
                title_font_size: 32.0,
            },
            layout: LayoutTokens {
                panel_radius: 6.0,
                card_radius: 4.0,
                control_radius: 4.0,
                pill_radius: 18.0,
                item_spacing: [10.0, 10.0],
                button_padding: [16.0, 9.0],
                interact_min_height: 44.0,
                menu_margin: 12.0,
                scroll_bar_width: 6.0,
                heading_size: 26.0,
                body_size: 15.0,
                button_size: 15.0,
                small_size: 12.5,
                monospace_size: 13.5,
            },
        }
    }

    /// Compute the 2:3 vertical cover height for a given logical tile width.
    pub fn cover_height_for_width(&self, width: f32) -> f32 {
        if !width.is_finite() || width <= 0.0 {
            return 0.0;
        }
        width / self.library.cover_aspect_ratio
    }

    /// Compute the 2:3 vertical cover width for a given logical tile height.
    pub fn cover_width_for_height(&self, height: f32) -> f32 {
        if !height.is_finite() || height <= 0.0 {
            return 0.0;
        }
        height * self.library.cover_aspect_ratio
    }

    /// Crisp white inner focus stroke scaled to `scale`.
    pub fn focus_stroke(&self, scale: f32) -> Stroke {
        let s = sanitize_scale(scale);
        Stroke::new(self.interactive.focus_ring_width * s, self.interactive.focus_ring_inner)
    }

    /// Ice-blue outer halo stroke scaled to `scale`.
    pub fn focus_halo_stroke(&self, scale: f32) -> Stroke {
        let s = sanitize_scale(scale);
        Stroke::new(
            (self.interactive.focus_ring_width + self.interactive.focus_halo_spread) * s,
            self.interactive.focus_ring_halo,
        )
    }
}

impl Default for SteamSkinTokens {
    fn default() -> Self {
        Self::steam_game_mode()
    }
}

/// Clamp and sanitize a UI scale factor so invalid inputs never break egui geometry.
fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 { scale.clamp(0.5, 3.0) } else { 1.0 }
}

fn corner_radius(px: f32) -> CornerRadius {
    CornerRadius::same(px.round().clamp(0.0, 255.0) as u8)
}

fn scaled_margin(px: f32, scale: f32) -> Margin {
    Margin::same((px * scale).round().clamp(0.0, 127.0) as i8)
}

/// Apply Steam Game Mode spacing, rounding, focus/selection visuals, and text
/// hierarchy to `style` in an idempotent manner.
///
/// Rebuilds `style.visuals` from [`Visuals::dark()`] and overwrites all Steam
/// skin spacing and typography fields so calling this repeatedly at the same
/// `scale` produces an identical [`egui::Style`].
pub fn apply_steam_skin_visuals(style: &mut Style, scale: f32) {
    let s = sanitize_scale(scale);
    let t = SteamSkinTokens::steam_game_mode();
    let surfaces = &t.surfaces;
    let interactive = &t.interactive;
    let layout = &t.layout;

    let mut v = Visuals::dark();
    v.override_text_color = Some(surfaces.text_primary);
    v.panel_fill = surfaces.canvas;
    v.window_fill = surfaces.left_sidebar;
    v.window_stroke = Stroke::new(1.0 * s, surfaces.divider);
    v.window_corner_radius = corner_radius(layout.panel_radius * s);
    v.menu_corner_radius = corner_radius(layout.control_radius * s);
    v.window_shadow = Shadow {
        offset: [0, (12.0 * s).round().clamp(0.0, 127.0) as i8],
        blur: (32.0 * s).round().clamp(0.0, 255.0) as u8,
        spread: 0,
        color: Color32::from_black_alpha(165),
    };
    v.popup_shadow = Shadow {
        offset: [0, (8.0 * s).round().clamp(0.0, 127.0) as i8],
        blur: (24.0 * s).round().clamp(0.0, 255.0) as u8,
        spread: 0,
        color: Color32::from_black_alpha(140),
    };
    v.extreme_bg_color = surfaces.footer_bar;
    v.faint_bg_color = surfaces.elevated_card;
    v.code_bg_color = surfaces.elevated_card;
    v.hyperlink_color = interactive.install_blue;
    v.selection.bg_fill = interactive.selection_fill;
    v.selection.stroke = Stroke::new(interactive.focus_ring_width * s, interactive.focus_ring_inner);
    v.text_cursor.stroke = Stroke::new(2.0 * s, interactive.focus_ring_inner);

    let control_radius = corner_radius(layout.control_radius * s);
    let w = &mut v.widgets;

    w.noninteractive.bg_fill = surfaces.elevated_card;
    w.noninteractive.weak_bg_fill = surfaces.elevated_card;
    w.noninteractive.bg_stroke = Stroke::new(1.0 * s, surfaces.divider);
    w.noninteractive.fg_stroke = Stroke::new(1.0 * s, surfaces.text_secondary);

    w.inactive.bg_fill = interactive.inactive_control_fill;
    w.inactive.weak_bg_fill = interactive.inactive_control_fill;
    w.inactive.bg_stroke = Stroke::new(1.0 * s, surfaces.divider);
    w.inactive.fg_stroke = Stroke::new(1.0 * s, surfaces.text_primary);

    w.hovered.bg_fill = interactive.hovered_control_fill;
    w.hovered.weak_bg_fill = interactive.hovered_control_fill;
    w.hovered.bg_stroke = Stroke::new(interactive.focus_ring_width * s, interactive.focus_ring_halo);
    w.hovered.fg_stroke = Stroke::new(1.5 * s, surfaces.text_primary);
    w.hovered.expansion = 0.0;

    // Steam Game Mode signature active/focused CTA: crisp white fill + dark text + white focus ring.
    w.active.bg_fill = interactive.focused_button_fill;
    w.active.weak_bg_fill = interactive.focused_button_fill;
    w.active.bg_stroke = Stroke::new(interactive.focus_ring_width * s, interactive.focus_ring_inner);
    w.active.fg_stroke = Stroke::new(2.0 * s, interactive.focused_button_text);
    w.active.expansion = 0.0;

    w.open.bg_fill = interactive.hovered_control_fill;
    w.open.weak_bg_fill = interactive.hovered_control_fill;
    w.open.bg_stroke = Stroke::new(1.5 * s, interactive.install_blue);
    w.open.fg_stroke = Stroke::new(1.0 * s, surfaces.text_primary);

    for widget in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        widget.corner_radius = control_radius;
    }

    style.visuals = v;
    style.spacing.item_spacing = vec2(layout.item_spacing[0] * s, layout.item_spacing[1] * s);
    style.spacing.button_padding = vec2(layout.button_padding[0] * s, layout.button_padding[1] * s);
    let min_interact = (layout.interact_min_height * s).max(layout.interact_min_height);
    style.spacing.interact_size = vec2(min_interact, min_interact);
    style.spacing.menu_margin = scaled_margin(layout.menu_margin, s);
    style.spacing.scroll.bar_width = (layout.scroll_bar_width * s).max(2.0);
    style.spacing.scroll.floating = true;
    style.spacing.scroll.bar_inner_margin = 2.0 * s;
    style.interaction.selectable_labels = false;

    use TextStyle::*;
    style.text_styles = [
        (Heading, FontId::new(layout.heading_size * s, ui::theme::semibold())),
        (Body, FontId::new(layout.body_size * s, FontFamily::Proportional)),
        (Button, FontId::new(layout.button_size * s, ui::theme::medium())),
        (Small, FontId::new(layout.small_size * s, FontFamily::Proportional)),
        (Monospace, FontId::new(layout.monospace_size * s, FontFamily::Monospace)),
    ]
    .into();
}

/// WCAG 2.1 relative luminance for an sRGB color (ignoring alpha).
pub fn relative_luminance(c: Color32) -> f32 {
    fn channel(v: u8) -> f32 {
        let srgb = f32::from(v) / 255.0;
        if srgb <= 0.03928 { srgb / 12.92 } else { ((srgb + 0.055) / 1.055).powf(2.4) }
    }
    0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
}

/// WCAG 2.1 contrast ratio between two opaque colors (always >= 1.0).
pub fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_style_eq(a: &Style, b: &Style) {
        assert_eq!(a.visuals.override_text_color, b.visuals.override_text_color);
        assert_eq!(a.visuals.panel_fill, b.visuals.panel_fill);
        assert_eq!(a.visuals.window_fill, b.visuals.window_fill);
        assert_eq!(a.visuals.window_stroke, b.visuals.window_stroke);
        assert_eq!(a.visuals.window_corner_radius, b.visuals.window_corner_radius);
        assert_eq!(a.visuals.menu_corner_radius, b.visuals.menu_corner_radius);
        assert_eq!(a.visuals.window_shadow, b.visuals.window_shadow);
        assert_eq!(a.visuals.popup_shadow, b.visuals.popup_shadow);
        assert_eq!(a.visuals.extreme_bg_color, b.visuals.extreme_bg_color);
        assert_eq!(a.visuals.faint_bg_color, b.visuals.faint_bg_color);
        assert_eq!(a.visuals.code_bg_color, b.visuals.code_bg_color);
        assert_eq!(a.visuals.hyperlink_color, b.visuals.hyperlink_color);
        assert_eq!(a.visuals.selection.bg_fill, b.visuals.selection.bg_fill);
        assert_eq!(a.visuals.selection.stroke, b.visuals.selection.stroke);
        assert_eq!(a.visuals.text_cursor.stroke, b.visuals.text_cursor.stroke);

        for (wa, wb) in [
            (&a.visuals.widgets.noninteractive, &b.visuals.widgets.noninteractive),
            (&a.visuals.widgets.inactive, &b.visuals.widgets.inactive),
            (&a.visuals.widgets.hovered, &b.visuals.widgets.hovered),
            (&a.visuals.widgets.active, &b.visuals.widgets.active),
            (&a.visuals.widgets.open, &b.visuals.widgets.open),
        ] {
            assert_eq!(wa.bg_fill, wb.bg_fill);
            assert_eq!(wa.weak_bg_fill, wb.weak_bg_fill);
            assert_eq!(wa.bg_stroke, wb.bg_stroke);
            assert_eq!(wa.fg_stroke, wb.fg_stroke);
            assert_eq!(wa.corner_radius, wb.corner_radius);
            assert_eq!(wa.expansion, wb.expansion);
        }

        assert_eq!(a.spacing.item_spacing, b.spacing.item_spacing);
        assert_eq!(a.spacing.button_padding, b.spacing.button_padding);
        assert_eq!(a.spacing.interact_size, b.spacing.interact_size);
        assert_eq!(a.spacing.menu_margin, b.spacing.menu_margin);
        assert_eq!(a.spacing.scroll.bar_width, b.spacing.scroll.bar_width);
        assert_eq!(a.spacing.scroll.floating, b.spacing.scroll.floating);
        assert_eq!(a.spacing.scroll.bar_inner_margin, b.spacing.scroll.bar_inner_margin);
        assert_eq!(a.interaction.selectable_labels, b.interaction.selectable_labels);
        assert_eq!(a.text_styles, b.text_styles);
    }

    #[test]
    fn skin_serde_round_trip() {
        assert_eq!(BigPictureSkin::default(), BigPictureSkin::AuroraDefault);
        assert!(!BigPictureSkin::AuroraDefault.is_steam_game_mode());
        assert!(BigPictureSkin::SteamGameMode.is_steam_game_mode());

        for skin in BigPictureSkin::ALL {
            let json = serde_json::to_string(&skin).expect("serialize BigPictureSkin");
            assert_eq!(json, format!("\"{}\"", skin.slug()));
            let decoded: BigPictureSkin = serde_json::from_str(&json).expect("deserialize BigPictureSkin");
            assert_eq!(decoded, skin);
            assert_eq!(BigPictureSkin::from_slug(skin.slug()), Some(skin));
        }

        assert_eq!(BigPictureSkin::AuroraDefault.next(), BigPictureSkin::SteamGameMode);
        assert_eq!(BigPictureSkin::SteamGameMode.next(), BigPictureSkin::AuroraDefault);
    }

    #[test]
    fn skin_display_names_zh_and_en() {
        assert_eq!(BigPictureSkin::AuroraDefault.display_name_for(Lang::SimplifiedChinese), "Aurora 默认");
        assert_eq!(BigPictureSkin::SteamGameMode.display_name_for(Lang::SimplifiedChinese), "Steam 游戏模式");
        assert_eq!(BigPictureSkin::AuroraDefault.display_name_for(Lang::English), "Aurora Default");
        assert_eq!(BigPictureSkin::SteamGameMode.display_name_for(Lang::English), "Steam Game Mode");
        // Non-Chinese locales fall back cleanly to English.
        assert_eq!(BigPictureSkin::SteamGameMode.display_name_for(Lang::French), "Steam Game Mode");
    }

    #[test]
    fn palette_exact_hex_tokens() {
        let t = SteamSkinTokens::steam_game_mode();
        let s = &t.surfaces;
        let i = &t.interactive;

        assert_eq!(s.canvas, Color32::from_rgb(0x14, 0x1a, 0x21));
        assert_eq!(s.elevated_card, Color32::from_rgb(0x23, 0x26, 0x2e));
        assert_eq!(s.elevated_card_hover, Color32::from_rgb(0x2d, 0x32, 0x3d));
        assert_eq!(s.header_solid, Color32::from_rgb(0x17, 0x1d, 0x25));
        assert_eq!(s.header_glass, Color32::from_rgba_unmultiplied(0x0e, 0x14, 0x1b, 0xe6));
        assert!(s.header_glass.a() > 0 && s.header_glass.a() < 255);
        assert_eq!(s.left_sidebar, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(s.right_qam_sidebar, Color32::from_rgb(0x23, 0x26, 0x2e));
        assert_eq!(s.footer_bar, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(s.modal_scrim, Color32::from_rgba_unmultiplied(0x06, 0x0a, 0x0e, 0xb8));
        assert_eq!(s.divider, Color32::from_rgb(0x3d, 0x44, 0x50));
        assert_eq!(s.text_secondary, Color32::from_rgb(0xb8, 0xbc, 0xbf));
        assert_eq!(s.text_muted, Color32::from_rgb(0x8b, 0x92, 0x9a));
        assert_eq!(s.text_on_light_focus, Color32::from_rgb(0x0e, 0x14, 0x1b));

        assert_eq!(i.focused_button_fill, Color32::from_rgb(0xff, 0xff, 0xff));
        assert_eq!(i.focused_button_text, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(i.inactive_control_fill, Color32::from_rgb(0x1d, 0x1f, 0x23));
        assert_eq!(i.hovered_control_fill, Color32::from_rgb(0x2d, 0x32, 0x3d));
        assert_eq!(i.play_green, Color32::from_rgb(0x59, 0xbf, 0x40));
        assert_eq!(i.install_blue, Color32::from_rgb(0x1a, 0x9f, 0xff));
    }

    #[test]
    fn palette_wcag_contrast() {
        let t = SteamSkinTokens::steam_game_mode();
        let s = &t.surfaces;
        let i = &t.interactive;

        // Primary text on all major dark surfaces must exceed WCAG AAA (7.0:1).
        for surface in [s.canvas, s.elevated_card, s.left_sidebar, s.right_qam_sidebar, s.footer_bar] {
            let ratio = contrast_ratio(s.text_primary, surface);
            assert!(ratio >= 7.0, "primary text contrast too low: {ratio:.2}");
        }

        // Secondary & muted text on dark surfaces must meet WCAG AA (4.5:1).
        for surface in [s.canvas, s.elevated_card, s.left_sidebar] {
            assert!(contrast_ratio(s.text_secondary, surface) >= 4.5);
            assert!(contrast_ratio(s.text_muted, surface) >= 4.5);
        }

        // Focused white button + dark text, Play green CTA, and Install blue CTA must meet WCAG AA.
        assert!(contrast_ratio(i.focused_button_text, i.focused_button_fill) >= 15.0);
        assert!(contrast_ratio(i.play_green_text, i.play_green) >= 4.5);
        assert!(contrast_ratio(i.install_blue_text, i.install_blue) >= 4.5);
    }

    #[test]
    fn geometry_proportions_and_chrome_metrics() {
        let t = SteamSkinTokens::steam_game_mode();

        // Exact Steam Deck / SteamOS chrome widths and heights.
        assert_eq!(t.chrome.left_sidebar_width, 320.0);
        assert_eq!(t.chrome.right_qam_width, 380.0);
        assert_eq!(t.chrome.footer_height, 48.0);
        assert!(t.chrome.header_height > 0.0);

        // Exact 2:3 vertical cover aspect ratio (600:900).
        assert_eq!(t.library.cover_source_width, 600.0);
        assert_eq!(t.library.cover_source_height, 900.0);
        assert!((t.library.cover_aspect_ratio - (2.0 / 3.0)).abs() < 1e-6);
        assert!((t.cover_height_for_width(200.0) - 300.0).abs() < 1e-4);
        assert!((t.cover_width_for_height(300.0) - 200.0).abs() < 1e-4);

        // Home hero carousel & monotonically darkening gradient scrim.
        assert!(t.library.home_hero_height >= 280.0);
        assert!(t.library.home_hero_scrim_top.a() < t.library.home_hero_scrim_mid.a());
        assert!(t.library.home_hero_scrim_mid.a() < t.library.home_hero_scrim_bottom.a());
        assert_eq!(t.library.home_hero_scrim_bottom, t.surfaces.canvas);

        // Game detail Hero banner & overlaid title/Play/Manage action bar metrics.
        assert!(t.detail.hero_banner_height >= 300.0);
        assert!(t.detail.action_bar_overlay_offset > 0.0);
        assert!(t.detail.action_bar_overlay_offset < t.detail.hero_banner_height);
        assert!(t.detail.primary_cta_height >= 40.0);
        assert!(t.detail.manage_button_size >= 40.0);

        // Tab strip pill spacing & focus ring thickness.
        assert!(t.library.tab_strip_pill_gap > 0.0);
        assert!(t.library.tab_strip_pill_padding_x > t.library.tab_strip_pill_padding_y);
        assert_eq!(t.interactive.focus_ring_width, 2.0);
    }

    #[test]
    fn apply_steam_skin_visuals_idempotent() {
        let mut once = Style::default();
        apply_steam_skin_visuals(&mut once, 1.0);

        let mut twice = once.clone();
        apply_steam_skin_visuals(&mut twice, 1.0);
        assert_style_eq(&once, &twice);

        // Also idempotent at non-1.0 scale and after dirtying the style first.
        let mut scaled_once = Style::default();
        scaled_once.visuals.panel_fill = Color32::RED;
        scaled_once.spacing.item_spacing = vec2(99.0, 99.0);
        apply_steam_skin_visuals(&mut scaled_once, 1.25);

        let mut scaled_twice = scaled_once.clone();
        apply_steam_skin_visuals(&mut scaled_twice, 1.25);
        assert_style_eq(&scaled_once, &scaled_twice);

        // Non-finite scale falls back cleanly to 1.0.
        let mut nan_style = Style::default();
        apply_steam_skin_visuals(&mut nan_style, f32::NAN);
        assert_style_eq(&once, &nan_style);
    }

    #[test]
    fn apply_steam_skin_visuals_sets_expected_tokens() {
        let mut style = Style::default();
        apply_steam_skin_visuals(&mut style, 1.0);

        let t = SteamSkinTokens::steam_game_mode();
        assert_eq!(style.visuals.panel_fill, t.surfaces.canvas);
        assert_eq!(style.visuals.window_fill, t.surfaces.left_sidebar);
        assert_eq!(style.visuals.extreme_bg_color, t.surfaces.footer_bar);
        assert_eq!(style.visuals.faint_bg_color, t.surfaces.elevated_card);
        assert_eq!(style.visuals.widgets.active.bg_fill, t.interactive.focused_button_fill);
        assert_eq!(style.visuals.widgets.active.fg_stroke.color, t.interactive.focused_button_text);
        assert_eq!(style.visuals.selection.stroke.width, t.interactive.focus_ring_width);
        assert!(!style.interaction.selectable_labels);

        // Text hierarchy: Heading > Body >= Button > Small.
        let heading = style.text_styles[&TextStyle::Heading].size;
        let body = style.text_styles[&TextStyle::Body].size;
        let button = style.text_styles[&TextStyle::Button].size;
        let small = style.text_styles[&TextStyle::Small].size;
        assert!(heading > body);
        assert!(body >= button);
        assert!(button > small);
    }

    #[test]
    fn apply_steam_skin_visuals_preserves_44px_interact_floor_across_scales() {
        for scale in [0.67_f32, 1.0, 1.5, 0.0, -1.0, f32::NAN, f32::INFINITY] {
            let mut style = Style::default();
            apply_steam_skin_visuals(&mut style, scale);
            assert!(
                style.spacing.interact_size.x >= 44.0 && style.spacing.interact_size.y >= 44.0,
                "scale={scale:?}: interact_size {:?} must remain >= 44px",
                style.spacing.interact_size
            );
            assert!(style.spacing.interact_size.x.is_finite() && style.spacing.interact_size.y.is_finite());
        }
    }
}
