//! Stage-3 Steam Game Mode Skin: Library & Game Detail layout calculators and
//! `egui` painting primitives for all non-web Big Picture views.
//!
//! Covers three SteamOS / Steam Deck Game Mode surfaces:
//! 1. **Home "Recent Games" Carousel**: focused card expands to a wide
//!    landscape hero capsule (`16:9` or `2.15:1`) while neighboring cards stay
//!    `2:3` vertical capsules, over a blurred/scrimmed full-bleed backdrop
//!    with a crisp `2.5px` white focus ring and subtle outer halo.
//! 2. **Library Tabbed Grid**: Steam-style horizontal category bar
//!    (`全部游戏 / 已安装 / 收藏 / 很棒的体验 / 非 Steam / 原声音轨`) paired
//!    with a responsive `2:3` vertical cover grid (`5` columns at 1080p 150%
//!    and 800p 100% handheld scales), `1.04x` focus zoom, and a subtle bottom
//!    installed / update / Deck-badge overlay strip.
//! 3. **Game Detail Hero & Action Strip**: top `38%` height full-bleed hero
//!    artwork fading linearly into `#0e141b`, overlaid game logo/title, bright
//!    green `#59bf40` Play / blue `#1a9fff` Install primary CTA, playtime /
//!    last-played / achievements quick stats row, and right-aligned icon
//!    buttons (Controller, Properties/Gear, Info, Favorite).

#![allow(dead_code)]

use egui::epaint::Shadow;
use egui::{
    Align2, Color32, CornerRadius, Mesh, Painter, Rect, Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};
use ui::{icons, widgets as w};

use super::paint::{MIN_HIT_TARGET_PX, line, radius, text_width};
use super::steam_sp_tokens::SpPalette;

// ---------------------------------------------------------------------------
// SteamOS / Steam Deck Game Mode Palette & Geometry Constants
// ---------------------------------------------------------------------------

/// Deep SteamOS chrome / menu surface (`#0e141b`, `--color-greyneutral-2`).
pub const STEAM_CHROME_DARK: Color32 = SpPalette::GREYNEUTRAL_2;
/// Primary Steam Game Mode viewport canvas (`#141a21`, `--color-greyneutral-3`).
pub const STEAM_VIEWPORT_BG: Color32 = SpPalette::GREYNEUTRAL_3;
/// Primary Steam Deck canvas background (`#141a21`, `--color-greyneutral-3`).
pub const STEAM_BG_DARK: Color32 = STEAM_VIEWPORT_BG;
/// Card / capsule / pill neutral-grey surface (`#23262e`, `--color-greyneutral-6`).
pub const STEAM_SURFACE: Color32 = SpPalette::GREYNEUTRAL_6;
/// Elevated pill / icon-button surface (`#23262e`, `--color-greyneutral-6`).
pub const STEAM_ELEVATED: Color32 = SpPalette::GREYNEUTRAL_6;
/// Focused / hover pill / icon-button surface (`#2d323d`, `--color-greyneutral-7`).
pub const STEAM_ELEVATED_FOCUSED: Color32 = SpPalette::GREYNEUTRAL_7;
/// Subtle border / divider neutral grey (`#3d4450`, `--color-greyneutral-8`).
pub const STEAM_BORDER: Color32 = SpPalette::GREYNEUTRAL_8;
/// Bright green primary Play CTA (`#59bf40`).
pub const STEAM_PLAY_GREEN: Color32 = SpPalette::PLAY_GREEN;
/// Steam blue primary Install / Update CTA (`#1a9fff`).
pub const STEAM_INSTALL_BLUE: Color32 = SpPalette::BLUE_8;
/// Primary crisp white text & focus border (`#ffffff`).
pub const STEAM_TEXT_PRIMARY: Color32 = SpPalette::FOCUS_BG;
/// Secondary muted label text (`#b8bcbf`, `--color-greyneutral-12`).
pub const STEAM_TEXT_SECONDARY: Color32 = SpPalette::GREYNEUTRAL_12;
/// Subtle metadata label text (`#8b929a`, `--color-greyneutral-11`).
pub const STEAM_TEXT_MUTED: Color32 = SpPalette::GREYNEUTRAL_11;
/// Deck Verified green badge (`#59bf40`).
pub const STEAM_DECK_VERIFIED: Color32 = SpPalette::PLAY_GREEN;
/// Deck Playable amber badge (`#ffc53d`, `--color-amber-9`).
pub const STEAM_DECK_PLAYABLE: Color32 = SpPalette::AMBER;
/// Deck Unsupported muted badge (`#8b929a`).
pub const STEAM_DECK_UNSUPPORTED: Color32 = SpPalette::GREYNEUTRAL_11;
/// Favorite star active tint (`#ffc53d`).
pub const STEAM_FAVORITE_GOLD: Color32 = SpPalette::AMBER;

/// Standard Steam vertical capsule aspect ratio (`2:3`).
pub const CAPSULE_PORTRAIT_RATIO: f32 = 2.0 / 3.0;
/// Wide landscape hero capsule aspect ratio (`16:9`).
pub const HERO_CAPSULE_16_9_RATIO: f32 = 16.0 / 9.0;
/// Wide Steam Deck Recent Games hero capsule aspect ratio (`2.15:1`).
pub const HERO_CAPSULE_215_RATIO: f32 = 2.15;
/// Unified Steam Game Mode Library grid focus zoom multiplier (`1.04x`).
pub const GRID_FOCUS_ZOOM: f32 = super::ui_motion::CARD_SCALE_FOCUSED;
/// SteamOS crisp white focus border thickness in logical pixels (`2.0px`).
pub const FOCUS_RING_WIDTH: f32 = 2.0;
/// Game Detail hero height as a fraction of viewport height (`38%`).
pub const DETAIL_HERO_HEIGHT_FRACTION: f32 = 0.38;

// ---------------------------------------------------------------------------
// Shared Viewport & Geometry Helpers
// ---------------------------------------------------------------------------

/// Logical viewport metrics derived from physical resolution and DPI scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewportMetrics {
    pub physical_width: f32,
    pub physical_height: f32,
    pub scale_factor: f32,
}

impl ViewportMetrics {
    /// Create metrics from physical pixel dimensions and `pixels_per_point`.
    pub fn from_physical(physical_width: f32, physical_height: f32, scale_factor: f32) -> Self {
        let w = if physical_width.is_finite() { physical_width.max(1.0) } else { 1280.0 };
        let h = if physical_height.is_finite() { physical_height.max(1.0) } else { 720.0 };
        let sf = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor.clamp(0.25, 4.0)
        } else {
            1.0
        };
        Self {
            physical_width: w,
            physical_height: h,
            scale_factor: sf,
        }
    }

    /// Standard 1080p handheld preset at 150% scale (`1280x720` logical).
    pub fn handheld_1080p_150() -> Self {
        Self::from_physical(1920.0, 1080.0, 1.5)
    }

    /// Standard Steam Deck 800p preset at 100% scale (`1280x800` logical).
    pub fn deck_800p_100() -> Self {
        Self::from_physical(1280.0, 800.0, 1.0)
    }

    /// Logical `egui` viewport size in points.
    pub fn logical_size(self) -> Vec2 {
        vec2(
            self.physical_width / self.scale_factor,
            self.physical_height / self.scale_factor,
        )
    }

    /// Logical `egui` viewport rectangle anchored at `(0, 0)`.
    pub fn logical_rect(self) -> Rect {
        Rect::from_min_size(pos2(0.0, 0.0), self.logical_size())
    }
}

/// Clamp and sanitize a UI scale factor so `NaN`, `Inf`, or `<= 0.0` never corrupt geometry.
#[inline]
fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 4.0)
    } else {
        1.0
    }
}

/// Returns `true` when `rect` has strictly positive, finite coordinates.
#[inline]
fn rect_is_valid(rect: Rect) -> bool {
    rect.is_positive()
        && rect.min.x.is_finite()
        && rect.min.y.is_finite()
        && rect.max.x.is_finite()
        && rect.max.y.is_finite()
}

/// Uniformly scale `rect` around its center by `factor`.
#[inline]
pub fn scale_rect_from_center(rect: Rect, factor: f32) -> Rect {
    let f = if factor.is_finite() && factor > 0.0 {
        factor.clamp(0.01, 10.0)
    } else {
        1.0
    };
    Rect::from_center_size(rect.center(), rect.size() * f)
}

/// Linearly interpolate between `a` and `b`.
#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    let safe_t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
    a + (b - a) * safe_t
}

/// Paint a smooth vertical linear gradient across `rect` from `top` to `bottom`.
pub fn paint_vertical_gradient(painter: &Painter, rect: Rect, top: Color32, bottom: Color32) {
    if !rect_is_valid(rect) {
        return;
    }
    let mut mesh = Mesh::default();
    mesh.colored_vertex(rect.left_top(), top);
    mesh.colored_vertex(rect.right_top(), top);
    mesh.colored_vertex(rect.right_bottom(), bottom);
    mesh.colored_vertex(rect.left_bottom(), bottom);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(mesh);
}

