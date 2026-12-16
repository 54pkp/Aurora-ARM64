//! Big Picture / Steam Game Mode theme metadata, accent presets, and WCAG 2.1
//! accessibility contrast enforcement (`S09` 1080p 150% handheld scaling).
//!
//! Provides:
//! - Localized metadata (`en` and `zh-CN`) and curated accent presets for the
//!   built-in Game Mode themes (`Default`, `Metro`, `Adwaita`, `Square`,
//!   `HighContrast`).
//! - WCAG 2.1 relative luminance and contrast-ratio calculations
//!   (`relative_luminance`, `contrast_ratio`) with alpha compositing support.
//! - `enforce_high_contrast_tokens` to guarantee legibility thresholds for
//!   focus rings (`>= 3.0:1`), primary text (`>= 4.5:1`), muted captions
//!   (`>= 4.5:1`), and destructive warning buttons (`>= 4.5:1` text on fill,
//!   `>= 3.0:1` fill/border separation) at 1080p 150% handheld scaling.

#![allow(dead_code)]

use egui::Color32;
use i18n::Lang;
use ui::Theme;

/// WCAG 2.1 AA minimum contrast ratio for normal-sized text and captions.
pub const MIN_TEXT_CONTRAST: f32 = 4.5;

/// WCAG 2.1 AA minimum contrast ratio for large text (18pt+ / 14pt+ bold).
pub const MIN_LARGE_TEXT_CONTRAST: f32 = 3.0;

/// WCAG 2.1 AA minimum contrast ratio for non-text UI components and focus rings.
pub const MIN_FOCUS_RING_CONTRAST: f32 = 3.0;

/// WCAG 2.1 AAA target contrast ratio preferred for primary text in high-contrast mode.
pub const HIGH_CONTRAST_TEXT_TARGET: f32 = 7.0;

/// Reference handheld display width in physical pixels (1080p).
pub const HANDHELD_REFERENCE_WIDTH: u32 = 1920;

/// Reference handheld display height in physical pixels (1080p).
pub const HANDHELD_REFERENCE_HEIGHT: u32 = 1080;

/// Default UI scale factor at 1080p on handheld screens (150% = 1280x720 logical dp).
pub const HANDHELD_SCALE_FACTOR: f32 = 1.5;

/// Minimum logical focus ring thickness in dp (4.5 physical px at 150% scaling).
pub const MIN_FOCUS_RING_STROKE_PX: f32 = 3.0;

/// Bold logical focus ring thickness in dp for high-contrast mode (6.0 physical px at 150%).
pub const HIGH_CONTRAST_FOCUS_RING_STROKE_PX: f32 = 4.0;

const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// Shared SteamOS Game Mode `sp.css` palette constants aligned with [`super::steam_sp_tokens::SpPalette`].
pub const STEAM_BG_DEEP: Color32 = hex(0x0E141B);
pub const STEAM_CANVAS: Color32 = hex(0x141A21);
pub const STEAM_SURFACE: Color32 = hex(0x23262E);
pub const STEAM_BORDER: Color32 = hex(0x3D4450);
pub const STEAM_ACCENT_BLUE: Color32 = hex(0x1A9FFF);
pub const STEAM_PLAY_GREEN: Color32 = hex(0x59BF40);

/// Built-in Big Picture / Steam Game Mode theme identities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ThemeKind {
    #[default]
    Default,
    Metro,
    Adwaita,
    Square,
    HighContrast,
}

impl ThemeKind {
    /// All built-in Game Mode themes in display order.
    pub const ALL: [Self; 5] = [
        Self::Default,
        Self::Metro,
        Self::Adwaita,
        Self::Square,
        Self::HighContrast,
    ];

    /// Stable machine identifier for persistence and theme selection.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Metro => "metro",
            Self::Adwaita => "adwaita",
            Self::Square => "square",
            Self::HighContrast => "high_contrast",
        }
    }

    /// Resolve a `ThemeKind` from a persisted or CLI identifier.
    pub fn from_id(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "default" | "aurora" | "nevko" => Some(Self::Default),
            "metro" => Some(Self::Metro),
            "adwaita" => Some(Self::Adwaita),
            "square" => Some(Self::Square),
            "high_contrast" | "high-contrast" | "highcontrast" => Some(Self::HighContrast),
            _ => None,
        }
    }

    /// Static localized metadata and accent presets for this theme.
    pub const fn metadata(self) -> &'static ThemeMetadata {
        metadata(self)
    }

    /// Localized display name for the given UI language.
    pub fn display_name(self, lang: Lang) -> &'static str {
        self.metadata().display_name(lang)
    }
}

/// A curated accent color preset belonging to a theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccentPreset {
    pub id: &'static str,
    pub name_en: &'static str,
    pub name_zh_cn: &'static str,
    pub primary: Color32,
    pub secondary: Color32,
    pub on_accent: Color32,
}

impl AccentPreset {
    /// Localized display name for `lang` (Simplified Chinese for `zh-CN`, English fallback).
    pub const fn display_name(&self, lang: Lang) -> &'static str {
        match lang {
            Lang::SimplifiedChinese => self.name_zh_cn,
            _ => self.name_en,
        }
    }
}

/// Localized metadata and accent palette choices for a built-in Game Mode theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeMetadata {
    pub kind: ThemeKind,
    pub id: &'static str,
    pub name_en: &'static str,
    pub name_zh_cn: &'static str,
    pub summary_en: &'static str,
    pub summary_zh_cn: &'static str,
    pub dark_default: bool,
    pub high_contrast: bool,
    pub corner_radius: u8,
    pub accents: &'static [AccentPreset],
}