/// Paint the verbatim Steam Game Mode (`sp.css`) radial glass backdrop:
/// `radial-gradient(circle at 45% 35%, rgb(44, 50, 61), rgb(21, 22, 22))`,
/// or solid `#000000` when `high_contrast` is enabled.
///
/// Non-positive or non-finite rectangles are ignored safely with zero emitted shapes.
pub fn paint_steam_glass_backdrop(painter: &Painter, rect: Rect, high_contrast: bool) {
    if !rect_is_valid(rect) {
        return;
    }
    if high_contrast {
        painter.rect_filled(rect, CornerRadius::ZERO, Color32::BLACK);
        return;
    }

    let edge = SpPalette::GLASS_RADIAL_EDGE;
    let center_color = SpPalette::GLASS_RADIAL_CENTER;
    painter.rect_filled(rect, CornerRadius::ZERO, edge);

    let center = pos2(
        rect.left() + rect.width() * 0.45,
        rect.top() + rect.height() * 0.35,
    );
    let max_dx = (center.x - rect.left()).max(rect.right() - center.x);
    let max_dy = (center.y - rect.top()).max(rect.bottom() - center.y);
    let radius_px = max_dx.hypot(max_dy);
    if !radius_px.is_finite() || radius_px <= 0.0 {
        return;
    }

    const SEGMENTS: usize = 48;
    let mut mesh = Mesh::default();
    mesh.vertices.reserve(SEGMENTS + 1);
    mesh.indices.reserve(SEGMENTS * 3);
    mesh.colored_vertex(center, center_color);
    let step = std::f32::consts::TAU / SEGMENTS as f32;
    for i in 0..SEGMENTS {
        let (sin, cos) = (i as f32 * step).sin_cos();
        mesh.colored_vertex(center + vec2(cos, sin) * radius_px, edge);
    }
    for i in 1..SEGMENTS as u32 {
        mesh.add_triangle(0, i, i + 1);
    }
    mesh.add_triangle(0, SEGMENTS as u32, 1);

    let clipped = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
    clipped.add(mesh);
}

/// Paint the SteamOS / Steam Deck Game Mode focus ring: a single crisp `2.5px`
/// white border paired with a subtle outer drop-glow shadow.
pub fn paint_steam_focus_ring(painter: &Painter, rect: Rect, rounding: f32, strength: f32) {
    if !strength.is_finite() || !rect_is_valid(rect) {
        return;
    }
    let s = strength.clamp(0.0, 1.0);
    if s <= 0.01 {
        return;
    }
    let safe_rounding = if rounding.is_finite() { rounding.max(0.0) } else { 0.0 };
    // Subtle outer drop-glow shadow (no second rect_stroke that could look like a double border).
    let halo_shadow = Shadow {
        offset: [0, 0],
        blur: 18,
        spread: 3,
        color: Color32::from_rgba_unmultiplied(185, 224, 255, (72.0 * s) as u8),
    };
    painter.add(halo_shadow.as_shape(rect, radius(safe_rounding)));

    // Single primary crisp 2.5px white SteamOS focus frame.
    let ring_width = FOCUS_RING_WIDTH + 0.5;
    painter.rect_stroke(
        rect.expand(1.0),
        radius(safe_rounding + 1.0),
        Stroke::new(ring_width, STEAM_TEXT_PRIMARY.gamma_multiply(s)),
        StrokeKind::Outside,
    );
}

/// Paint a full-bleed blurred/scrimmed Steam Deck backdrop for Home & Library.
pub fn paint_blurred_scrim_backdrop(
    ui: &Ui,
    rect: Rect,
    art_urls: &[&str],
    accent_tint: Color32,
) {
    if !rect_is_valid(rect) {
        return;
    }
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::ZERO, STEAM_BG_DARK);

    if !art_urls.is_empty() {
        let _ = w::paint_cover_first(ui, rect, art_urls, CornerRadius::ZERO);
    }

    // Soft atmospheric tint simulating diffused blur behind the foreground row.
    painter.rect_filled(
        rect,
        CornerRadius::ZERO,
        Color32::from_rgba_unmultiplied(
            accent_tint.r(),
            accent_tint.g(),
            accent_tint.b(),
            28,
        ),
    );
    painter.rect_filled(
        rect,
        CornerRadius::ZERO,
        Color32::from_rgba_unmultiplied(20, 26, 33, 138),
    );

    // Top subtle vignette and strong bottom fade into `#141a21`.
    let top_band = Rect::from_min_size(rect.min, vec2(rect.width(), rect.height() * 0.28));
    paint_vertical_gradient(
        painter,
        top_band,
        Color32::from_rgba_unmultiplied(20, 26, 33, 170),
        Color32::TRANSPARENT,
    );

    let bottom_start = rect.top() + rect.height() * 0.35;
    let bottom_band = Rect::from_min_max(pos2(rect.left(), bottom_start), rect.max);
    paint_vertical_gradient(
        painter,
        bottom_band,
        Color32::from_rgba_unmultiplied(20, 26, 33, 40),
        STEAM_VIEWPORT_BG,
    );
}

// ---------------------------------------------------------------------------
// 1. Home "Recent Games" Carousel
// ---------------------------------------------------------------------------

/// Aspect ratio preset for the expanded/focused hero card in the Home carousel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HeroAspectMode {
    /// Standard `16:9` widescreen landscape capsule (`1.7778:1`).
    Wide16x9,
    /// Native Steam Deck wide header capsule (`2.15:1`).
    #[default]
    Capsule215,
}

impl HeroAspectMode {
    pub const fn ratio(self) -> f32 {
        match self {
            Self::Wide16x9 => HERO_CAPSULE_16_9_RATIO,
            Self::Capsule215 => HERO_CAPSULE_215_RATIO,
        }
    }
}

/// Configuration for the Home "Recent Games" horizontal carousel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RecentCarouselConfig {
    pub side_margin: f32,
    pub top_offset: f32,
    pub header_height: f32,
    pub header_gap: f32,
    pub card_gap: f32,
    pub hero_aspect: HeroAspectMode,
    pub card_rounding: f32,
    pub ui_scale: f32,
}

impl Default for RecentCarouselConfig {
    fn default() -> Self {
        Self {
            side_margin: 48.0,
            top_offset: 76.0,
            header_height: 32.0,
            header_gap: 14.0,
            card_gap: 18.0,
            hero_aspect: HeroAspectMode::Capsule215,
            card_rounding: 6.0,
            ui_scale: 1.0,
        }
    }
}

/// Computed geometry for a single card in the Home "Recent Games" carousel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RecentCarouselCardLayout {
    pub index: usize,
    pub base_rect: Rect,
    pub title_rect: Rect,
    pub badge_rect: Rect,
    pub focused: bool,
    pub is_wide_hero: bool,
    pub aspect_ratio: f32,
}

/// Computed geometry for the full Home "Recent Games" carousel section.
#[derive(Clone, Debug, PartialEq)]
pub struct RecentCarouselLayout {
    pub viewport: Rect,
    pub backdrop_rect: Rect,
    pub header_rect: Rect,
    pub strip_rect: Rect,
    pub cards: Vec<RecentCarouselCardLayout>,
    pub scroll_offset_x: f32,
    pub total_content_width: f32,
}

/// Content data required to paint a single Home "Recent Games" card.
#[derive(Clone, Copy, Debug)]
pub struct RecentCarouselItem<'a> {
    pub title: &'a str,
    pub subtitle: &'a str,
    pub wide_hero_urls: &'a [&'a str],
    pub portrait_urls: &'a [&'a str],
    pub installed: bool,
    pub running: bool,
    pub deck_compat: DeckCompatBadge,
}