impl ThemeMetadata {
    /// Localized display name for `lang`.
    pub const fn display_name(&self, lang: Lang) -> &'static str {
        match lang {
            Lang::SimplifiedChinese => self.name_zh_cn,
            _ => self.name_en,
        }
    }

    /// Localized short description for `lang`.
    pub const fn summary(&self, lang: Lang) -> &'static str {
        match lang {
            Lang::SimplifiedChinese => self.summary_zh_cn,
            _ => self.summary_en,
        }
    }

    /// The theme's primary default accent preset.
    pub const fn default_accent(&self) -> AccentPreset {
        self.accents[0]
    }

    /// Look up an accent preset by its machine ID (case-insensitive).
    pub fn accent_by_id(&self, id: &str) -> Option<AccentPreset> {
        self.accents
            .iter()
            .copied()
            .find(|preset| preset.id.eq_ignore_ascii_case(id.trim()))
    }
}

const DEFAULT_ACCENTS: &[AccentPreset] = &[
    AccentPreset {
        id: "steam_blue",
        name_en: "Steam Blue",
        name_zh_cn: "经典蓝",
        primary: hex(0x1A9FFF),
        secondary: hex(0x52B8FF),
        on_accent: hex(0x041320),
    },
    AccentPreset {
        id: "electric_violet",
        name_en: "Electric Violet",
        name_zh_cn: "电光紫",
        primary: hex(0x8B7CFF),
        secondary: hex(0xA99BFF),
        on_accent: hex(0x0C0920),
    },
    AccentPreset {
        id: "aurora_mint",
        name_en: "Aurora Mint",
        name_zh_cn: "极光青",
        primary: hex(0x2DD4BF),
        secondary: hex(0x5EEAD4),
        on_accent: hex(0x04201C),
    },
];

const METRO_ACCENTS: &[AccentPreset] = &[
    AccentPreset {
        id: "metro_purple",
        name_en: "Metro Purple",
        name_zh_cn: "磁贴紫",
        primary: hex(0x946BFF),
        secondary: hex(0xB191FF),
        on_accent: hex(0x0B051A),
    },
    AccentPreset {
        id: "cobalt_blue",
        name_en: "Cobalt Blue",
        name_zh_cn: "钴蓝",
        primary: hex(0x3FA9FF),
        secondary: hex(0x70C2FF),
        on_accent: hex(0x041322),
    },
    AccentPreset {
        id: "crimson",
        name_en: "Crimson",
        name_zh_cn: "绯红",
        primary: hex(0xFF5C6C),
        secondary: hex(0xFF8591),
        on_accent: hex(0x1A0407),
    },
];

const ADWAITA_ACCENTS: &[AccentPreset] = &[
    AccentPreset {
        id: "adwaita_blue",
        name_en: "Adwaita Blue",
        name_zh_cn: "原生蓝",
        primary: hex(0x62A0EA),
        secondary: hex(0x8BC0F7),
        on_accent: hex(0x061529),
    },
    AccentPreset {
        id: "adwaita_teal",
        name_en: "Adwaita Teal",
        name_zh_cn: "青碧",
        primary: hex(0x5BC8AF),
        secondary: hex(0x82DCC7),
        on_accent: hex(0x051E19),
    },
    AccentPreset {
        id: "adwaita_green",
        name_en: "Adwaita Green",
        name_zh_cn: "翠绿",
        primary: hex(0x57E389),
        secondary: hex(0x8FF0A4),
        on_accent: hex(0x052010),
    },
];

const SQUARE_ACCENTS: &[AccentPreset] = &[
    AccentPreset {
        id: "steam_blue",
        name_en: "Steam Blue",
        name_zh_cn: "经典蓝",
        primary: hex(0x1A9FFF),
        secondary: hex(0x52B8FF),
        on_accent: hex(0x041320),
    },
    AccentPreset {
        id: "classic_sky",
        name_en: "Classic Sky",
        name_zh_cn: "天青蓝",
        primary: hex(0x66C0F4),
        secondary: hex(0x93D5FA),
        on_accent: hex(0x081826),
    },
    AccentPreset {
        id: "oled_crisp",
        name_en: "OLED Crisp",
        name_zh_cn: "纯净白",
        primary: hex(0xF5F5F5),
        secondary: hex(0xD4D4D8),
        on_accent: hex(0x000000),
    },
];

const HIGH_CONTRAST_ACCENTS: &[AccentPreset] = &[
    AccentPreset {
        id: "high_vis_gold",
        name_en: "High-Vis Gold",
        name_zh_cn: "高能金",
        primary: hex(0xFFD84D),
        secondary: hex(0xFFE785),
        on_accent: hex(0x000000),
    },
    AccentPreset {
        id: "electric_cyan",
        name_en: "Electric Cyan",
        name_zh_cn: "高亮青",
        primary: hex(0x5CE1FF),
        secondary: hex(0x99EEFF),
        on_accent: hex(0x000000),
    },
    AccentPreset {
        id: "pure_white",
        name_en: "Pure White",
        name_zh_cn: "纯白",
        primary: hex(0xFFFFFF),
        secondary: hex(0xE2E8F0),
        on_accent: hex(0x000000),
    },
];

const ALL_METADATA: [ThemeMetadata; 5] = [
    ThemeMetadata {
        kind: ThemeKind::Default,
        id: "default",
        name_en: "Aurora Default",
        name_zh_cn: "极光默认",
        summary_en: "Balanced slate palette with Steam blue accents for handheld and TV.",
        summary_zh_cn: "适配掌机与大屏的深灰蓝主题，配以经典蓝色高亮。",
        dark_default: true,
        high_contrast: false,
        corner_radius: 9,
        accents: DEFAULT_ACCENTS,
    },
    ThemeMetadata {
        kind: ThemeKind::Metro,
        id: "metro",
        name_en: "Metro",
        name_zh_cn: "现代磁贴 (Metro)",
        summary_en: "Flat black surfaces, sharp corners, and bold solid focus accents.",
        summary_zh_cn: "纯黑平面与直角设计，搭配醒目的纯色焦点高亮。",
        dark_default: true,
        high_contrast: false,
        corner_radius: 0,
        accents: METRO_ACCENTS,
    },
    ThemeMetadata {
        kind: ThemeKind::Adwaita,
        id: "adwaita",
        name_en: "Adwaita",
        name_zh_cn: "Adwaita 原生",
        summary_en: "GNOME-inspired soft surfaces with rounded controls and calm contrast.",
        summary_zh_cn: "源自 GNOME 风格的柔和圆角界面与舒适对比度。",
        dark_default: true,
        high_contrast: false,
        corner_radius: 12,
        accents: ADWAITA_ACCENTS,
    },
    ThemeMetadata {
        kind: ThemeKind::Square,
        id: "square",
        name_en: "Aurora Square",
        name_zh_cn: "极光直角",
        summary_en: "Aurora palette with crisp 0px square corners for clean handheld framing.",
        summary_zh_cn: "保留极光配色并采用 0px 锐利直角，呈现利落掌机边框。",
        dark_default: true,
        high_contrast: false,
        corner_radius: 0,
        accents: SQUARE_ACCENTS,
    },
    ThemeMetadata {
        kind: ThemeKind::HighContrast,
        id: "high_contrast",
        name_en: "High Contrast",
        name_zh_cn: "高对比度",
        summary_en: "WCAG AA/AAA legibility with thick focus rings tuned for 1080p 150% handheld screens.",
        summary_zh_cn: "遵循 WCAG 无障碍高对比度标准，加粗焦点框以适配 1080p 150% 掌机缩放。",
        dark_default: true,
        high_contrast: true,
        corner_radius: 6,
        accents: HIGH_CONTRAST_ACCENTS,
    },
];

/// Return localized metadata for a specific [`ThemeKind`].
pub const fn metadata(kind: ThemeKind) -> &'static ThemeMetadata {
    match kind {
        ThemeKind::Default => &ALL_METADATA[0],
        ThemeKind::Metro => &ALL_METADATA[1],
        ThemeKind::Adwaita => &ALL_METADATA[2],
        ThemeKind::Square => &ALL_METADATA[3],
        ThemeKind::HighContrast => &ALL_METADATA[4],
    }
}

/// Return all built-in Game Mode theme metadata entries in display order.
pub const fn all_metadata() -> &'static [ThemeMetadata] {
    &ALL_METADATA
}

/// Resolved Big Picture color and focus-ring tokens for handheld/TV rendering.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BigPictureTokens {
    pub dark: bool,
    /// Primary canvas background.
    pub bg: Color32,
    /// Card and panel surface background.
    pub surface: Color32,
    /// Raised control and modal background.
    pub raised: Color32,
    /// Primary foreground text on `bg`, `surface`, and `raised`.
    pub text_primary: Color32,
    /// Muted caption and secondary metadata text on `bg`, `surface`, and `raised`.
    pub text_muted: Color32,
    /// Controller focus ring stroke color.
    pub focus_ring: Color32,
    /// Logical focus ring stroke width in dp (multiplied by display scale factor).
    pub focus_ring_stroke_px: f32,
    /// Destructive warning button fill background.
    pub danger_bg: Color32,
    /// Destructive warning button foreground text drawn over `danger_bg`.
    pub danger_fg: Color32,
    /// Destructive warning text/icon drawn directly over neutral surfaces.
    pub danger_text: Color32,
    /// Primary interactive accent fill.
    pub accent: Color32,
    /// Foreground text drawn over `accent`.
    pub on_accent: Color32,
    /// Structural border and divider color.
    pub border: Color32,
}

impl BigPictureTokens {
    /// Extract Big Picture tokens from a general Aurora [`ui::Theme`].
    pub fn from_theme(theme: &Theme) -> Self {
        let bg = opaque(theme.bg);
        let surface = opaque(theme.surface);
        let raised = opaque(theme.raised);
        let danger_bg = opaque(theme.danger_fill());
        let danger_fg = best_bw_for(danger_bg);
        Self {
            dark: theme.dark,
            bg,
            surface,
            raised,
            text_primary: composite_over(theme.text, bg),
            text_muted: composite_over(theme.text_dim, bg),
            focus_ring: composite_over(theme.accent, bg),
            focus_ring_stroke_px: MIN_FOCUS_RING_STROKE_PX,
            danger_bg,
            danger_fg,
            danger_text: composite_over(theme.danger, bg),
            accent: opaque(theme.accent),
            on_accent: composite_over(theme.on_accent, opaque(theme.accent)),
            border: composite_over(theme.border, bg),
        }
    }