/// Compute exact layout rectangles for the Home "Recent Games" carousel.
///
/// - The focused card (`focused_index`, clamped into `0..card_count`) expands
///   horizontally to `config.hero_aspect.ratio()` (`2.15:1` or `16:9`) based
///   on `focus_expand_t` (`0.0..=1.0`, `1.0` = fully expanded wide hero).
/// - Every neighboring card stays at the exact `2:3` vertical capsule ratio.
pub fn compute_recent_carousel_layout(
    viewport: Rect,
    card_count: usize,
    focused_index: usize,
    focus_expand_t: f32,
    config: &RecentCarouselConfig,
) -> RecentCarouselLayout {
    let origin = if viewport.min.x.is_finite() && viewport.min.y.is_finite() {
        viewport.min
    } else {
        pos2(0.0, 0.0)
    };
    let vw = if viewport.width().is_finite() { viewport.width().max(320.0) } else { 1280.0 };
    let vh = if viewport.height().is_finite() { viewport.height().max(240.0) } else { 720.0 };
    let safe_vp = Rect::from_min_size(origin, vec2(vw, vh));
    let s = sanitize_scale(config.ui_scale);

    let side_margin = (config.side_margin * s).min(vw * 0.12);
    let top_offset = (config.top_offset * s).min(vh * 0.25);
    let header_h = (config.header_height * s).max(20.0);
    let header_gap = (config.header_gap * s).max(6.0);
    let card_gap = (config.card_gap * s).max(8.0);

    let header_rect = Rect::from_min_size(
        pos2(safe_vp.left() + side_margin, safe_vp.top() + top_offset),
        vec2((vw - side_margin * 2.0).max(120.0), header_h),
    );

    let strip_top = header_rect.bottom() + header_gap;
    let available_h = (safe_vp.bottom() - strip_top - 40.0 * s).max(160.0);
    let row_h = (vh * 0.42).clamp(200.0 * s, 340.0 * s).min(available_h);

    let strip_rect = Rect::from_min_size(
        pos2(safe_vp.left(), strip_top),
        vec2(vw, row_h + 36.0 * s),
    );

    let backdrop_rect = Rect::from_min_size(
        safe_vp.min,
        vec2(vw, (strip_rect.bottom() + 48.0 * s).min(vh)),
    );

    if card_count == 0 {
        return RecentCarouselLayout {
            viewport: safe_vp,
            backdrop_rect,
            header_rect,
            strip_rect,
            cards: Vec::new(),
            scroll_offset_x: 0.0,
            total_content_width: 0.0,
        };
    }

    let focused_idx = focused_index.min(card_count - 1);
    let expand_t = if focus_expand_t.is_finite() { focus_expand_t.clamp(0.0, 1.0) } else { 0.0 };
    let portrait_w = row_h * CAPSULE_PORTRAIT_RATIO;
    let hero_ratio = lerp(CAPSULE_PORTRAIT_RATIO, config.hero_aspect.ratio(), expand_t);
    let hero_w = row_h * hero_ratio;

    // First pass: compute un-scrolled x positions to determine scroll offset.
    let mut x = safe_vp.left() + side_margin;
    let mut raw_spans: Vec<(f32, f32, bool, f32)> = Vec::with_capacity(card_count);
    for idx in 0..card_count {
        let is_focused = idx == focused_idx;
        let w = if is_focused { hero_w } else { portrait_w };
        let ratio = if is_focused {
            hero_ratio
        } else {
            CAPSULE_PORTRAIT_RATIO
        };
        raw_spans.push((x, w, is_focused, ratio));
        x += w + card_gap;
    }

    let total_content_width = (x - card_gap - (safe_vp.left() + side_margin)).max(0.0);

    // Keep the focused card comfortably inside the viewport horizontal margins.
    let (focus_x, focus_w, _, _) = raw_spans[focused_idx];
    let visible_left = safe_vp.left() + side_margin;
    let visible_right = safe_vp.right() - side_margin;
    let max_scroll = (total_content_width - (visible_right - visible_left)).max(0.0);
    let desired_scroll = if focus_x + focus_w > visible_right {
        (focus_x + focus_w - visible_right).clamp(0.0, max_scroll)
    } else if focus_x < visible_left {
        (focus_x - visible_left).max(0.0)
    } else {
        0.0
    };

    let mut cards = Vec::with_capacity(card_count);
    for (idx, (raw_x, w, is_focused, ratio)) in raw_spans.into_iter().enumerate() {
        let card_x = raw_x - desired_scroll;
        let base_rect = Rect::from_min_size(pos2(card_x, strip_top), vec2(w, row_h));
        let title_h = (28.0 * s).min(row_h * 0.25);
        let title_rect = if is_focused && expand_t > 0.5 {
            Rect::from_min_size(
                pos2(base_rect.left() + 14.0 * s, base_rect.bottom() - title_h - 10.0 * s),
                vec2((base_rect.width() - 28.0 * s).max(16.0), title_h),
            )
        } else {
            Rect::from_min_size(
                pos2(base_rect.left(), base_rect.bottom() + 6.0 * s),
                vec2(base_rect.width(), title_h),
            )
        };
        let badge_w = (26.0 * s).min(base_rect.width() * 0.35);
        let badge_h = (22.0 * s).min(base_rect.height() * 0.2);
        let badge_rect = Rect::from_min_size(
            pos2(
                base_rect.right() - badge_w - 8.0 * s,
                base_rect.top() + 8.0 * s,
            ),
            vec2(badge_w, badge_h),
        );

        cards.push(RecentCarouselCardLayout {
            index: idx,
            base_rect,
            title_rect,
            badge_rect,
            focused: is_focused,
            is_wide_hero: is_focused && expand_t > 0.5,
            aspect_ratio: ratio,
        });
    }

    RecentCarouselLayout {
        viewport: safe_vp,
        backdrop_rect,
        header_rect,
        strip_rect,
        cards,
        scroll_offset_x: desired_scroll,
        total_content_width,
    }
}

/// Paint a single card in the Home "Recent Games" carousel.
pub fn paint_recent_carousel_card(
    ui: &Ui,
    card: &RecentCarouselCardLayout,
    item: &RecentCarouselItem<'_>,
    focus_strength: f32,
    rounding: f32,
) {
    if !rect_is_valid(card.base_rect) {
        return;
    }
    let painter = ui.painter();
    let safe_rounding = if rounding.is_finite() { rounding.max(0.0) } else { 0.0 };
    let r = radius(safe_rounding);

    // Elevation shadow.
    let drop = Shadow {
        offset: [0, if card.focused { 10 } else { 6 }],
        blur: if card.focused { 28 } else { 16 },
        spread: 0,
        color: Color32::from_black_alpha(if card.focused { 175 } else { 115 }),
    };
    painter.add(drop.as_shape(card.base_rect, r));

    // Capsule artwork (wide hero art when expanded, portrait cover otherwise).
    let urls = if card.is_wide_hero && !item.wide_hero_urls.is_empty() {
        item.wide_hero_urls
    } else {
        item.portrait_urls
    };
    if urls.is_empty() || !w::paint_cover_first(ui, card.base_rect, urls, r) {
        painter.rect_filled(card.base_rect, r, STEAM_SURFACE);
        paint_vertical_gradient(
            painter,
            card.base_rect,
            Color32::from_rgba_unmultiplied(26, 159, 255, 36),
            STEAM_BG_DARK,
        );
    }

    // Bottom scrim + title overlay on wide hero card.
    if card.is_wide_hero {
        let scrim_h = (card.base_rect.height() * 0.42).max(56.0);
        let scrim_rect = Rect::from_min_max(
            pos2(card.base_rect.left(), card.base_rect.bottom() - scrim_h),
            card.base_rect.max,
        );
        paint_vertical_gradient(
            painter,
            scrim_rect,
            Color32::TRANSPARENT,
            Color32::from_rgba_unmultiplied(14, 20, 27, 228),
        );
        line(
            painter,
            pos2(card.title_rect.left(), card.title_rect.center().y - 6.0),
            Align2::LEFT_CENTER,
            item.title,
            w::font_bold(20.0),
            STEAM_TEXT_PRIMARY,
            card.title_rect.width(),
        );
        if !item.subtitle.is_empty() {
            line(
                painter,
                pos2(card.title_rect.left(), card.title_rect.bottom() + 2.0),
                Align2::LEFT_BOTTOM,
                item.subtitle,
                w::font(13.0),
                STEAM_TEXT_SECONDARY,
                card.title_rect.width(),
            );
        }
    }

    // Subtle status pill (running or Deck badge) in top-right corner.
    if item.running {
        painter.rect_filled(card.badge_rect, radius(4.0), STEAM_PLAY_GREEN);
        painter.text(
            card.badge_rect.center(),
            Align2::CENTER_CENTER,
            icons::PLAY,
            w::font_bold(12.0),
            STEAM_TEXT_PRIMARY,
        );
    } else if item.deck_compat != DeckCompatBadge::Unknown {
        paint_deck_compat_badge(painter, card.badge_rect.center(), 9.0, item.deck_compat);
    } else if item.installed {
        painter.circle_filled(card.badge_rect.center(), 4.5, STEAM_INSTALL_BLUE);
    }

    let safe_focus = if focus_strength.is_finite() { focus_strength.clamp(0.0, 1.0) } else { 0.0 };
    if safe_focus > 0.01 {
        paint_steam_focus_ring(painter, card.base_rect, safe_rounding, safe_focus);
    }
}

// ---------------------------------------------------------------------------
// 2. Library Tabbed Grid
// ---------------------------------------------------------------------------

/// SteamOS Library horizontal category tabs in exact display order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LibraryCategory {
    #[default]
    AllGames,
    Installed,
    Favorites,
    GreatOnDeck,
    NonSteam,
    Soundtracks,
}

impl LibraryCategory {
    /// All six Steam Game Mode Library tabs in display order.
    pub const ALL: [Self; 6] = [
        Self::AllGames,
        Self::Installed,
        Self::Favorites,
        Self::GreatOnDeck,
        Self::NonSteam,
        Self::Soundtracks,
    ];

    /// Localized Chinese Steam Game Mode tab label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::AllGames => "全部游戏",
            Self::Installed => "已安装",
            Self::Favorites => "收藏",
            Self::GreatOnDeck => "很棒的体验",
            Self::NonSteam => "非 Steam",
            Self::Soundtracks => "原声音轨",
        }
    }

    pub const fn index(self) -> usize {
        match self {
            Self::AllGames => 0,
            Self::Installed => 1,
            Self::Favorites => 2,
            Self::GreatOnDeck => 3,
            Self::NonSteam => 4,
            Self::Soundtracks => 5,
        }
    }
}

/// Steam Deck compatibility badge displayed in the capsule bottom overlay strip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DeckCompatBadge {
    Verified,
    Playable,
    Unsupported,
    #[default]
    Unknown,
}

/// Configuration for the Library Tabbed Grid layout calculator.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LibraryGridConfig {
    pub side_margin: f32,
    pub top_offset: f32,
    pub tab_bar_height: f32,
    pub tab_gap: f32,
    pub grid_top_gap: f32,
    pub col_gap: f32,
    pub row_gap: f32,
    pub focus_zoom: f32,
    pub overlay_strip_height: f32,
    pub card_rounding: f32,
    pub ui_scale: f32,
}

impl Default for LibraryGridConfig {
    fn default() -> Self {
        Self {
            side_margin: 48.0,
            top_offset: 64.0,
            tab_bar_height: 44.0,
            tab_gap: 10.0,
            grid_top_gap: 20.0,
            col_gap: 20.0,
            row_gap: 22.0,
            focus_zoom: GRID_FOCUS_ZOOM,
            overlay_strip_height: 28.0,
            card_rounding: 5.0,
            ui_scale: 1.0,
        }
    }
}

/// Layout geometry for one tab in the horizontal Library category bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LibraryTabLayout {
    pub category: LibraryCategory,
    pub rect: Rect,
    pub underline_rect: Rect,
    pub active: bool,
}