    /// Physical focus ring stroke width in pixels at `scale_factor` (e.g. `1.5` for 1080p 150%).
    pub fn scaled_focus_ring_px(&self, scale_factor: f32) -> f32 {
        let scale = scale_factor.max(1.0);
        self.focus_ring_stroke_px.max(MIN_FOCUS_RING_STROKE_PX) * scale
    }

    /// SteamOS Game Mode `sp.css`-calibrated token set (`#0e141b`, `#141a21`,
    /// `#23262e`, `#3d4450`, `#1a9fff`, `#59bf40`) guaranteed to satisfy WCAG 2.1 AA.
    pub fn steam_game_mode() -> Self {
        Self {
            dark: true,
            bg: STEAM_BG_DEEP,
            surface: STEAM_CANVAS,
            raised: STEAM_SURFACE,
            text_primary: hex(0xDCDEDF),
            text_muted: hex(0x8B929A),
            focus_ring: Color32::WHITE,
            focus_ring_stroke_px: MIN_FOCUS_RING_STROKE_PX,
            danger_bg: hex(0xC62828),
            danger_fg: Color32::WHITE,
            danger_text: hex(0xFF7A70),
            accent: STEAM_ACCENT_BLUE,
            on_accent: STEAM_BG_DEEP,
            border: STEAM_BORDER,
        }
    }
}

/// Legibility audit report produced by [`audit_legibility`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LegibilityReport {
    pub primary_text_ratio: f32,
    pub muted_caption_ratio: f32,
    pub focus_ring_ratio: f32,
    pub danger_button_text_ratio: f32,
    pub danger_button_surface_ratio: f32,
    pub danger_text_ratio: f32,
    pub on_accent_ratio: f32,
    pub focus_ring_stroke_px: f32,
}

impl LegibilityReport {
    /// Whether every audited token meets WCAG 2.1 AA thresholds (`>= 4.5:1` for text,
    /// `>= 3.0:1` for focus rings) and minimum handheld focus ring thickness.
    pub fn passes_wcag_aa(&self) -> bool {
        self.primary_text_ratio >= MIN_TEXT_CONTRAST
            && self.muted_caption_ratio >= MIN_TEXT_CONTRAST
            && self.focus_ring_ratio >= MIN_FOCUS_RING_CONTRAST
            && self.danger_button_text_ratio >= MIN_TEXT_CONTRAST
            && self.danger_text_ratio >= MIN_TEXT_CONTRAST
            && self.on_accent_ratio >= MIN_TEXT_CONTRAST
            && self.focus_ring_stroke_px >= MIN_FOCUS_RING_STROKE_PX
    }

    /// Whether high-contrast requirements (including destructive button separation and
    /// thick focus ring stroke at 1080p 150% scaling) are fully satisfied.
    pub fn passes_high_contrast(&self) -> bool {
        self.passes_wcag_aa()
            && self.danger_button_surface_ratio >= MIN_FOCUS_RING_CONTRAST
            && self.focus_ring_stroke_px >= HIGH_CONTRAST_FOCUS_RING_STROKE_PX
    }
}