/// Layout geometry for one `2:3` vertical cover cell in the Library grid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LibraryGridCellLayout {
    pub index: usize,
    pub row: usize,
    pub col: usize,
    pub base_rect: Rect,
    pub focused_rect: Rect,
    pub overlay_strip_rect: Rect,
    pub focused: bool,
}

/// Computed layout for the complete Library Tabbed Grid view.
#[derive(Clone, Debug, PartialEq)]
pub struct LibraryGridLayout {
    pub viewport: Rect,
    pub tab_bar_rect: Rect,
    pub tabs: Vec<LibraryTabLayout>,
    pub grid_area_rect: Rect,
    pub columns: usize,
    pub rows: usize,
    pub card_size: Vec2,
    pub cells: Vec<LibraryGridCellLayout>,
    pub total_content_height: f32,
}

/// Render state for a single Library grid capsule.
#[derive(Clone, Copy, Debug)]
pub struct LibraryGridItemState<'a> {
    pub title: &'a str,
    pub cover_urls: &'a [&'a str],
    pub installed: bool,
    pub has_update: bool,
    pub deck_compat: DeckCompatBadge,
}

/// Compute the responsive Library grid column count for a given content width.
///
/// Calibrated so both 1080p @ 150% (`1280x720` logical) and 800p @ 100%
/// (`1280x800` logical) produce exactly **5 columns** with `48px` side margins
/// and `20px` column gaps (`~220.8px` card width).
pub fn responsive_library_columns(content_width: f32, col_gap: f32, ui_scale: f32) -> usize {
    let s = sanitize_scale(ui_scale);
    let gap = if col_gap.is_finite() { col_gap.max(4.0) } else { 16.0 };
    let content_width = if content_width.is_finite() && content_width > 0.0 {
        content_width
    } else {
        1184.0
    };
    let mut target_card_w = 220.0 * s;
    // On wide high-PPI surfaces (e.g. 1920x1080 with Big Picture scale s ~= 2.07),
    // cap target_card_w so >= 5 columns fit cleanly instead of collapsing to 4.
    if content_width >= 960.0 {
        let max_five_col_card = ((content_width - gap * 4.0) / 5.0).max(120.0);
        target_card_w = target_card_w.min(max_five_col_card);
    }
    let raw = ((content_width.max(target_card_w) + gap) / (target_card_w + gap)).round() as usize;
    raw.clamp(2, 8)
}

/// Compute exact layout rectangles for the Steam-style Library Tabbed Grid.
pub fn compute_library_grid_layout(
    viewport: Rect,
    active_tab: LibraryCategory,
    item_count: usize,
    focused_index: Option<usize>,
    config: &LibraryGridConfig,
) -> LibraryGridLayout {
    let origin = if viewport.min.x.is_finite() && viewport.min.y.is_finite() {
        viewport.min
    } else {
        pos2(0.0, 0.0)
    };
    let vw = if viewport.width().is_finite() { viewport.width().max(320.0) } else { 1280.0 };
    let vh = if viewport.height().is_finite() { viewport.height().max(240.0) } else { 720.0 };
    let safe_vp = Rect::from_min_size(origin, vec2(vw, vh));
    let s = sanitize_scale(config.ui_scale);

    let side_margin = (config.side_margin * s).min(vw * 0.12);
    let content_w = (vw - side_margin * 2.0).max(200.0);
    let top_offset = (config.top_offset * s).min(vh * 0.25);
    let tab_bar_h = (config.tab_bar_height * s).max(MIN_HIT_TARGET_PX);
    let tab_gap = (config.tab_gap * s).max(4.0);
    let grid_top_gap = (config.grid_top_gap * s).max(8.0);
    let col_gap = (config.col_gap * s).max(8.0);
    let row_gap = (config.row_gap * s).max(8.0);
    let focus_zoom = if config.focus_zoom.is_finite() {
        config.focus_zoom.clamp(1.0, 2.0)
    } else {
        GRID_FOCUS_ZOOM
    };

    let tab_bar_rect = Rect::from_min_size(
        pos2(safe_vp.left() + side_margin, safe_vp.top() + top_offset),
        vec2(content_w, tab_bar_h),
    );

    // Distribute the 6 category tabs cleanly across the tab bar without overlap.
    let tab_count = LibraryCategory::ALL.len();
    let total_tab_gaps = tab_gap * (tab_count.saturating_sub(1) as f32);
    let single_tab_w = ((content_w - total_tab_gaps) / tab_count as f32).max(24.0);
    let underline_h = (3.0 * s).max(2.0);
    let mut tabs = Vec::with_capacity(tab_count);
    for (i, category) in LibraryCategory::ALL.into_iter().enumerate() {
        let tx = tab_bar_rect.left() + i as f32 * (single_tab_w + tab_gap);
        let rect = Rect::from_min_size(pos2(tx, tab_bar_rect.top()), vec2(single_tab_w, tab_bar_h));
        let underline_rect = Rect::from_min_size(
            pos2(rect.left() + 6.0 * s, rect.bottom() - underline_h),
            vec2((rect.width() - 12.0 * s).max(8.0), underline_h),
        );
        tabs.push(LibraryTabLayout {
            category,
            rect,
            underline_rect,
            active: category == active_tab,
        });
    }

    let columns = responsive_library_columns(content_w, col_gap, s);
    let card_w = ((content_w - col_gap * (columns.saturating_sub(1) as f32)) / columns as f32).max(40.0);
    let card_h = card_w / CAPSULE_PORTRAIT_RATIO; // Exact 2:3 vertical cover ratio.
    let card_size = vec2(card_w, card_h);

    let grid_top = tab_bar_rect.bottom() + grid_top_gap;
    let rows = if item_count == 0 {
        0
    } else {
        item_count.div_ceil(columns)
    };

    let strip_h = (config.overlay_strip_height * s).min(card_h * 0.25).max(16.0);
    let mut cells = Vec::with_capacity(item_count);
    for index in 0..item_count {
        let row = index / columns;
        let col = index % columns;
        let cx = safe_vp.left() + side_margin + col as f32 * (card_w + col_gap);
        let cy = grid_top + row as f32 * (card_h + row_gap);
        let base_rect = Rect::from_min_size(pos2(cx, cy), card_size);
        let focused_rect = scale_rect_from_center(base_rect, focus_zoom);
        let overlay_strip_rect = Rect::from_min_max(
            pos2(base_rect.left(), base_rect.bottom() - strip_h),
            base_rect.max,
        );
        cells.push(LibraryGridCellLayout {
            index,
            row,
            col,
            base_rect,
            focused_rect,
            overlay_strip_rect,
            focused: focused_index == Some(index),
        });
    }

    let grid_h = if rows == 0 {
        0.0
    } else {
        rows as f32 * card_h + (rows.saturating_sub(1) as f32) * row_gap
    };
    let grid_area_rect = Rect::from_min_size(
        pos2(safe_vp.left() + side_margin, grid_top),
        vec2(content_w, grid_h.max(1.0)),
    );
    let total_content_height = (grid_top - safe_vp.top()) + grid_h + 48.0 * s;

    LibraryGridLayout {
        viewport: safe_vp,
        tab_bar_rect,
        tabs,
        grid_area_rect,
        columns,
        rows,
        card_size,
        cells,
        total_content_height,
    }
}

/// Paint the Steam-style horizontal Library category bar.
pub fn paint_library_tab_bar(
    painter: &Painter,
    layout: &LibraryGridLayout,
    tab_counts: &[usize; 6],
    focused_tab: Option<LibraryCategory>,
) {
    // Subtle bottom divider rule across the full tab bar.
    let rule = Rect::from_min_size(
        pos2(layout.tab_bar_rect.left(), layout.tab_bar_rect.bottom() - 1.0),
        vec2(layout.tab_bar_rect.width(), 1.0),
    );
    painter.rect_filled(rule, CornerRadius::ZERO, STEAM_BORDER);

    for tab in &layout.tabs {
        let is_focused = focused_tab == Some(tab.category);
        if is_focused {
            painter.rect_filled(tab.rect, radius(4.0), STEAM_ELEVATED_FOCUSED);
            paint_steam_focus_ring(painter, tab.rect, 4.0, 0.9);
        } else if tab.active {
            painter.rect_filled(tab.rect, radius(4.0), Color32::from_white_alpha(14));
        }

        let count = tab_counts[tab.category.index()];
        let text = if count > 0 {
            format!("{} ({count})", tab.category.label())
        } else {
            tab.category.label().to_string()
        };
        let color = if tab.active || is_focused {
            STEAM_TEXT_PRIMARY
        } else {
            STEAM_TEXT_SECONDARY
        };
        let font = if tab.active {
            w::font_bold(15.0)
        } else {
            w::font_semibold(15.0)
        };
        line(
            painter,
            tab.rect.center(),
            Align2::CENTER_CENTER,
            &text,
            font,
            color,
            (tab.rect.width() - 12.0).max(12.0),
        );

        if tab.active {
            painter.rect_filled(tab.underline_rect, radius(1.5), STEAM_INSTALL_BLUE);
        }
    }
}

/// Paint a compact Steam Deck compatibility badge icon at `center`.
pub fn paint_deck_compat_badge(
    painter: &Painter,
    center: egui::Pos2,
    radius_px: f32,
    compat: DeckCompatBadge,
) {
    if !radius_px.is_finite() || radius_px <= 0.0 || !center.x.is_finite() || !center.y.is_finite() {
        return;
    }
    let (bg, glyph, fg) = match compat {
        DeckCompatBadge::Verified => (STEAM_DECK_VERIFIED, icons::CHECK, STEAM_BG_DARK),
        DeckCompatBadge::Playable => (STEAM_DECK_PLAYABLE, icons::INFO, STEAM_BG_DARK),
        DeckCompatBadge::Unsupported => (STEAM_DECK_UNSUPPORTED, icons::X, STEAM_TEXT_PRIMARY),
        DeckCompatBadge::Unknown => return,
    };
    painter.circle_filled(center, radius_px, bg);
    painter.text(
        center,
        Align2::CENTER_CENTER,
        glyph,
        w::font_bold((radius_px * 1.15).max(9.0)),
        fg,
    );
}

/// Paint a single `2:3` Library cover capsule with unified `1.04x` focus zoom
/// (`cubic-bezier(0.17, 0.45, 0.14, 0.83)`) and bottom installed / update / Deck-badge overlay strip.
pub fn paint_library_grid_cell(
    ui: &Ui,
    cell: &LibraryGridCellLayout,
    item: &LibraryGridItemState<'_>,
    focus_t: f32,
    rounding: f32,
) {
    if !rect_is_valid(cell.base_rect) {
        return;
    }
    let t = if focus_t.is_finite() { focus_t.clamp(0.0, 1.0) } else { 0.0 };
    let eased_t = super::ui_motion::cubic_bezier_steam_focus(t);
    let zoom = lerp(1.0, cell.focused_rect.width() / cell.base_rect.width().max(1.0), eased_t);
    let shown = scale_rect_from_center(cell.base_rect, zoom);
    let painter = ui.painter();
    let safe_rounding = if rounding.is_finite() { rounding.max(0.0) } else { 0.0 };
    let r = radius(safe_rounding);

    // Elevation shadow.
    let drop = Shadow {
        offset: [0, if t > 0.2 { 10 } else { 5 }],
        blur: if t > 0.2 { 24 } else { 12 },
        spread: 0,
        color: Color32::from_black_alpha(if t > 0.2 { 180 } else { 105 }),
    };
    painter.add(drop.as_shape(shown, r));

    // Cover artwork or stylized fallback card.
    if item.cover_urls.is_empty() || !w::paint_cover_first(ui, shown, item.cover_urls, r) {
        painter.rect_filled(shown, r, STEAM_SURFACE);
        paint_vertical_gradient(
            painter,
            shown,
            Color32::from_rgba_unmultiplied(26, 159, 255, 28),
            STEAM_BG_DARK,
        );
        line(
            painter,
            pos2(shown.center().x, shown.center().y),
            Align2::CENTER_CENTER,
            item.title,
            w::font_bold(16.0),
            STEAM_TEXT_PRIMARY,
            (shown.width() - 20.0).max(16.0),
        );
    }

    // Subtle bottom overlay strip for Installed / Update / Deck badge.
    let has_status =
        item.installed || item.has_update || item.deck_compat != DeckCompatBadge::Unknown;
    if has_status {
        let strip_h = cell.overlay_strip_rect.height() * zoom;
        let strip = Rect::from_min_max(
            pos2(shown.left(), shown.bottom() - strip_h),
            shown.max,
        );
        paint_vertical_gradient(
            painter,
            strip,
            Color32::from_rgba_unmultiplied(14, 20, 27, 90),
            Color32::from_rgba_unmultiplied(14, 20, 27, 220),
        );

        let mut left_x = strip.left() + 10.0;
        let cy = strip.center().y;
        if item.installed {
            painter.circle_filled(pos2(left_x + 4.0, cy), 4.0, STEAM_PLAY_GREEN);
            left_x += 14.0;
        }
        if item.has_update {
            painter.text(
                pos2(left_x, cy),
                Align2::LEFT_CENTER,
                icons::DOWNLOAD,
                w::font_bold(13.0),
                STEAM_INSTALL_BLUE,
            );
        }
        if item.deck_compat != DeckCompatBadge::Unknown {
            paint_deck_compat_badge(
                painter,
                pos2(strip.right() - 14.0, cy),
                8.5,
                item.deck_compat,
            );
        }
    }

    if t > 0.01 {
        paint_steam_focus_ring(painter, shown, safe_rounding, t);
    }
}

// ---------------------------------------------------------------------------
// 3. Game Detail Hero & Action Strip
// ---------------------------------------------------------------------------

/// Primary CTA button style on the Game Detail action strip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrimaryCtaKind {
    /// Bright green `#59bf40` Play button.
    Play,
    /// Steam blue `#1a9fff` Install button.
    Install,
    /// Steam blue `#1a9fff` Update button.
    Update,
    /// Running game Stop button.
    Stop,
}

impl PrimaryCtaKind {
    /// Exact SteamOS background fill color for this CTA.
    pub const fn fill_color(self) -> Color32 {
        match self {
            Self::Play => STEAM_PLAY_GREEN,
            Self::Install | Self::Update => STEAM_INSTALL_BLUE,
            Self::Stop => STEAM_ELEVATED_FOCUSED,
        }
    }

    /// Phosphor icon glyph paired with the CTA label.
    pub const fn icon(self) -> &'static str {
        match self {
            Self::Play => icons::PLAY,
            Self::Install => icons::DOWNLOAD,
            Self::Update => icons::REFRESH,
            Self::Stop => icons::STOP,
        }
    }
}

/// Right-aligned utility icon buttons on the Game Detail action strip.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DetailIconAction {
    Controller,
    Properties,
    Info,
    Favorite,
}

impl DetailIconAction {
    /// All four right-aligned icon buttons in Steam Game Mode order.
    pub const ALL: [Self; 4] = [
        Self::Controller,
        Self::Properties,
        Self::Info,
        Self::Favorite,
    ];

    pub const fn icon(self) -> &'static str {
        match self {
            Self::Controller => icons::CONTROLLER,
            Self::Properties => icons::GEAR,
            Self::Info => icons::INFO,
            Self::Favorite => icons::STAR,
        }
    }
}

/// Configuration for the Game Detail Hero & Action Strip layout calculator.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GameDetailConfig {
    pub hero_height_fraction: f32,
    pub side_margin: f32,
    pub action_strip_height: f32,
    pub cta_width: f32,
    pub cta_height: f32,
    pub icon_button_size: f32,
    pub icon_button_gap: f32,
    pub section_gap: f32,
    pub ui_scale: f32,
}

impl Default for GameDetailConfig {
    fn default() -> Self {
        Self {
            hero_height_fraction: DETAIL_HERO_HEIGHT_FRACTION,
            side_margin: 48.0,
            action_strip_height: 76.0,
            cta_width: 212.0,
            cta_height: 50.0,
            icon_button_size: 44.0,
            icon_button_gap: 12.0,
            section_gap: 24.0,
            ui_scale: 1.0,
        }
    }
}

/// Computed layout rectangles for the Game Detail Hero & Action Strip screen.
#[derive(Clone, Debug, PartialEq)]
pub struct GameDetailLayout {
    pub viewport: Rect,
    pub hero_rect: Rect,
    pub hero_fade_rect: Rect,
    pub logo_rect: Rect,
    pub action_strip_rect: Rect,
    pub cta_rect: Rect,
    pub stats_rect: Rect,
    pub stat_slots: [Rect; 3],
    pub icon_button_rects: [(DetailIconAction, Rect); 4],
    pub body_rect: Rect,
}