/// Convert a single 8-bit sRGB channel to linear light per WCAG 2.1 / IEC 61966-2-1.
fn srgb_channel_to_linear(channel: u8) -> f64 {
    let s = f64::from(channel) / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

/// Compute the WCAG 2.1 relative luminance `L` in `[0.0, 1.0]` for an opaque sRGB color.
pub fn relative_luminance(color: Color32) -> f32 {
    let [r, g, b, _] = color.to_srgba_unmultiplied();
    relative_luminance_rgb(r, g, b) as f32
}

fn relative_luminance_rgb(r: u8, g: u8, b: u8) -> f64 {
    0.2126 * srgb_channel_to_linear(r)
        + 0.7152 * srgb_channel_to_linear(g)
        + 0.0722 * srgb_channel_to_linear(b)
}

/// Flatten a `Color32` to opaque sRGB using its unmultiplied RGB channels.
fn opaque(color: Color32) -> Color32 {
    let [r, g, b, _] = color.to_srgba_unmultiplied();
    Color32::from_rgb(r, g, b)
}

/// Alpha-composite `fg` over opaque `bg` in sRGB space.
fn composite_over(fg: Color32, bg: Color32) -> Color32 {
    let [fr, fg_c, fb, fa] = fg.to_srgba_unmultiplied();
    if fa == 255 {
        return Color32::from_rgb(fr, fg_c, fb);
    }
    let [br, bg_c, bb, _] = bg.to_srgba_unmultiplied();
    let alpha = f64::from(fa) / 255.0;
    let inv = 1.0 - alpha;
    let blend = |f: u8, b: u8| -> u8 {
        (f64::from(f) * alpha + f64::from(b) * inv)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgb(blend(fr, br), blend(fg_c, bg_c), blend(fb, bb))
}

/// Compute the WCAG 2.1 contrast ratio `(L1 + 0.05) / (L2 + 0.05)` in `[1.0, 21.0]`.
///
/// If `fg` is semi-transparent (`alpha < 255`), it is composited over `bg` before
/// evaluating luminance so translucent caption tokens are measured accurately.
pub fn contrast_ratio(fg: Color32, bg: Color32) -> f32 {
    let bg_opaque = opaque(bg);
    let fg_eff = composite_over(fg, bg_opaque);
    let [fr, fg_c, fb, _] = fg_eff.to_srgba_unmultiplied();
    let [br, bg_c, bb, _] = bg_opaque.to_srgba_unmultiplied();
    let l1 = relative_luminance_rgb(fr, fg_c, fb);
    let l2 = relative_luminance_rgb(br, bg_c, bb);
    let (lighter, darker) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    ((lighter + 0.05) / (darker + 0.05)) as f32
}

fn min_contrast_against(fg: Color32, backgrounds: &[Color32]) -> f32 {
    backgrounds
        .iter()
        .copied()
        .map(|bg| contrast_ratio(fg, bg))
        .fold(f32::INFINITY, f32::min)
}

fn lerp_rgb(from: Color32, to: Color32, t: f32) -> Color32 {
    let [r0, g0, b0, _] = from.to_srgba_unmultiplied();
    let [r1, g1, b1, _] = to.to_srgba_unmultiplied();
    let t = t.clamp(0.0, 1.0);
    let mix = |a: u8, b: u8| -> u8 {
        (f32::from(a) + (f32::from(b) - f32::from(a)) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgb(mix(r0, r1), mix(g0, g1), mix(b0, b1))
}

fn best_bw_for(bg: Color32) -> Color32 {
    if contrast_ratio(Color32::WHITE, bg) >= contrast_ratio(Color32::BLACK, bg) {
        Color32::WHITE
    } else {
        Color32::BLACK
    }
}

/// Binary-search the closest color along `from -> target` that reaches `min_ratio`
/// against every surface in `backgrounds`.
fn blend_toward_contrast(
    from: Color32,
    target: Color32,
    backgrounds: &[Color32],
    min_ratio: f32,
) -> Option<Color32> {
    if min_contrast_against(target, backgrounds) < min_ratio {
        return None;
    }
    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    for _ in 0..16 {
        let mid = 0.5 * (lo + hi);
        let cand = lerp_rgb(from, target, mid);
        if min_contrast_against(cand, backgrounds) >= min_ratio {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    Some(lerp_rgb(from, target, hi))
}

/// Adjust `color` minimally toward light or dark so it meets `min_ratio` against
/// all `backgrounds`, preserving hue wherever possible.
fn ensure_contrast(
    color: Color32,
    backgrounds: &[Color32],
    min_ratio: f32,
    prefer_light: bool,
) -> Color32 {
    let base = opaque(color);
    if min_contrast_against(base, backgrounds) >= min_ratio {
        return base;
    }
    let (primary_target, fallback_target) = if prefer_light {
        (Color32::WHITE, Color32::BLACK)
    } else {
        (Color32::BLACK, Color32::WHITE)
    };
    if let Some(adjusted) = blend_toward_contrast(base, primary_target, backgrounds, min_ratio) {
        return adjusted;
    }
    if let Some(adjusted) = blend_toward_contrast(base, fallback_target, backgrounds, min_ratio) {
        return adjusted;
    }
    if min_contrast_against(Color32::WHITE, backgrounds)
        >= min_contrast_against(Color32::BLACK, backgrounds)
    {
        Color32::WHITE
    } else {
        Color32::BLACK
    }
}

/// Guarantee `fg` meets `min_ratio` against a single opaque `bg`.
///
/// Since `max(CR(WHITE, bg), CR(BLACK, bg)) >= sqrt(21) ≈ 4.5826 > 4.5`, any
/// `min_ratio <= 4.5` is mathematically guaranteed to succeed for every `bg`.
fn ensure_contrast_pair(fg: Color32, bg: Color32, min_ratio: f32) -> Color32 {
    let base = composite_over(fg, bg);
    if contrast_ratio(base, bg) >= min_ratio {
        return base;
    }
    let target = best_bw_for(bg);
    blend_toward_contrast(base, target, &[bg], min_ratio).unwrap_or(target)
}

/// Enforce WCAG 2.1 high-contrast legibility tokens for Big Picture (`S09` accessibility).
///
/// Guarantees:
/// - `text_primary`: `>= 4.5:1` (targeting `7.0:1` AAA where achievable) against `bg`, `surface`, and `raised`.
/// - `text_muted`: `>= 4.5:1` against `bg`, `surface`, and `raised`.
/// - `focus_ring`: `>= 3.0:1` against `bg`, `surface`, and `raised`, with stroke `>= 4.0` dp (`6.0` px at 1080p 150%).
/// - `danger_bg`: `>= 3.0:1` separation from `bg` and `surface`.
/// - `danger_fg`: `>= 4.5:1` against `danger_bg`.
/// - `danger_text`: `>= 4.5:1` against `bg`, `surface`, and `raised`.
/// - `on_accent`: `>= 4.5:1` against `accent`.
/// - `border`: `>= 3.0:1` against `bg` and `surface`.
pub fn enforce_high_contrast_tokens(tokens: BigPictureTokens) -> BigPictureTokens {
    let bg = opaque(tokens.bg);
    let surface = opaque(tokens.surface);
    let raised = opaque(tokens.raised);
    let surfaces = [bg, surface, raised];
    let bg_and_surface = [bg, surface];
    let prefer_light = relative_luminance(bg) < 0.35;

    let text_primary_aaa = ensure_contrast(
        composite_over(tokens.text_primary, bg),
        &surfaces,
        HIGH_CONTRAST_TEXT_TARGET,
        prefer_light,
    );
    let text_primary = if min_contrast_against(text_primary_aaa, &surfaces) >= MIN_TEXT_CONTRAST {
        text_primary_aaa
    } else {
        ensure_contrast(
            composite_over(tokens.text_primary, bg),
            &surfaces,
            MIN_TEXT_CONTRAST,
            prefer_light,
        )
    };

    let text_muted = ensure_contrast(
        composite_over(tokens.text_muted, bg),
        &surfaces,
        MIN_TEXT_CONTRAST,
        prefer_light,
    );

    let focus_ring = ensure_contrast(
        composite_over(tokens.focus_ring, bg),
        &surfaces,
        MIN_FOCUS_RING_CONTRAST,
        prefer_light,
    );

    let danger_bg = ensure_contrast(
        composite_over(tokens.danger_bg, bg),
        &bg_and_surface,
        MIN_FOCUS_RING_CONTRAST,
        prefer_light,
    );
    let danger_fg = ensure_contrast_pair(tokens.danger_fg, danger_bg, MIN_TEXT_CONTRAST);
    let danger_text = ensure_contrast(
        composite_over(tokens.danger_text, bg),
        &surfaces,
        MIN_TEXT_CONTRAST,
        prefer_light,
    );

    let accent = opaque(tokens.accent);
    let on_accent = ensure_contrast_pair(tokens.on_accent, accent, MIN_TEXT_CONTRAST);
    let border = ensure_contrast(
        composite_over(tokens.border, bg),
        &bg_and_surface,
        MIN_FOCUS_RING_CONTRAST,
        prefer_light,
    );

    BigPictureTokens {
        dark: prefer_light,
        bg,
        surface,
        raised,
        text_primary,
        text_muted,
        focus_ring,
        focus_ring_stroke_px: tokens
            .focus_ring_stroke_px
            .max(HIGH_CONTRAST_FOCUS_RING_STROKE_PX),
        danger_bg,
        danger_fg,
        danger_text,
        accent,
        on_accent,
        border,
    }
}

/// Build the resolved [`BigPictureTokens`] for a built-in [`ThemeKind`] and optional accent preset.
pub fn tokens_for_preset(kind: ThemeKind, accent_id: Option<&str>) -> BigPictureTokens {
    let meta = metadata(kind);
    let accent_preset = accent_id
        .and_then(|id| meta.accent_by_id(id))
        .unwrap_or_else(|| meta.default_accent());

    let tokens = match kind {
        ThemeKind::Default => BigPictureTokens {
            dark: true,
            bg: hex(0x1A2129),
            surface: hex(0x20272F),
            raised: hex(0x272D36),
            text_primary: hex(0xE4E8EC),
            text_muted: hex(0x9BA3AD),
            focus_ring: accent_preset.primary,
            focus_ring_stroke_px: MIN_FOCUS_RING_STROKE_PX,
            danger_bg: hex(0xC62828),
            danger_fg: Color32::WHITE,
            danger_text: hex(0xFF7A70),
            accent: accent_preset.primary,
            on_accent: accent_preset.on_accent,
            border: hex(0x3B4552),
        },
        ThemeKind::Metro => BigPictureTokens {
            dark: true,
            bg: hex(0x000000),
            surface: hex(0x1F1F1F),
            raised: hex(0x141414),
            text_primary: Color32::WHITE,
            text_muted: hex(0xA6A6A6),
            focus_ring: accent_preset.primary,
            focus_ring_stroke_px: MIN_FOCUS_RING_STROKE_PX,
            danger_bg: hex(0xC81927),
            danger_fg: Color32::WHITE,
            danger_text: hex(0xFF6B78),
            accent: accent_preset.primary,
            on_accent: accent_preset.on_accent,
            border: hex(0x4A4A4A),
        },
        ThemeKind::Adwaita => BigPictureTokens {
            dark: true,
            bg: hex(0x222226),
            surface: hex(0x303036),
            raised: hex(0x36363A),
            text_primary: Color32::WHITE,
            text_muted: hex(0xB4B4BC),
            focus_ring: accent_preset.primary,
            focus_ring_stroke_px: MIN_FOCUS_RING_STROKE_PX,
            danger_bg: hex(0xC01C28),
            danger_fg: Color32::WHITE,
            danger_text: hex(0xFF938C),
            accent: accent_preset.primary,
            on_accent: accent_preset.on_accent,
            border: hex(0x525259),
        },
        ThemeKind::Square => BigPictureTokens {
            dark: true,
            bg: hex(0x1A2129),
            surface: hex(0x20272F),
            raised: hex(0x272D36),
            text_primary: hex(0xE8ECF0),
            text_muted: hex(0x9CA4AE),
            focus_ring: accent_preset.primary,
            focus_ring_stroke_px: MIN_FOCUS_RING_STROKE_PX,
            danger_bg: hex(0xC62828),
            danger_fg: Color32::WHITE,
            danger_text: hex(0xFF7A70),
            accent: accent_preset.primary,
            on_accent: accent_preset.on_accent,
            border: hex(0x3B4552),
        },
        ThemeKind::HighContrast => {
            let base = BigPictureTokens {
                dark: true,
                bg: hex(0x000000),
                surface: hex(0x0C0C0E),
                raised: hex(0x141418),
                text_primary: Color32::WHITE,
                text_muted: hex(0xD0D4DC),
                focus_ring: accent_preset.primary,
                focus_ring_stroke_px: HIGH_CONTRAST_FOCUS_RING_STROKE_PX,
                danger_bg: hex(0xFF6B6B),
                danger_fg: Color32::BLACK,
                danger_text: hex(0xFF8585),
                accent: accent_preset.primary,
                on_accent: accent_preset.on_accent,
                border: hex(0xA8B0BC),
            };
            enforce_high_contrast_tokens(base)
        }
    };

    tokens
}

/// Audit a [`BigPictureTokens`] set against WCAG 2.1 AA / high-contrast legibility rules.
pub fn audit_legibility(tokens: &BigPictureTokens) -> LegibilityReport {
    let surfaces = [tokens.bg, tokens.surface, tokens.raised];
    let bg_and_surface = [tokens.bg, tokens.surface];
    LegibilityReport {
        primary_text_ratio: min_contrast_against(tokens.text_primary, &surfaces),
        muted_caption_ratio: min_contrast_against(tokens.text_muted, &surfaces),
        focus_ring_ratio: min_contrast_against(tokens.focus_ring, &surfaces),
        danger_button_text_ratio: contrast_ratio(tokens.danger_fg, tokens.danger_bg),
        danger_button_surface_ratio: min_contrast_against(tokens.danger_bg, &bg_and_surface),
        danger_text_ratio: min_contrast_against(tokens.danger_text, &surfaces),
        on_accent_ratio: contrast_ratio(tokens.on_accent, tokens.accent),
        focus_ring_stroke_px: tokens.focus_ring_stroke_px,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wcag_relative_luminance_and_contrast_math_match_spec() {
        assert!((relative_luminance(Color32::BLACK) - 0.0).abs() < 1e-6);
        assert!((relative_luminance(Color32::WHITE) - 1.0).abs() < 1e-6);

        // Black on white is 21:1; identical colors are 1:1.
        assert!((contrast_ratio(Color32::WHITE, Color32::BLACK) - 21.0).abs() < 1e-4);
        assert!((contrast_ratio(Color32::BLACK, Color32::WHITE) - 21.0).abs() < 1e-4);
        assert!((contrast_ratio(hex(0x1A9FFF), hex(0x1A9FFF)) - 1.0).abs() < 1e-5);

        // Primary channel luminance weights (0.2126 R, 0.7152 G, 0.0722 B).
        assert!((relative_luminance(hex(0xFF0000)) - 0.2126).abs() < 1e-4);
        assert!((relative_luminance(hex(0x00FF00)) - 0.7152).abs() < 1e-4);
        assert!((relative_luminance(hex(0x0000FF)) - 0.0722).abs() < 1e-4);

        // Classic WCAG 2.1 AA boundary: #767676 on #FFFFFF is ~4.54:1.
        let aa_gray = contrast_ratio(hex(0x767676), Color32::WHITE);
        assert!(aa_gray >= 4.5 && aa_gray < 4.6, "expected ~4.54, got {aa_gray}");

        // Symmetry for opaque colors.
        let a = hex(0x1A2129);
        let b = hex(0x1A9FFF);
        assert!((contrast_ratio(a, b) - contrast_ratio(b, a)).abs() < 1e-5);

        // Semi-transparent foreground composited over background reduces contrast properly.
        let translucent = Color32::from_rgba_unmultiplied(255, 255, 255, 128);
        let cr_translucent = contrast_ratio(translucent, Color32::BLACK);
        assert!(cr_translucent > 3.0 && cr_translucent < 7.0, "got {cr_translucent}");
    }

    #[test]
    fn all_builtin_palettes_and_accent_presets_meet_wcag_aa_legibility() {
        for kind in ThemeKind::ALL {
            let meta = metadata(kind);
            assert!(!meta.accents.is_empty(), "{kind:?} must define accent presets");
            for accent in meta.accents {
                let tokens = tokens_for_preset(kind, Some(accent.id));
                let report = audit_legibility(&tokens);
                assert!(
                    report.passes_wcag_aa(),
                    "{kind:?} / {} failed WCAG AA legibility: {report:?}",
                    accent.id
                );
                assert!(
                    tokens.scaled_focus_ring_px(HANDHELD_SCALE_FACTOR) >= 4.5,
                    "{kind:?} focus ring too thin at 1080p 150% scaling"
                );
            }
        }

        // HighContrast preset must additionally satisfy strict high-contrast criteria.
        for accent in metadata(ThemeKind::HighContrast).accents {
            let hc = tokens_for_preset(ThemeKind::HighContrast, Some(accent.id));
            let report = audit_legibility(&hc);
            assert!(
                report.passes_high_contrast(),
                "HighContrast / {} failed high-contrast audit: {report:?}",
                accent.id
            );
            assert!(report.primary_text_ratio >= HIGH_CONTRAST_TEXT_TARGET);
            assert!(hc.scaled_focus_ring_px(HANDHELD_SCALE_FACTOR) >= 6.0);
        }
    }

    #[test]
    fn enforce_high_contrast_tokens_repairs_low_contrast_dark_and_light_palettes() {
        // Pathological dark palette: near-invisible text, dim focus ring, low-contrast danger button.
        let broken_dark = BigPictureTokens {
            dark: true,
            bg: hex(0x1A1D24),
            surface: hex(0x232730),
            raised: hex(0x2B303B),
            text_primary: hex(0x4A505E),
            text_muted: hex(0x3B404C),
            focus_ring: hex(0x2E3B4E),
            focus_ring_stroke_px: 1.0,
            danger_bg: hex(0x402022),
            danger_fg: hex(0x663034),
            danger_text: hex(0x5A2A2D),
            accent: hex(0x204060),
            on_accent: hex(0x305070),
            border: hex(0x282C36),
        };
        assert!(!audit_legibility(&broken_dark).passes_wcag_aa());

        let fixed_dark = enforce_high_contrast_tokens(broken_dark);
        let dark_report = audit_legibility(&fixed_dark);
        assert!(
            dark_report.passes_high_contrast(),
            "repaired dark palette failed high-contrast audit: {dark_report:?}"
        );

        // Pathological light palette with faint gray text and thin focus ring.
        let broken_light = BigPictureTokens {
            dark: false,
            bg: hex(0xF4F6F9),
            surface: hex(0xFFFFFF),
            raised: hex(0xEEF1F5),
            text_primary: hex(0xB0B8C4),
            text_muted: hex(0xC8D0DC),
            focus_ring: hex(0xC0D8F0),
            focus_ring_stroke_px: 1.5,
            danger_bg: hex(0xF2B8B5),
            danger_fg: hex(0xFCE8E6),
            danger_text: hex(0xE09090),
            accent: hex(0x90C2FF),
            on_accent: hex(0xFFFFFF),
            border: hex(0xE2E6EC),
        };
        assert!(!audit_legibility(&broken_light).passes_wcag_aa());

        let fixed_light = enforce_high_contrast_tokens(broken_light);
        let light_report = audit_legibility(&fixed_light);
        assert!(
            light_report.passes_high_contrast(),
            "repaired light palette failed high-contrast audit: {light_report:?}"
        );
    }

    #[test]
    fn enforce_high_contrast_tokens_guarantees_all_ui_theme_presets() {
        let mut ui_themes = Theme::presets();
        ui_themes.push(Theme::adwaita(true));
        ui_themes.push(Theme::adwaita(false));

        for theme in ui_themes {
            let enforced = enforce_high_contrast_tokens(BigPictureTokens::from_theme(&theme));
            let report = audit_legibility(&enforced);
            assert!(
                report.passes_high_contrast(),
                "ui::Theme '{}' failed high-contrast enforcement: {report:?}",
                theme.name
            );
        }
    }

    #[test]
    fn theme_metadata_and_accents_provide_distinct_zh_cn_and_english_labels() {
        assert_eq!(all_metadata().len(), ThemeKind::ALL.len());

        for kind in ThemeKind::ALL {
            let meta = kind.metadata();
            assert_eq!(meta.kind, kind);
            assert_eq!(ThemeKind::from_id(meta.id), Some(kind));

            let en = meta.display_name(Lang::English);
            let zh = meta.display_name(Lang::SimplifiedChinese);
            assert!(!en.trim().is_empty());
            assert!(!zh.trim().is_empty());
            assert_ne!(en, zh, "{kind:?} zh-CN display name must be localized");
            assert!(
                zh.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
                "{kind:?} zh-CN display name '{zh}' must contain CJK characters"
            );

            let sum_en = meta.summary(Lang::English);
            let sum_zh = meta.summary(Lang::SimplifiedChinese);
            assert!(!sum_en.trim().is_empty());
            assert!(!sum_zh.trim().is_empty());
            assert_ne!(sum_en, sum_zh);

            for accent in meta.accents {
                assert_eq!(meta.accent_by_id(accent.id), Some(*accent));
                let a_en = accent.display_name(Lang::English);
                let a_zh = accent.display_name(Lang::SimplifiedChinese);
                assert!(!a_en.trim().is_empty());
                assert!(!a_zh.trim().is_empty());
                assert_ne!(a_en, a_zh, "accent '{}' must have localized zh-CN label", accent.id);
                assert!(
                    a_zh.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
                    "accent '{}' zh-CN label '{a_zh}' must contain CJK characters",
                    accent.id
                );
            }
        }

        // Verify expected canonical ID aliases.
        assert_eq!(ThemeKind::from_id("high-contrast"), Some(ThemeKind::HighContrast));
        assert_eq!(ThemeKind::from_id("DEFAULT"), Some(ThemeKind::Default));
        assert_eq!(ThemeKind::from_id("unknown-theme"), None);
        assert_eq!(metadata(ThemeKind::Square).corner_radius, 0);
        assert_eq!(metadata(ThemeKind::Metro).corner_radius, 0);
        assert!(metadata(ThemeKind::HighContrast).high_contrast);
    }

    #[test]
    fn steam_game_mode_tokens_match_sp_css_and_pass_wcag_aa() {
        assert_eq!(STEAM_BG_DEEP, hex(0x0E141B));
        assert_eq!(STEAM_CANVAS, hex(0x141A21));
        assert_eq!(STEAM_SURFACE, hex(0x23262E));
        assert_eq!(STEAM_BORDER, hex(0x3D4450));
        assert_eq!(STEAM_ACCENT_BLUE, hex(0x1A9FFF));
        assert_eq!(STEAM_PLAY_GREEN, hex(0x59BF40));

        let tokens = BigPictureTokens::steam_game_mode();
        let report = audit_legibility(&tokens);
        assert!(
            report.passes_wcag_aa(),
            "steam_game_mode tokens must pass WCAG 2.1 AA: {report:?}"
        );
        assert!(contrast_ratio(STEAM_PLAY_GREEN, STEAM_SURFACE) >= MIN_FOCUS_RING_CONTRAST);
        assert!(contrast_ratio(STEAM_BG_DEEP, STEAM_PLAY_GREEN) >= MIN_TEXT_CONTRAST);
        assert_ne!(tokens.surface, hex(0x1B2838));
        assert_ne!(tokens.raised, hex(0x1B2838));
    }
}