/// Compute exact layout rectangles for the Game Detail Hero & Action Strip.
///
/// - Top `38%` of the viewport is reserved for full-bleed hero artwork with a
///   bottom linear gradient fade into `#0e141b`.
/// - Below the hero sits the action strip with:
///   - Left-aligned primary Play/Install CTA;
///   - Middle 3-column quick stats row (Playtime / Last Played / Achievements);
///   - Right-aligned 4 icon buttons (Controller, Properties/Gear, Info, Favorite).
pub fn compute_game_detail_layout(
    viewport: Rect,
    config: &GameDetailConfig,
) -> GameDetailLayout {
    let origin = if viewport.min.x.is_finite() && viewport.min.y.is_finite() {
        viewport.min
    } else {
        pos2(0.0, 0.0)
    };
    let vw = if viewport.width().is_finite() { viewport.width().max(480.0) } else { 1280.0 };
    let vh = if viewport.height().is_finite() { viewport.height().max(320.0) } else { 720.0 };
    let safe_vp = Rect::from_min_size(origin, vec2(vw, vh));
    let s = sanitize_scale(config.ui_scale);

    let side_margin = (config.side_margin * s).min(vw * 0.1);
    let hero_fraction = if config.hero_height_fraction.is_finite() {
        config.hero_height_fraction.clamp(0.2, 0.6)
    } else {
        DETAIL_HERO_HEIGHT_FRACTION
    };
    let hero_h = (vh * hero_fraction).max(120.0);
    let hero_rect = Rect::from_min_size(safe_vp.min, vec2(vw, hero_h));

    // Bottom 58% of hero fades linearly into `#0e141b`.
    let fade_top = hero_rect.top() + hero_h * 0.42;
    let hero_fade_rect = Rect::from_min_max(pos2(hero_rect.left(), fade_top), hero_rect.max);

    // Overlaid logo / title box anchored on the lower-left of the hero banner.
    let logo_w = (vw * 0.44).clamp(220.0 * s, 520.0 * s).min(vw - side_margin * 2.0);
    let logo_h = (hero_h * 0.36).clamp(52.0 * s, 112.0 * s);
    let logo_rect = Rect::from_min_size(
        pos2(
            hero_rect.left() + side_margin,
            hero_rect.bottom() - logo_h - 14.0 * s,
        ),
        vec2(logo_w, logo_h),
    );

    // Horizontal action strip immediately below hero.
    let strip_h = (config.action_strip_height * s).clamp(56.0, vh * 0.22);
    let action_strip_rect = Rect::from_min_size(
        pos2(safe_vp.left(), hero_rect.bottom()),
        vec2(vw, strip_h),
    );
    let strip_cy = action_strip_rect.center().y;

    let cta_h = (config.cta_height * s)
        .max(MIN_HIT_TARGET_PX)
        .min((strip_h - 8.0).max(MIN_HIT_TARGET_PX.min(strip_h)));
    let cta_w = (config.cta_width * s).min(vw * 0.28).max(120.0);
    let cta_rect = Rect::from_min_size(
        pos2(safe_vp.left() + side_margin, strip_cy - cta_h * 0.5),
        vec2(cta_w, cta_h),
    );

    let icon_size = (config.icon_button_size * s)
        .max(MIN_HIT_TARGET_PX)
        .min((strip_h - 10.0).max(MIN_HIT_TARGET_PX.min(strip_h)));
    let icon_gap = (config.icon_button_gap * s).max(6.0);
    let icons_total_w = icon_size * 4.0 + icon_gap * 3.0;
    let icons_start_x = safe_vp.right() - side_margin - icons_total_w;

    let icon_button_rects = [
        DetailIconAction::Controller,
        DetailIconAction::Properties,
        DetailIconAction::Info,
        DetailIconAction::Favorite,
    ]
    .map(|action| {
        let idx = match action {
            DetailIconAction::Controller => 0,
            DetailIconAction::Properties => 1,
            DetailIconAction::Info => 2,
            DetailIconAction::Favorite => 3,
        };
        let x = icons_start_x + idx as f32 * (icon_size + icon_gap);
        let r = Rect::from_min_size(pos2(x, strip_cy - icon_size * 0.5), vec2(icon_size, icon_size));
        (action, r)
    });

    // Quick stats row sits cleanly between CTA and the right-aligned icon buttons.
    let section_gap = (config.section_gap * s).max(12.0);
    let stats_left = cta_rect.right() + section_gap;
    let stats_right = (icons_start_x - section_gap).max(stats_left + 90.0);
    let stats_h = (44.0 * s).min(strip_h - 8.0).max(28.0);
    let stats_rect = Rect::from_min_size(
        pos2(stats_left, strip_cy - stats_h * 0.5),
        vec2((stats_right - stats_left).max(90.0), stats_h),
    );

    let stat_gap = (12.0 * s).max(6.0);
    let slot_w = ((stats_rect.width() - stat_gap * 2.0) / 3.0).max(24.0);
    let stat_slots = [0, 1, 2].map(|i| {
        Rect::from_min_size(
            pos2(stats_rect.left() + i as f32 * (slot_w + stat_gap), stats_rect.top()),
            vec2(slot_w, stats_rect.height()),
        )
    });

    let body_top = action_strip_rect.bottom() + 12.0 * s;
    let body_rect = Rect::from_min_size(
        pos2(safe_vp.left() + side_margin, body_top),
        vec2(
            (vw - side_margin * 2.0).max(120.0),
            (safe_vp.bottom() - body_top).max(1.0),
        ),
    );

    GameDetailLayout {
        viewport: safe_vp,
        hero_rect,
        hero_fade_rect,
        logo_rect,
        action_strip_rect,
        cta_rect,
        stats_rect,
        stat_slots,
        icon_button_rects,
        body_rect,
    }
}

/// Paint the Game Detail top `38%` full-bleed hero banner with bottom linear
/// gradient fade into `#0e141b` and overlaid game logo/title.
pub fn paint_game_detail_hero(
    ui: &Ui,
    layout: &GameDetailLayout,
    hero_urls: &[&str],
    logo_urls: &[&str],
    title: &str,
) {
    let painter = ui.painter();
    painter.rect_filled(layout.hero_rect, CornerRadius::ZERO, STEAM_SURFACE);

    if !hero_urls.is_empty() {
        let _ = w::paint_cover_first(ui, layout.hero_rect, hero_urls, CornerRadius::ZERO);
    } else {
        paint_vertical_gradient(
            painter,
            layout.hero_rect,
            STEAM_SURFACE,
            STEAM_VIEWPORT_BG,
        );
    }

    // Two-stage smooth linear gradient dissolve into `#0e141b`.
    let mid_y = layout.hero_fade_rect.center().y;
    let upper_fade = Rect::from_min_max(
        layout.hero_fade_rect.min,
        pos2(layout.hero_fade_rect.right(), mid_y),
    );
    let lower_fade = Rect::from_min_max(
        pos2(layout.hero_fade_rect.left(), mid_y),
        layout.hero_fade_rect.max,
    );
    let mid_color = Color32::from_rgba_unmultiplied(
        STEAM_BG_DARK.r(),
        STEAM_BG_DARK.g(),
        STEAM_BG_DARK.b(),
        148,
    );
    paint_vertical_gradient(painter, upper_fade, Color32::TRANSPARENT, mid_color);
    paint_vertical_gradient(painter, lower_fade, mid_color, STEAM_BG_DARK);

    // Overlaid game logo artwork, falling back to bold typographic title.
    let drew_logo = !logo_urls.is_empty()
        && w::paint_cover_first(ui, layout.logo_rect, logo_urls, CornerRadius::ZERO);
    if !drew_logo {
        line(
            painter,
            pos2(layout.logo_rect.left(), layout.logo_rect.bottom() - 8.0),
            Align2::LEFT_BOTTOM,
            title,
            w::font_bold(34.0),
            STEAM_TEXT_PRIMARY,
            layout.logo_rect.width(),
        );
    }
}

/// Paint the Game Detail action strip: bright green `#59bf40` Play or blue
/// `#1a9fff` Install primary CTA, playtime / last-played / achievements quick
/// stats row, and right-aligned icon buttons (Controller, Properties, Info,
/// Favorite).
#[allow(clippy::too_many_arguments)]
pub fn paint_game_detail_action_strip(
    painter: &Painter,
    layout: &GameDetailLayout,
    cta: PrimaryCtaKind,
    cta_label: &str,
    cta_focused: bool,
    stats: &[(&str, &str); 3],
    is_favorite: bool,
    focused_icon: Option<DetailIconAction>,
) {
    // Seamless dark strip backdrop.
    painter.rect_filled(layout.action_strip_rect, CornerRadius::ZERO, STEAM_BG_DARK);

    // 1. Primary CTA button (Play `#59bf40` / Install `#1a9fff`).
    let base_fill = cta.fill_color();
    let fill = if cta_focused {
        w::mix(base_fill, Color32::WHITE, 0.12)
    } else {
        base_fill
    };
    let cta_r = 4.0;
    painter.rect_filled(layout.cta_rect, radius(cta_r), fill);
    if cta_focused {
        paint_steam_focus_ring(painter, layout.cta_rect, cta_r, 1.0);
    }

    let font = w::font_bold(19.0);
    let icon_glyph = cta.icon();
    let icon_w = 24.0;
    let label_w = text_width(painter, cta_label, font.clone());
    let start_x = layout.cta_rect.center().x - (icon_w + label_w) * 0.5;
    painter.text(
        pos2(start_x, layout.cta_rect.center().y),
        Align2::LEFT_CENTER,
        icon_glyph,
        w::font(19.0),
        STEAM_TEXT_PRIMARY,
    );
    painter.text(
        pos2(start_x + icon_w, layout.cta_rect.center().y),
        Align2::LEFT_CENTER,
        cta_label,
        font,
        STEAM_TEXT_PRIMARY,
    );

    // 2. Quick stats row (Playtime / Last Played / Achievements).
    for (slot, (label, value)) in layout.stat_slots.iter().zip(stats.iter()) {
        line(
            painter,
            pos2(slot.left(), slot.top() + 2.0),
            Align2::LEFT_TOP,
            label,
            w::font_semibold(11.5),
            STEAM_TEXT_MUTED,
            slot.width(),
        );
        line(
            painter,
            pos2(slot.left(), slot.bottom() - 2.0),
            Align2::LEFT_BOTTOM,
            value,
            w::font_bold(15.5),
            STEAM_TEXT_PRIMARY,
            slot.width(),
        );
    }

    // 3. Right-aligned icon buttons (Controller, Properties/Gear, Info, Favorite).
    for (action, rect) in layout.icon_button_rects {
        let focused = focused_icon == Some(action);
        let bg = if focused {
            STEAM_ELEVATED_FOCUSED
        } else {
            STEAM_ELEVATED
        };
        let fg = if action == DetailIconAction::Favorite && is_favorite {
            STEAM_FAVORITE_GOLD
        } else if focused {
            STEAM_TEXT_PRIMARY
        } else {
            STEAM_TEXT_SECONDARY
        };
        painter.rect_filled(rect, radius(4.0), bg);
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            action.icon(),
            w::font(20.0),
            fg,
        );
        if focused {
            paint_steam_focus_ring(painter, rect, 4.0, 1.0);
        }
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn is_positive_rect(r: Rect) -> bool {
        r.width() > 0.0
            && r.height() > 0.0
            && r.min.x.is_finite()
            && r.min.y.is_finite()
            && r.max.x.is_finite()
            && r.max.y.is_finite()
    }

    fn rects_strictly_overlap(a: Rect, b: Rect) -> bool {
        a.min.x < b.max.x && a.max.x > b.min.x && a.min.y < b.max.y && a.max.y > b.min.y
    }

    fn assert_no_overlaps(rects: &[Rect], context: &str) {
        for (i, r) in rects.iter().enumerate() {
            assert!(is_positive_rect(*r), "{context}: rect[{i}] is not positive: {r:?}");
            for (j, other) in rects.iter().enumerate().skip(i + 1) {
                assert!(
                    !rects_strictly_overlap(*r, *other),
                    "{context}: rect[{i}] ({r:?}) overlaps rect[{j}] ({other:?})"
                );
            }
        }
    }

    #[test]
    fn handheld_1080p_150_and_800p_100_library_grid_have_five_columns() {
        let vp_1080p_150 = ViewportMetrics::handheld_1080p_150().logical_rect();
        let vp_800p_100 = ViewportMetrics::deck_800p_100().logical_rect();

        assert_eq!(vp_1080p_150.size(), vec2(1280.0, 720.0));
        assert_eq!(vp_800p_100.size(), vec2(1280.0, 800.0));

        let cfg = LibraryGridConfig::default();
        let layout_1080 =
            compute_library_grid_layout(vp_1080p_150, LibraryCategory::AllGames, 12, Some(0), &cfg);
        let layout_800 =
            compute_library_grid_layout(vp_800p_100, LibraryCategory::Installed, 12, Some(3), &cfg);

        assert_eq!(layout_1080.columns, 5, "1080p @ 150% must yield 5 columns");
        assert_eq!(layout_800.columns, 5, "800p @ 100% must yield 5 columns");
        assert_eq!(layout_1080.rows, 3);
        assert_eq!(layout_800.rows, 3);
    }

    #[test]
    fn library_grid_cells_have_exact_2_3_aspect_and_1_04x_focus_zoom() {
        assert!((GRID_FOCUS_ZOOM - 1.04).abs() < 1e-6, "unified Steam focus zoom must be 1.04x");
        let vp = ViewportMetrics::handheld_1080p_150().logical_rect();
        let cfg = LibraryGridConfig::default();
        let layout =
            compute_library_grid_layout(vp, LibraryCategory::Favorites, 15, Some(7), &cfg);

        assert_eq!(layout.cells.len(), 15);
        for cell in &layout.cells {
            assert!(is_positive_rect(cell.base_rect));
            assert!(is_positive_rect(cell.focused_rect));
            assert!(is_positive_rect(cell.overlay_strip_rect));

            let ratio = cell.base_rect.width() / cell.base_rect.height();
            assert!(
                (ratio - CAPSULE_PORTRAIT_RATIO).abs() < 1e-4,
                "expected 2:3 ratio, got {ratio}"
            );

            let zoom_x = cell.focused_rect.width() / cell.base_rect.width();
            let zoom_y = cell.focused_rect.height() / cell.base_rect.height();
            assert!((zoom_x - GRID_FOCUS_ZOOM).abs() < 1e-4, "expected 1.04x width zoom, got {zoom_x}");
            assert!((zoom_y - GRID_FOCUS_ZOOM).abs() < 1e-4, "expected 1.04x height zoom, got {zoom_y}");
            assert!((cell.focused_rect.center().x - cell.base_rect.center().x).abs() < 1e-3);
            assert!((cell.focused_rect.center().y - cell.base_rect.center().y).abs() < 1e-3);
        }

        let base_rects: Vec<Rect> = layout.cells.iter().map(|c| c.base_rect).collect();
        assert_no_overlaps(&base_rects, "library grid base cells");

        let tab_rects: Vec<Rect> = layout.tabs.iter().map(|t| t.rect).collect();
        assert_no_overlaps(&tab_rects, "library category tabs");
    }

    #[test]
    fn library_category_labels_match_steam_game_mode_spec() {
        let labels: Vec<&str> = LibraryCategory::ALL.iter().map(|c| c.label()).collect();
        assert_eq!(
            labels,
            vec!["全部游戏", "已安装", "收藏", "很棒的体验", "非 Steam", "原声音轨"]
        );
    }

    #[test]
    fn home_carousel_focused_card_expands_to_wide_hero_and_neighbors_stay_2_3() {
        let vp = ViewportMetrics::deck_800p_100().logical_rect();

        for mode in [HeroAspectMode::Capsule215, HeroAspectMode::Wide16x9] {
            let cfg = RecentCarouselConfig {
                hero_aspect: mode,
                ..Default::default()
            };
            let layout = compute_recent_carousel_layout(vp, 6, 0, 1.0, &cfg);
            assert_eq!(layout.cards.len(), 6);

            let first = &layout.cards[0];
            assert!(first.focused);
            assert!(first.is_wide_hero);
            let first_ratio = first.base_rect.width() / first.base_rect.height();
            assert!(
                (first_ratio - mode.ratio()).abs() < 1e-3,
                "mode {mode:?}: expected hero ratio {}, got {first_ratio}",
                mode.ratio()
            );

            for card in &layout.cards[1..] {
                assert!(!card.focused);
                assert!(!card.is_wide_hero);
                let ratio = card.base_rect.width() / card.base_rect.height();
                assert!(
                    (ratio - CAPSULE_PORTRAIT_RATIO).abs() < 1e-3,
                    "neighbor card {} expected 2:3 ratio, got {ratio}",
                    card.index
                );
            }

            let card_rects: Vec<Rect> = layout.cards.iter().map(|c| c.base_rect).collect();
            assert_no_overlaps(&card_rects, "home carousel cards");
        }
    }

    #[test]
    fn home_carousel_handles_mid_focus_scroll_and_partial_expansion() {
        let vp = ViewportMetrics::handheld_1080p_150().logical_rect();
        let cfg = RecentCarouselConfig::default();
        let layout = compute_recent_carousel_layout(vp, 8, 4, 0.5, &cfg);

        assert_eq!(layout.cards.len(), 8);
        let focused = &layout.cards[4];
        let ratio = focused.base_rect.width() / focused.base_rect.height();
        assert!(ratio > CAPSULE_PORTRAIT_RATIO && ratio < HERO_CAPSULE_215_RATIO);
        assert!(layout.scroll_offset_x >= 0.0);

        let card_rects: Vec<Rect> = layout.cards.iter().map(|c| c.base_rect).collect();
        assert_no_overlaps(&card_rects, "home carousel mid-focus");
    }

    #[test]
    fn game_detail_hero_is_38_percent_and_action_strip_has_zero_overlaps() {
        let cfg = GameDetailConfig::default();
        for vp in [
            ViewportMetrics::handheld_1080p_150().logical_rect(),
            ViewportMetrics::deck_800p_100().logical_rect(),
            ViewportMetrics::from_physical(1920.0, 1080.0, 1.0).logical_rect(),
        ] {
            let layout = compute_game_detail_layout(vp, &cfg);

            assert!(is_positive_rect(layout.hero_rect));
            assert!(is_positive_rect(layout.hero_fade_rect));
            assert!(is_positive_rect(layout.logo_rect));
            assert!(is_positive_rect(layout.action_strip_rect));
            assert!(is_positive_rect(layout.body_rect));

            let hero_frac = layout.hero_rect.height() / vp.height();
            assert!(
                (hero_frac - DETAIL_HERO_HEIGHT_FRACTION).abs() < 1e-3,
                "expected 38% hero height for {:?}, got {hero_frac}",
                vp.size()
            );

            // Verify all action strip interactive/stat elements are non-overlapping.
            let mut strip_items = vec![layout.cta_rect];
            strip_items.extend_from_slice(&layout.stat_slots);
            for (_, rect) in layout.icon_button_rects {
                strip_items.push(rect);
            }
            assert_no_overlaps(&strip_items, "game detail action strip items");

            // Verify icon buttons are strictly ordered left-to-right.
            for pair in layout.icon_button_rects.windows(2) {
                assert!(pair[0].1.right() < pair[1].1.left());
            }
        }
    }

    #[test]
    fn steam_palette_and_cta_colors_match_exact_hex_spec() {
        assert_eq!(STEAM_CHROME_DARK, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(STEAM_VIEWPORT_BG, Color32::from_rgb(0x14, 0x1a, 0x21));
        assert_eq!(STEAM_BG_DARK, Color32::from_rgb(0x14, 0x1a, 0x21));
        assert_eq!(STEAM_SURFACE, Color32::from_rgb(0x23, 0x26, 0x2e));
        assert_eq!(STEAM_ELEVATED, Color32::from_rgb(0x23, 0x26, 0x2e));
        assert_eq!(STEAM_BORDER, Color32::from_rgb(0x3d, 0x44, 0x50));
        assert_eq!(STEAM_TEXT_PRIMARY, Color32::from_rgb(0xff, 0xff, 0xff));
        assert_eq!(FOCUS_RING_WIDTH, 2.0);
        assert_eq!(PrimaryCtaKind::Play.fill_color(), Color32::from_rgb(0x59, 0xbf, 0x40));
        assert_eq!(PrimaryCtaKind::Install.fill_color(), Color32::from_rgb(0x1a, 0x9f, 0xff));
    }

    #[test]
    fn edge_case_empty_and_single_item_layouts_never_produce_negative_rects() {
        let vp = ViewportMetrics::handheld_1080p_150().logical_rect();

        let empty_carousel =
            compute_recent_carousel_layout(vp, 0, 0, 1.0, &RecentCarouselConfig::default());
        assert!(empty_carousel.cards.is_empty());
        assert!(is_positive_rect(empty_carousel.backdrop_rect));
        assert!(is_positive_rect(empty_carousel.header_rect));
        assert!(is_positive_rect(empty_carousel.strip_rect));

        let empty_grid = compute_library_grid_layout(
            vp,
            LibraryCategory::Soundtracks,
            0,
            None,
            &LibraryGridConfig::default(),
        );
        assert!(empty_grid.cells.is_empty());
        assert_eq!(empty_grid.rows, 0);
        assert!(is_positive_rect(empty_grid.tab_bar_rect));
        assert!(is_positive_rect(empty_grid.grid_area_rect));

        let single_grid = compute_library_grid_layout(
            vp,
            LibraryCategory::NonSteam,
            1,
            Some(0),
            &LibraryGridConfig::default(),
        );
        assert_eq!(single_grid.cells.len(), 1);
        assert!(is_positive_rect(single_grid.cells[0].base_rect));
        assert!(is_positive_rect(single_grid.cells[0].focused_rect));
    }

    #[test]
    fn odin3_1080p_high_ppi_scale_produces_five_library_columns() {
        // Odin 3 1920x1080 with Big Picture effective scale s ~= 2.07 and tighter 3.5% side pad.
        let view_w = 1920.0_f32;
        let lib_pad = (99.4_f32).min(view_w * 0.035).max(24.0);
        let content_w = view_w - 2.0 * lib_pad;
        let grid_scale = (view_w / 1280.0).max(0.5);
        assert_eq!(
            responsive_library_columns(content_w, 18.0 * grid_scale, grid_scale),
            5,
            "1920x1080 normalized grid_scale must yield 5 columns"
        );
        // Even if called directly with Odin 3 raw s = 2.07, wide content_w >= 960 still yields 5 columns.
        assert_eq!(
            responsive_library_columns(content_w, 18.0 * 2.07, 2.07),
            5,
            "1920x1080 at raw s=2.07 must not collapse to 4 columns"
        );
        // Standard 1280x720 at s = 1.0 stays 5 columns.
        let pad_720 = (48.0_f32).min(1280.0 * 0.035).max(24.0);
        assert_eq!(
            responsive_library_columns(1280.0 - 2.0 * pad_720, 18.0, 1.0),
            5,
            "1280x720 at s=1.0 must yield 5 columns"
        );
        // Narrow viewport (< 960px) still adapts below 5 columns.
        assert_eq!(responsive_library_columns(640.0, 16.0, 1.0), 3);
    }

    #[test]
    fn paint_steam_focus_ring_emits_single_white_frame_stroke() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 300.0));
        let card = Rect::from_min_size(pos2(60.0, 60.0), vec2(180.0, 220.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_steam_focus_ring(ui.painter(), card, 2.0, 1.0);
        });
        out.textures_delta.clear();
        let strokes: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.stroke.width > 0.0 => Some((r.stroke.width, r.stroke.color)),
                _ => None,
            })
            .collect();
        assert_eq!(strokes.len(), 1, "must draw exactly one crisp white focus stroke");
        assert!((strokes[0].0 - (FOCUS_RING_WIDTH + 0.5)).abs() < 1e-4);
        assert_eq!(strokes[0].1, STEAM_TEXT_PRIMARY);
    }

    #[test]
    fn library_tabs_and_detail_controls_meet_44px_across_scales() {
        let vp = ViewportMetrics::handheld_1080p_150().logical_rect();
        for scale in [0.67_f32, 1.0, 1.5, 0.0, -1.0, f32::NAN, f32::INFINITY] {
            let grid_cfg = LibraryGridConfig {
                ui_scale: scale,
                ..Default::default()
            };
            let grid = compute_library_grid_layout(vp, LibraryCategory::AllGames, 10, Some(0), &grid_cfg);
            assert!(
                grid.tab_bar_rect.height() >= MIN_HIT_TARGET_PX - 1e-3,
                "scale={scale:?}: library tab bar height {:.2} < 44px",
                grid.tab_bar_rect.height()
            );
            for tab in &grid.tabs {
                assert!(is_positive_rect(tab.rect));
                assert!(
                    tab.rect.height() >= MIN_HIT_TARGET_PX - 1e-3,
                    "scale={scale:?}: library tab {:?} height {:.2} < 44px",
                    tab.category,
                    tab.rect.height()
                );
            }
            let base_rects: Vec<Rect> = grid.cells.iter().map(|c| c.base_rect).collect();
            assert_no_overlaps(&base_rects, "scaled library grid cells");

            let detail_cfg = GameDetailConfig {
                ui_scale: scale,
                ..Default::default()
            };
            let detail = compute_game_detail_layout(vp, &detail_cfg);
            assert!(
                detail.cta_rect.height() >= MIN_HIT_TARGET_PX - 1e-3,
                "scale={scale:?}: detail CTA height {:.2} < 44px",
                detail.cta_rect.height()
            );
            for (action, rect) in detail.icon_button_rects {
                assert!(
                    rect.height() >= MIN_HIT_TARGET_PX - 1e-3
                        && rect.width() >= MIN_HIT_TARGET_PX - 1e-3,
                    "scale={scale:?}: detail icon {action:?} size {:?} < 44px",
                    rect.size()
                );
            }

            let carousel_cfg = RecentCarouselConfig {
                ui_scale: scale,
                ..Default::default()
            };
            let carousel = compute_recent_carousel_layout(vp, 5, 0, f32::NAN, &carousel_cfg);
            assert_eq!(carousel.cards.len(), 5);
            for card in &carousel.cards {
                assert!(is_positive_rect(card.base_rect));
            }
        }
    }

    #[test]
    fn focused_library_capsule_emits_single_white_focus_stroke_and_survives_nan() {
        let ctx = egui::Context::default();
        let vp = ViewportMetrics::handheld_1080p_150().logical_rect();
        let layout = compute_library_grid_layout(
            vp,
            LibraryCategory::AllGames,
            1,
            Some(0),
            &LibraryGridConfig::default(),
        );
        let item = LibraryGridItemState {
            title: "Portal 2",
            cover_urls: &[],
            installed: true,
            has_update: false,
            deck_compat: DeckCompatBadge::Verified,
        };
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(vp), ..Default::default() }, |ui| {
            paint_library_grid_cell(ui, &layout.cells[0], &item, 1.0, 4.0);
        });
        out.textures_delta.clear();
        let strokes: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.stroke.width > 0.0 => Some((r.stroke.width, r.stroke.color)),
                _ => None,
            })
            .collect();
        assert_eq!(strokes.len(), 1, "focused library capsule must have strictly 1 white focus stroke (no double border)");
        assert_eq!(strokes[0].1, STEAM_TEXT_PRIMARY);

        // Non-finite focus_t and rounding must not panic or emit stray focus strokes.
        let mut nan_out = ctx.run_ui(egui::RawInput { screen_rect: Some(vp), ..Default::default() }, |ui| {
            paint_library_grid_cell(ui, &layout.cells[0], &item, f32::NAN, f32::NAN);
            paint_steam_focus_ring(ui.painter(), layout.cells[0].base_rect, f32::NAN, f32::NAN);
        });
        nan_out.textures_delta.clear();
        let nan_strokes = nan_out
            .shapes
            .iter()
            .filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.stroke.width > 0.0))
            .count();
        assert_eq!(nan_strokes, 0, "NaN focus strength must not emit a focus border");
    }

    #[test]
    fn paint_steam_glass_backdrop_emits_radial_gradient_and_high_contrast_black() {
        let ctx = egui::Context::default();
        let vp = ViewportMetrics::handheld_1080p_150().logical_rect();

        // 1. Standard Steam Game Mode: radial glass gradient centered at (45%, 35%).
        let mut out_glass = ctx.run_ui(egui::RawInput { screen_rect: Some(vp), ..Default::default() }, |ui| {
            paint_steam_glass_backdrop(ui.painter(), vp, false);
        });
        out_glass.textures_delta.clear();
        let meshes: Vec<_> = out_glass
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Mesh(m) => Some(m),
                _ => None,
            })
            .collect();
        assert_eq!(meshes.len(), 1, "glass backdrop must emit 1 radial gradient mesh");
        let mesh = &meshes[0];
        let expected_center = pos2(vp.left() + vp.width() * 0.45, vp.top() + vp.height() * 0.35);
        assert!((mesh.vertices[0].pos.x - expected_center.x).abs() < 1e-3);
        assert!((mesh.vertices[0].pos.y - expected_center.y).abs() < 1e-3);
        assert_eq!(mesh.vertices[0].color, SpPalette::GLASS_RADIAL_CENTER);
        assert_eq!(mesh.vertices[1].color, SpPalette::GLASS_RADIAL_EDGE);

        // 2. High-contrast mode: solid #000000 with zero gradient meshes.
        let mut out_hc = ctx.run_ui(egui::RawInput { screen_rect: Some(vp), ..Default::default() }, |ui| {
            paint_steam_glass_backdrop(ui.painter(), vp, true);
        });
        out_hc.textures_delta.clear();
        let hc_meshes = out_hc
            .shapes
            .iter()
            .filter(|s| matches!(s.shape, egui::Shape::Mesh(_)))
            .count();
        assert_eq!(hc_meshes, 0, "high-contrast backdrop must not emit radial gradient mesh");
        let hc_fills: Vec<_> = out_hc
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.fill.a() > 0 => Some(r.fill),
                _ => None,
            })
            .collect();
        assert_eq!(hc_fills, vec![Color32::BLACK]);

        // 3. Degenerate / NaN rect emits zero shapes without panicking.
        let mut out_nan = ctx.run_ui(egui::RawInput { screen_rect: Some(vp), ..Default::default() }, |ui| {
            paint_steam_glass_backdrop(
                ui.painter(),
                Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(100.0, 100.0)),
                false,
            );
            paint_steam_glass_backdrop(
                ui.painter(),
                Rect::from_min_size(pos2(0.0, 0.0), vec2(0.0, 100.0)),
                true,
            );
        });
        out_nan.textures_delta.clear();
        assert!(out_nan.shapes.is_empty());
    }
}
