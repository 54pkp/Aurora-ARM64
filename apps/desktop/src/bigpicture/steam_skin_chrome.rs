//! SteamOS / Steam Deck Game Mode skin chrome layout & painting helpers.
//!
//! Self-contained, pure-geometry + `egui::Painter` helpers for non-web Big Picture
//! surfaces:
//! - Top status header bar (6-tab strip, search trigger pill, notification bell
//!   badge, Wi-Fi signal icon, battery percentage + charging bolt, live clock,
//!   circular user avatar with online/in-game status ring).
//! - Left Steam Menu sidebar (`320px` base width) with exact Game Mode section
//!   ordering (`主页 / 库 / 商店 / 好友与聊天 / 媒体 / 下载 / 设置 / 电源`) and
//!   white-inverted focus pill styling (`#ffffff` bg + `#0e141b` dark text).
//! - Bottom button prompt footer bar (`48px` base height) with circular/pill
//!   glyph badges (`A 选择`, `B 返回`, `X 搜索`, `Y 筛选`, `≡ 菜单`, `··· 快捷菜单`)
//!   respecting `swap_ab` dynamically.

#![allow(dead_code)]

use egui::{Align2, Color32, CornerRadius, Painter, Pos2, Rect, Stroke, StrokeKind, pos2, vec2};
use i18n::t;
use ui::{icons, widgets as w};

use super::paint;

/// Base (100% scale) height of the top status header bar.
pub const HEADER_BASE_HEIGHT: f32 = 56.0;
/// Base (100% scale) width of the left Steam Menu sidebar.
pub const SIDEBAR_BASE_WIDTH: f32 = 320.0;
/// Base (100% scale) height of the bottom button prompt footer hit band (`>= 44px`).
pub const FOOTER_BASE_HEIGHT: f32 = 48.0;
/// Base (100% scale) visual height of the verbatim `.BasicFooter` bar (`40–44px`).
pub const FOOTER_VISUAL_BASE_HEIGHT: f32 = 42.0;
/// Default scrolled opacity of the Steam Game Mode top header backdrop (`90%`).
pub const HEADER_DEFAULT_BG_OPACITY: f32 = 0.90;

/// Sanitize a dynamic top-header background opacity into `0.0..=1.0`.
/// Non-finite values (`NaN`, `±inf`) fall back safely to [`HEADER_DEFAULT_BG_OPACITY`].
#[inline]
pub fn sanitize_header_bg_opacity(opacity: f32) -> f32 {
    if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        HEADER_DEFAULT_BG_OPACITY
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

/// Returns `true` when a footer button glyph string contains zero tofu-prone emoji,
/// replacement characters, or control characters.
pub fn footer_glyph_is_tofu_safe(glyph: &str) -> bool {
    !glyph.is_empty()
        && glyph.chars().all(|c| {
            !c.is_control()
                && c != '\u{FFFD}'
                && !('\u{2600}'..='\u{27BF}').contains(&c)
                && (c as u32) < 0x1F000
        })
}

/// Steam Game Mode chrome palette tokens sourced canonically from `steam_sp_tokens::SpPalette`.
pub mod palette {
    use egui::Color32;

    use super::super::steam_sp_tokens::SpPalette;

    /// Deepest backdrop (`#060a0e`, `--color-greyneutral-1`).
    pub const BG_DEEPEST: Color32 = SpPalette::GREYNEUTRAL_1;
    /// Translucent `#0e141b` header backdrop at 90% alpha (premultiplied RGBA).
    pub const HEADER_BG: Color32 = Color32::from_rgba_premultiplied(13, 18, 24, 230);
    /// Left Steam Menu sidebar fill (`#0e141b`, `--menu-background`).
    pub const SIDEBAR_BG: Color32 = SpPalette::GREYNEUTRAL_2;
    /// Bottom prompt footer backdrop (`rgba(0,0,0,0.55)`, verbatim `.BasicFooter`).
    pub const FOOTER_BG: Color32 = SpPalette::FOOTER_TRANSLUCENT_BG;
    /// Bottom prompt footer backdrop inside QAM or high-contrast mode (`#000000`).
    pub const FOOTER_QAM_BG: Color32 = SpPalette::FOOTER_QAM_BG;
    /// Subtle `0.05` white gradient peak along the top edge of `.BasicFooter`.
    pub const FOOTER_TOP_HAIRLINE: Color32 = Color32::from_rgba_premultiplied(13, 13, 13, 13);
    /// Divider / subtle border (`#3d4450`, `--color-greyneutral-8`).
    pub const HAIRLINE: Color32 = SpPalette::GREYNEUTRAL_8;

    /// Focused sidebar pill: white-inverted (`#ffffff` bg + `#0e141b` dark text).
    pub const SIDEBAR_FOCUS_BG: Color32 = SpPalette::FOCUS_BG;
    pub const SIDEBAR_FOCUS_FG: Color32 = SpPalette::FOCUS_INK;
    /// Hovered sidebar pill (`#2d323d`, `--color-greyneutral-7`).
    pub const SIDEBAR_HOVER_BG: Color32 = SpPalette::GREYNEUTRAL_7;

    /// Neutral text & surface tokens (`sp.css` neutral-grey ramp).
    pub const TEXT_PRIMARY: Color32 = SpPalette::HIGH_EMPHASIS;
    pub const TEXT_IDLE: Color32 = SpPalette::GREYNEUTRAL_12;
    pub const TEXT_DIM: Color32 = SpPalette::GREYNEUTRAL_11;
    pub const PILL_BG: Color32 = SpPalette::GREYNEUTRAL_6;
    pub const PILL_BG_ACTIVE: Color32 = SpPalette::GREYNEUTRAL_7;
    pub const ACCENT_BLUE: Color32 = SpPalette::BLUE_8;
    pub const PLAY_GREEN: Color32 = SpPalette::PLAY_GREEN;

    /// User presence ring colors (`sp.css` Friends UI).
    pub const STATUS_ONLINE: Color32 = SpPalette::FRIEND_ONLINE;
    pub const STATUS_IN_GAME: Color32 = SpPalette::FRIEND_IN_GAME;
    pub const STATUS_AWAY: Color32 = SpPalette::AMBER;
    pub const STATUS_OFFLINE: Color32 = SpPalette::FRIEND_OFFLINE;

    /// Battery & telemetry colors.
    pub const BATTERY_OK: Color32 = SpPalette::GREYNEUTRAL_12;
    pub const BATTERY_CHARGING: Color32 = SpPalette::PLAY_GREEN;
    pub const BATTERY_LOW: Color32 = SpPalette::DANGER;
}

/// Tabs displayed in the top status header bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HeaderTab {
    Home,
    Library,
    Store,
    Media,
    Downloads,
    Friends,
}

impl HeaderTab {
    pub const ALL: [Self; 6] = [
        Self::Home,
        Self::Library,
        Self::Store,
        Self::Media,
        Self::Downloads,
        Self::Friends,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Library => "Library",
            Self::Store => "Store",
            Self::Media => "Media",
            Self::Downloads => "Downloads",
            Self::Friends => "Friends",
        }
    }

    pub const fn zh_label(self) -> &'static str {
        match self {
            Self::Home => "主页",
            Self::Library => "库",
            Self::Store => "商店",
            Self::Media => "媒体",
            Self::Downloads => "下载",
            Self::Friends => "好友",
        }
    }

    /// Localized tab label across all supported locales via `i18n::t!()`.
    pub fn localized_label(self) -> &'static str {
        match self {
            Self::Home => t!("Home"),
            Self::Library => t!("Library"),
            Self::Store => t!("Store"),
            Self::Media => t!("Screenshots"),
            Self::Downloads => t!("Downloads"),
            Self::Friends => t!("Friends"),
        }
    }

    pub const fn icon(self) -> &'static str {
        match self {
            Self::Home => icons::HOUSE,
            Self::Library => icons::BOOKS,
            Self::Store => icons::STORE,
            Self::Media => icons::IMAGE,
            Self::Downloads => icons::DOWNLOAD,
            Self::Friends => icons::USERS,
        }
    }
}

/// Sections in the left Steam Menu sidebar in exact Steam Game Mode order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SidebarSection {
    Home,
    Library,
    Store,
    FriendsAndChat,
    Media,
    Downloads,
    Settings,
    Power,
}

impl SidebarSection {
    pub const ALL: [Self; 8] = [
        Self::Home,
        Self::Library,
        Self::Store,
        Self::FriendsAndChat,
        Self::Media,
        Self::Downloads,
        Self::Settings,
        Self::Power,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Home => "主页",
            Self::Library => "库",
            Self::Store => "商店",
            Self::FriendsAndChat => "好友与聊天",
            Self::Media => "媒体",
            Self::Downloads => "下载",
            Self::Settings => "设置",
            Self::Power => "电源",
        }
    }

    pub const fn icon(self) -> &'static str {
        match self {
            Self::Home => icons::HOUSE,
            Self::Library => icons::BOOKS,
            Self::Store => icons::STORE,
            Self::FriendsAndChat => icons::USERS,
            Self::Media => icons::IMAGE,
            Self::Downloads => icons::DOWNLOAD,
            Self::Settings => icons::GEAR,
            Self::Power => icons::POWER,
        }
    }
}

/// Online status ring state for the header circular user avatar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum UserPresence {
    #[default]
    Online,
    InGame,
    Away,
    Offline,
}

impl UserPresence {
    pub const fn ring_color(self) -> Color32 {
        match self {
            Self::Online => palette::STATUS_ONLINE,
            Self::InGame => palette::STATUS_IN_GAME,
            Self::Away => palette::STATUS_AWAY,
            Self::Offline => palette::STATUS_OFFLINE,
        }
    }
}

/// Visual shape of a footer button glyph badge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlyphShape {
    Circle,
    Pill,
}

/// Logical action represented by a bottom footer prompt item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FooterAction {
    Select,
    Back,
    Search,
    Filter,
    Menu,
    QuickAccess,
}

/// Single prompt entry rendered in the bottom button prompt footer bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FooterPromptItem {
    pub action: FooterAction,
    pub glyph: &'static str,
    pub label: &'static str,
    pub shape: GlyphShape,
}

impl FooterPromptItem {
    pub const fn new(
        action: FooterAction,
        glyph: &'static str,
        label: &'static str,
        shape: GlyphShape,
    ) -> Self {
        Self { action, glyph, label, shape }
    }
}

/// Build the default Steam Game Mode footer prompt list, respecting `swap_ab`.
///
/// - When `swap_ab` is `false` (Xbox / Steam Deck): `A 选择`, `B 返回`, `X 搜索`, `Y 筛选`, `≡ 菜单`, `··· 快捷菜单`.
/// - When `swap_ab` is `true` (Nintendo / swapped): `B 选择`, `A 返回`, `X 搜索`, `Y 筛选`, `≡ 菜单`, `··· 快捷菜单`.
pub fn default_footer_prompts(swap_ab: bool) -> [FooterPromptItem; 6] {
    let (select_glyph, back_glyph) = if swap_ab { ("B", "A") } else { ("A", "B") };
    [
        FooterPromptItem::new(FooterAction::Select, select_glyph, "选择", GlyphShape::Circle),
        FooterPromptItem::new(FooterAction::Back, back_glyph, "返回", GlyphShape::Circle),
        FooterPromptItem::new(FooterAction::Search, "X", "搜索", GlyphShape::Circle),
        FooterPromptItem::new(FooterAction::Filter, "Y", "筛选", GlyphShape::Circle),
        FooterPromptItem::new(FooterAction::Menu, "≡", "菜单", GlyphShape::Pill),
        FooterPromptItem::new(FooterAction::QuickAccess, "···", "快捷菜单", GlyphShape::Pill),
    ]
}

/// Build localized Steam Game Mode footer prompts (`zh-CN` when `use_zh` is true, English otherwise),
/// dynamically respecting `swap_ab`.
pub fn localized_footer_prompts(swap_ab: bool, use_zh: bool) -> [FooterPromptItem; 6] {
    if use_zh {
        return default_footer_prompts(swap_ab);
    }
    let (select_glyph, back_glyph) = if swap_ab { ("B", "A") } else { ("A", "B") };
    [
        FooterPromptItem::new(FooterAction::Select, select_glyph, "Select", GlyphShape::Circle),
        FooterPromptItem::new(FooterAction::Back, back_glyph, "Back", GlyphShape::Circle),
        FooterPromptItem::new(FooterAction::Search, "X", "Search", GlyphShape::Circle),
        FooterPromptItem::new(FooterAction::Filter, "Y", "Filter", GlyphShape::Circle),
        FooterPromptItem::new(FooterAction::Menu, "≡", "Menu", GlyphShape::Pill),
        FooterPromptItem::new(FooterAction::QuickAccess, "···", "Quick Access", GlyphShape::Pill),
    ]
}

/// Build locale-aware (`i18n::t!()`) Steam Game Mode footer prompts across all 5 locales,
/// respecting both `swap_ab` and `pad_mode` (gamepad circles/pills vs keyboard key caps).
pub fn i18n_footer_prompts(swap_ab: bool, pad_mode: bool) -> [FooterPromptItem; 6] {
    if !pad_mode {
        return [
            FooterPromptItem::new(FooterAction::Select, "Enter", t!("Select"), GlyphShape::Pill),
            FooterPromptItem::new(FooterAction::Back, "Esc", t!("Back"), GlyphShape::Pill),
            FooterPromptItem::new(FooterAction::Search, "X", t!("Search"), GlyphShape::Pill),
            FooterPromptItem::new(FooterAction::Filter, "Y", t!("Filter"), GlyphShape::Pill),
            FooterPromptItem::new(FooterAction::Menu, "M", t!("Menu"), GlyphShape::Pill),
            FooterPromptItem::new(FooterAction::QuickAccess, "F2", t!("Quick Access"), GlyphShape::Pill),
        ];
    }
    let (select_glyph, back_glyph) = if swap_ab { ("B", "A") } else { ("A", "B") };
    [
        FooterPromptItem::new(FooterAction::Select, select_glyph, t!("Select"), GlyphShape::Circle),
        FooterPromptItem::new(FooterAction::Back, back_glyph, t!("Back"), GlyphShape::Circle),
        FooterPromptItem::new(FooterAction::Search, "X", t!("Search"), GlyphShape::Circle),
        FooterPromptItem::new(FooterAction::Filter, "Y", t!("Filter"), GlyphShape::Circle),
        FooterPromptItem::new(FooterAction::Menu, "≡", t!("Menu"), GlyphShape::Pill),
        FooterPromptItem::new(FooterAction::QuickAccess, "···", t!("Quick Access"), GlyphShape::Pill),
    ]
}

/// Contextual footer prompt item with owned/borrowed label for split left/right Steam footer rendering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextualPrompt<'a> {
    pub glyph: &'a str,
    pub label: &'a str,
    pub shape: GlyphShape,
    /// When `true`, renders on the left side of the footer (e.g. `STEAM Menu`).
    pub align_left: bool,
    /// Index into caller's `hints` slice so pointer clicks map back to the exact `Press`.
    pub hint_index: usize,
}

/// Compute the bottom-anchored `.BasicFooter` visual rect (`40–44px` at 1.0x scale)
/// inside the `>= 44px` touch hit band `bar_rect`.
pub fn footer_visual_rect(bar_rect: Rect, scale: f32) -> Rect {
    let s = sanitize_scale(scale);
    let visual_h = (FOOTER_VISUAL_BASE_HEIGHT * s)
        .clamp(40.0, bar_rect.height().max(40.0))
        .min(bar_rect.height());
    Rect::from_min_max(
        pos2(bar_rect.left(), bar_rect.bottom() - visual_h),
        bar_rect.max,
    )
}

/// Paint the verbatim `.BasicFooter` backdrop (`rgba(0,0,0,0.55)` translucent fill,
/// or solid `#000000` when `in_qam || high_contrast`) with a subtle `0.05` white
/// gradient top hairline. Returns the visual footer rect.
pub fn paint_footer_backdrop(
    p: &Painter,
    bar_rect: Rect,
    scale: f32,
    in_qam: bool,
    high_contrast: bool,
) -> Rect {
    let visual_rect = footer_visual_rect(bar_rect, scale);
    let fill = if in_qam || high_contrast {
        palette::FOOTER_QAM_BG
    } else {
        palette::FOOTER_BG
    };
    p.rect_filled(visual_rect, CornerRadius::ZERO, fill);

    let top = visual_rect.top();
    let bottom = (top + 1.0).min(visual_rect.bottom());
    let mut mesh = egui::Mesh::default();
    let edge = Color32::TRANSPARENT;
    let peak = palette::FOOTER_TOP_HAIRLINE;
    mesh.colored_vertex(pos2(visual_rect.left(), top), edge);
    mesh.colored_vertex(pos2(visual_rect.center().x, top), peak);
    mesh.colored_vertex(pos2(visual_rect.right(), top), edge);
    mesh.colored_vertex(pos2(visual_rect.left(), bottom), edge);
    mesh.colored_vertex(pos2(visual_rect.center().x, bottom), peak);
    mesh.colored_vertex(pos2(visual_rect.right(), bottom), edge);
    mesh.add_triangle(0, 1, 4);
    mesh.add_triangle(0, 4, 3);
    mesh.add_triangle(1, 2, 5);
    mesh.add_triangle(1, 5, 4);
    p.add(mesh);

    visual_rect
}

/// Paint a split Steam Game Mode footer bar:
/// - Left side: `STEAM Menu` prompt (when present) + optional contextual `left_text` hint.
/// - Right side: contextual page prompts (`A`/`B`/`X`/`Y`/`QAM`).
/// Returns `(hint_index, hit_rect)` for every rendered prompt.
pub fn paint_contextual_footer_bar(
    p: &Painter,
    m: &FooterMetrics,
    prompts: &[ContextualPrompt<'_>],
    left_text: &str,
    scale: f32,
) -> Vec<(usize, Rect)> {
    paint_contextual_footer_bar_styled(p, m, prompts, left_text, scale, false, false)
}

/// Paint a split Steam Game Mode `.BasicFooter` bar with explicit QAM / high-contrast
/// backdrop selection (`rgba(0,0,0,0.55)` translucent vs `#000000` in QAM / high-contrast).
pub fn paint_contextual_footer_bar_styled(
    p: &Painter,
    m: &FooterMetrics,
    prompts: &[ContextualPrompt<'_>],
    left_text: &str,
    scale: f32,
    in_qam: bool,
    high_contrast: bool,
) -> Vec<(usize, Rect)> {
    if !rect_is_valid(m.bar_rect) {
        return Vec::new();
    }
    let s = sanitize_scale(scale);
    let visual_rect = paint_footer_backdrop(p, m.bar_rect, s, in_qam, high_contrast);

    if !rect_is_valid(m.prompts_rect) {
        return Vec::new();
    }

    let badge_h = (26.0 * s).min(visual_rect.height());
    let badge_font = w::font_bold(13.0 * s);
    let label_font = w::font_medium(14.0 * s);
    let badge_label_gap = 8.0 * s;
    let item_gap = 20.0 * s;
    let cy = visual_rect.center().y;
    let clipped = p.with_clip_rect(m.prompts_rect);

    let measure = |item: &ContextualPrompt<'_>| -> (f32, f32, f32) {
        let bw = match item.shape {
            GlyphShape::Circle => badge_h,
            GlyphShape::Pill => (paint::text_width(p, item.glyph, badge_font.clone()) + 14.0 * s).max(badge_h),
        };
        let lw = paint::text_width(p, item.label, label_font.clone());
        (bw, lw, bw + badge_label_gap + lw)
    };

    let mut hit_rects = Vec::with_capacity(prompts.len());

    // 1. Left-aligned prompts (e.g. STEAM Menu) + optional contextual left hint text.
    let mut lx = m.prompts_rect.left();
    for item in prompts.iter().filter(|it| it.align_left) {
        let (bw, lw, w_item) = measure(item);
        let badge_rect = Rect::from_min_size(pos2(lx, cy - badge_h * 0.5), vec2(bw, badge_h));
        paint_prompt_badge(&clipped, badge_rect, item.glyph, item.shape, s);
        let label_x = badge_rect.right() + badge_label_gap;
        clipped.text(
            pos2(label_x, cy),
            Align2::LEFT_CENTER,
            item.label,
            label_font.clone(),
            palette::TEXT_IDLE,
        );
        let rect = Rect::from_min_max(
            pos2(lx, m.bar_rect.top()),
            pos2(lx + w_item, m.bar_rect.bottom()),
        )
        .intersect(m.bar_rect);
        hit_rects.push((item.hint_index, rect));
        lx = label_x + lw + item_gap;
    }

    // 2. Right-aligned prompts (contextual + A / B / QAM).
    let right_items: Vec<_> = prompts.iter().filter(|it| !it.align_left).collect();
    let mut right_widths = Vec::with_capacity(right_items.len());
    let mut total_right_w = 0.0_f32;
    for (idx, item) in right_items.iter().enumerate() {
        let m_item = measure(item);
        total_right_w += m_item.2;
        if idx + 1 < right_items.len() {
            total_right_w += item_gap;
        }
        right_widths.push(m_item);
    }

    let right_start = (m.prompts_rect.right() - total_right_w).max(lx);
    if !left_text.is_empty() && right_start > lx + 12.0 * s {
        paint::line(
            &clipped,
            pos2(lx, cy),
            Align2::LEFT_CENTER,
            left_text,
            label_font.clone(),
            palette::TEXT_DIM,
            (right_start - lx - 12.0 * s).max(1.0),
        );
    }

    let mut rx = right_start;
    for (item, (bw, lw, w_item)) in right_items.into_iter().zip(right_widths.into_iter()) {
        let badge_rect = Rect::from_min_size(pos2(rx, cy - badge_h * 0.5), vec2(bw, badge_h));
        paint_prompt_badge(&clipped, badge_rect, item.glyph, item.shape, s);
        let label_x = badge_rect.right() + badge_label_gap;
        clipped.text(
            pos2(label_x, cy),
            Align2::LEFT_CENTER,
            item.label,
            label_font.clone(),
            palette::TEXT_IDLE,
        );
        let rect = Rect::from_min_max(
            pos2(rx, m.bar_rect.top()),
            pos2(rx + w_item, m.bar_rect.bottom()),
        )
        .intersect(m.bar_rect);
        hit_rects.push((item.hint_index, rect));
        rx = label_x + lw + item_gap;
    }

    hit_rects
}

/// Pure layout geometry for the top status header bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeaderMetrics {
    pub bar_rect: Rect,
    pub tab_strip_rect: Rect,
    pub tab_rects: [Rect; 6],
    pub search_pill_rect: Rect,
    pub bell_rect: Rect,
    pub wifi_rect: Rect,
    pub battery_rect: Rect,
    pub clock_rect: Rect,
    pub avatar_rect: Rect,
    pub height: f32,
}

/// Pure layout geometry for the left Steam Menu sidebar (`320px` base width).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SidebarMetrics {
    pub panel_rect: Rect,
    pub width: f32,
    pub item_height: f32,
    pub item_gap: f32,
    pub item_rects: [Rect; 8],
}

/// Pure layout geometry for the bottom button prompt footer bar (`48px` base height).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FooterMetrics {
    pub bar_rect: Rect,
    pub prompts_rect: Rect,
    pub height: f32,
}

/// Complete non-overlapping chrome layout for a given screen rectangle and scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChromeLayout {
    pub screen_rect: Rect,
    pub scale: f32,
    pub header: HeaderMetrics,
    pub sidebar: SidebarMetrics,
    pub footer: FooterMetrics,
    /// Main content viewport when the left sidebar is open.
    pub content_rect: Rect,
    /// Full-width content viewport when the left sidebar is closed.
    pub full_content_rect: Rect,
}

/// Compute pure, non-overlapping chrome geometry for `screen_rect` at `scale`.
///
/// Regions partition `screen_rect` cleanly:
/// - `header.bar_rect`: top band (`56 * scale` px, capped to 25% height)
/// - `footer.bar_rect`: bottom band (`48 * scale` px, capped to 25% height)
/// - `sidebar.panel_rect`: left band between header and footer (`320 * scale` px, capped to 45% width)
/// - `content_rect`: remaining right area between header and footer
pub fn compute_chrome_layout(screen_rect: Rect, scale: f32) -> ChromeLayout {
    let s = sanitize_scale(scale);
    let screen_rect = if screen_rect.min.x.is_finite()
        && screen_rect.min.y.is_finite()
        && screen_rect.max.x.is_finite()
        && screen_rect.max.y.is_finite()
    {
        screen_rect
    } else {
        Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))
    };

    let header_h = (HEADER_BASE_HEIGHT * s)
        .max(paint::MIN_HIT_TARGET_PX + 8.0 * s)
        .min(screen_rect.height() * 0.25);
    let footer_h = (FOOTER_BASE_HEIGHT * s)
        .max(paint::MIN_HIT_TARGET_PX)
        .min(screen_rect.height() * 0.25);
    let sidebar_w = (SIDEBAR_BASE_WIDTH * s).min(screen_rect.width() * 0.45);

    let header_bar = Rect::from_min_max(
        screen_rect.min,
        pos2(screen_rect.right(), screen_rect.top() + header_h),
    );
    let footer_bar = Rect::from_min_max(
        pos2(screen_rect.left(), screen_rect.bottom() - footer_h),
        screen_rect.max,
    );
    let sidebar_panel = Rect::from_min_max(
        pos2(screen_rect.left(), header_bar.bottom()),
        pos2(screen_rect.left() + sidebar_w, footer_bar.top()),
    );
    let content_rect = Rect::from_min_max(
        pos2(sidebar_panel.right(), header_bar.bottom()),
        pos2(screen_rect.right(), footer_bar.top()),
    );
    let full_content_rect = Rect::from_min_max(
        pos2(screen_rect.left(), header_bar.bottom()),
        pos2(screen_rect.right(), footer_bar.top()),
    );

    let header = compute_header_metrics(header_bar, s);
    let sidebar = compute_sidebar_metrics(sidebar_panel, s);
    let footer = compute_footer_metrics(footer_bar, s);

    ChromeLayout {
        screen_rect,
        scale: s,
        header,
        sidebar,
        footer,
        content_rect,
        full_content_rect,
    }
}

fn compute_header_metrics(bar_rect: Rect, s: f32) -> HeaderMetrics {
    let pad_x = (24.0 * s).min(bar_rect.width() * 0.05);
    let gap = (12.0 * s).min(bar_rect.width() * 0.02);
    let cy = bar_rect.center().y;
    let max_item_h = (bar_rect.height() - 8.0 * s).max(1.0);

    // Right status cluster laid out from right to left so items never clip.
    // All focusable/touchable header buttons enforce >= 44px height (clamped cleanly
    // to bar height only on degenerate viewports).
    let avatar_d = (36.0 * s).max(paint::MIN_HIT_TARGET_PX).min(max_item_h);
    let clock_w = 58.0 * s;
    let clock_h = (28.0 * s).min(max_item_h);
    let battery_w = 76.0 * s;
    let battery_h = (28.0 * s).min(max_item_h);
    let wifi_w = (24.0 * s).min(max_item_h);
    let bell_d = (36.0 * s).max(paint::MIN_HIT_TARGET_PX).min(max_item_h);
    let search_w = (144.0 * s).min((bar_rect.width() * 0.16).max(60.0 * s));
    let search_h = (36.0 * s).max(paint::MIN_HIT_TARGET_PX).min(max_item_h);

    let mut rx = bar_rect.right() - pad_x;

    let avatar_rect = Rect::from_min_size(pos2(rx - avatar_d, cy - avatar_d * 0.5), vec2(avatar_d, avatar_d));
    rx = avatar_rect.left() - gap;

    let clock_rect = Rect::from_min_size(pos2(rx - clock_w, cy - clock_h * 0.5), vec2(clock_w, clock_h));
    rx = clock_rect.left() - gap;

    let battery_rect = Rect::from_min_size(pos2(rx - battery_w, cy - battery_h * 0.5), vec2(battery_w, battery_h));
    rx = battery_rect.left() - gap;

    let wifi_rect = Rect::from_min_size(pos2(rx - wifi_w, cy - wifi_w * 0.5), vec2(wifi_w, wifi_w));
    rx = wifi_rect.left() - gap;

    let bell_rect = Rect::from_min_size(pos2(rx - bell_d, cy - bell_d * 0.5), vec2(bell_d, bell_d));
    rx = bell_rect.left() - gap;

    let search_pill_rect = Rect::from_min_size(pos2(rx - search_w, cy - search_h * 0.5), vec2(search_w, search_h));

    // Left 6-tab strip occupies the remaining horizontal space before search_pill_rect.
    let tab_left = bar_rect.left() + pad_x;
    let tab_right = (search_pill_rect.left() - gap * 1.5).max(tab_left);
    let tab_h = (36.0 * s).max(paint::MIN_HIT_TARGET_PX).min(max_item_h);
    let tab_strip_rect = Rect::from_min_max(
        pos2(tab_left, cy - tab_h * 0.5),
        pos2(tab_right, cy + tab_h * 0.5),
    );

    let tab_count = HeaderTab::ALL.len();
    let tab_gap = (8.0 * s).min((tab_strip_rect.width() * 0.02).max(2.0));
    let avail_w = (tab_strip_rect.width() - tab_gap * (tab_count as f32 - 1.0)).max(0.0);
    let each_w = (avail_w / tab_count as f32).min(112.0 * s);

    let mut tab_rects = [Rect::NOTHING; 6];
    let mut tx = tab_strip_rect.left();
    for slot in &mut tab_rects {
        *slot = Rect::from_min_size(pos2(tx, tab_strip_rect.top()), vec2(each_w, tab_h));
        tx += each_w + tab_gap;
    }

    HeaderMetrics {
        bar_rect,
        tab_strip_rect,
        tab_rects,
        search_pill_rect,
        bell_rect,
        wifi_rect,
        battery_rect,
        clock_rect,
        avatar_rect,
        height: bar_rect.height(),
    }
}

fn compute_sidebar_metrics(panel_rect: Rect, s: f32) -> SidebarMetrics {
    let pad_x = 16.0 * s;
    let pad_y = 20.0 * s;
    let count = SidebarSection::ALL.len() as f32;
    let avail_h = (panel_rect.height() - pad_y * 2.0).max(0.0);

    let raw_item_h = (48.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let raw_gap = 6.0 * s;
    let total_raw = raw_item_h * count + raw_gap * (count - 1.0);
    let fit = if total_raw > avail_h && total_raw > 0.0 {
        avail_h / total_raw
    } else {
        1.0
    };

    let item_height = raw_item_h * fit;
    let item_gap = raw_gap * fit;
    let item_w = (panel_rect.width() - pad_x * 2.0).max(0.0);

    let mut item_rects = [Rect::NOTHING; 8];
    let mut y = panel_rect.top() + pad_y;
    for slot in &mut item_rects {
        *slot = Rect::from_min_size(pos2(panel_rect.left() + pad_x, y), vec2(item_w, item_height));
        y += item_height + item_gap;
    }

    SidebarMetrics {
        panel_rect,
        width: panel_rect.width(),
        item_height,
        item_gap,
        item_rects,
    }
}

fn compute_footer_metrics(bar_rect: Rect, s: f32) -> FooterMetrics {
    let pad_x = (24.0 * s).min(bar_rect.width() * 0.05);
    let pad_y = (6.0 * s).min(bar_rect.height() * 0.2);
    let prompts_rect = Rect::from_min_max(
        pos2(bar_rect.left() + pad_x, bar_rect.top() + pad_y),
        pos2(bar_rect.right() - pad_x, bar_rect.bottom() - pad_y),
    );
    FooterMetrics {
        bar_rect,
        prompts_rect,
        height: bar_rect.height(),
    }
}

/// View model for painting the top status header bar.
#[derive(Clone, Debug)]
pub struct HeaderState<'a> {
    pub active_tab: HeaderTab,
    pub focused_tab: Option<HeaderTab>,
    pub use_zh_labels: bool,
    pub search_focused: bool,
    pub search_placeholder: &'a str,
    pub unread_notifications: usize,
    pub bell_focused: bool,
    /// Wi-Fi signal bars `0..=4` (`0` renders disconnected state).
    pub wifi_strength: u8,
    /// Battery charge percentage `0..=100`.
    pub battery_percent: u8,
    pub battery_charging: bool,
    /// Formatted live clock string (e.g. `"14:30"`).
    pub clock_text: &'a str,
    /// 1-2 character fallback initials drawn inside the circular user avatar.
    pub avatar_initials: &'a str,
    pub presence: UserPresence,
    pub avatar_focused: bool,
    /// When `true`, `paint_top_header` skips painting the fallback monogram avatar
    /// so the caller can paint a real texture avatar without monogram bleed-through.
    pub skip_avatar_paint: bool,
}

impl Default for HeaderState<'static> {
    fn default() -> Self {
        Self {
            active_tab: HeaderTab::Home,
            focused_tab: None,
            use_zh_labels: true,
            search_focused: false,
            search_placeholder: "搜索",
            unread_notifications: 0,
            bell_focused: false,
            wifi_strength: 4,
            battery_percent: 100,
            battery_charging: false,
            clock_text: "12:00",
            avatar_initials: "U",
            presence: UserPresence::Online,
            avatar_focused: false,
            skip_avatar_paint: false,
        }
    }
}

/// View model for painting the left Steam Menu sidebar.
#[derive(Clone, Copy, Debug)]
pub struct SidebarState {
    pub active: SidebarSection,
    pub focused: Option<SidebarSection>,
    pub hovered: Option<SidebarSection>,
}

impl Default for SidebarState {
    fn default() -> Self {
        Self {
            active: SidebarSection::Home,
            focused: Some(SidebarSection::Home),
            hovered: None,
        }
    }
}

/// Paint the translucent SteamOS top status header bar at its default 90% background opacity.
pub fn paint_top_header(p: &Painter, m: &HeaderMetrics, state: &HeaderState<'_>, scale: f32) {
    paint_top_header_with_opacity(p, m, state, scale, HEADER_DEFAULT_BG_OPACITY);
}

/// Paint the SteamOS top status header bar with a dynamic scroll-faded background opacity
/// (`0.0..=1.0`, `NaN`-safe fallback to `0.90`).
///
/// At `0.0` (e.g. scroll top on Home & Game Detail hero views), the header bar background
/// and bottom hairline are omitted cleanly so hero artwork remains unobstructed.
pub fn paint_top_header_with_opacity(
    p: &Painter,
    m: &HeaderMetrics,
    state: &HeaderState<'_>,
    scale: f32,
    header_bg_opacity: f32,
) {
    if !rect_is_valid(m.bar_rect) {
        return;
    }
    let s = sanitize_scale(scale);
    let bg_opacity = sanitize_header_bg_opacity(header_bg_opacity);
    if bg_opacity > 0.001 {
        let alpha = (bg_opacity * 255.0).round().clamp(0.0, 255.0) as u8;
        let base = super::steam_sp_tokens::SpPalette::GREYNEUTRAL_2;
        let bg = Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), alpha);
        p.rect_filled(m.bar_rect, CornerRadius::ZERO, bg);
        p.hline(
            m.bar_rect.x_range(),
            m.bar_rect.bottom() - 0.5,
            Stroke::new(1.0, palette::HAIRLINE.gamma_multiply(bg_opacity)),
        );
    }

    // 1. Tab strip: Home / Library / Store / Media / Downloads / Friends.
    let tab_font = w::font_semibold(15.0 * s);
    for (tab, rect) in HeaderTab::ALL.iter().zip(m.tab_rects.iter()) {
        if !rect.is_positive() {
            continue;
        }
        let selected = *tab == state.active_tab;
        let focused = state.focused_tab == Some(*tab);
        let pill_r = paint::radius(rect.height() * 0.5);
        if focused {
            p.rect_filled(*rect, pill_r, palette::SIDEBAR_FOCUS_BG);
        } else if selected {
            p.rect_filled(*rect, pill_r, palette::PILL_BG_ACTIVE);
            let underline = Rect::from_center_size(
                pos2(rect.center().x, m.bar_rect.bottom() - 2.0 * s),
                vec2((rect.width() * 0.45).max(16.0 * s), 3.0 * s),
            );
            p.rect_filled(underline, paint::radius(1.5 * s), palette::ACCENT_BLUE);
        }
        let fg = if focused {
            palette::SIDEBAR_FOCUS_FG
        } else if selected {
            palette::TEXT_PRIMARY
        } else {
            palette::TEXT_DIM
        };
        let label = tab.localized_label();
        paint::line(p, rect.center(), Align2::CENTER_CENTER, label, tab_font.clone(), fg, rect.width() - 12.0 * s);
    }

    // 2. Search trigger pill.
    if m.search_pill_rect.is_positive() {
        let r = m.search_pill_rect;
        let pill_r = paint::radius(r.height() * 0.5);
        let (bg, fg) = if state.search_focused {
            (palette::SIDEBAR_FOCUS_BG, palette::SIDEBAR_FOCUS_FG)
        } else {
            (palette::PILL_BG, palette::TEXT_DIM)
        };
        p.rect_filled(r, pill_r, bg);
        if !state.search_focused {
            p.rect_stroke(r, pill_r, Stroke::new(1.0, palette::HAIRLINE), StrokeKind::Inside);
        }
        let icon_pos = pos2(r.left() + 14.0 * s, r.center().y);
        p.text(icon_pos, Align2::LEFT_CENTER, icons::SEARCH, w::font(15.0 * s), fg);
        paint::line(
            p,
            pos2(r.left() + 34.0 * s, r.center().y),
            Align2::LEFT_CENTER,
            state.search_placeholder,
            w::font_medium(14.0 * s),
            fg,
            (r.width() - 44.0 * s).max(1.0),
        );
    }

    // 3. Notification bell badge.
    if m.bell_rect.is_positive() {
        let r = m.bell_rect;
        let radius = r.height() * 0.5;
        let (bg, fg) = if state.bell_focused {
            (palette::SIDEBAR_FOCUS_BG, palette::SIDEBAR_FOCUS_FG)
        } else if state.unread_notifications > 0 {
            (palette::ACCENT_BLUE.gamma_multiply(0.28), palette::TEXT_PRIMARY)
        } else {
            (palette::PILL_BG, palette::TEXT_IDLE)
        };
        p.circle_filled(r.center(), radius, bg);
        p.text(r.center(), Align2::CENTER_CENTER, icons::BELL, w::font(16.0 * s), fg);
        if state.unread_notifications > 0 {
            let count_text = if state.unread_notifications > 99 {
                "99+".to_string()
            } else {
                state.unread_notifications.to_string()
            };
            let badge_h = 16.0 * s;
            let badge_font = w::font_bold(10.0 * s);
            let badge_w = (paint::text_width(p, &count_text, badge_font.clone()) + 8.0 * s).max(badge_h);
            let badge_r = Rect::from_center_size(
                pos2(r.right() - 2.0 * s, r.top() + 3.0 * s),
                vec2(badge_w, badge_h),
            );
            p.rect_filled(badge_r, paint::radius(badge_h * 0.5), palette::ACCENT_BLUE);
            p.text(badge_r.center(), Align2::CENTER_CENTER, count_text, badge_font, Color32::WHITE);
        }
    }

    // 4. Wi-Fi signal icon.
    if m.wifi_rect.is_positive() {
        paint_wifi_icon(p, m.wifi_rect, state.wifi_strength, s);
    }

    // 5. Battery percentage + charging bolt.
    if m.battery_rect.is_positive() {
        paint_battery_indicator(p, m.battery_rect, state.battery_percent, state.battery_charging, s);
    }

    // 6. Live clock.
    if m.clock_rect.is_positive() {
        paint::line(
            p,
            m.clock_rect.center(),
            Align2::CENTER_CENTER,
            state.clock_text,
            w::font_semibold(15.0 * s),
            palette::TEXT_PRIMARY,
            m.clock_rect.width(),
        );
    }

    // 7. Circular user avatar with online/in-game status ring.
    if !state.skip_avatar_paint && m.avatar_rect.is_positive() {
        paint_user_avatar(p, m.avatar_rect, state.avatar_initials, state.presence, state.avatar_focused, s);
    }
}

/// Paint a crisp vector Wi-Fi signal icon (`strength` in `0..=4`).
pub fn paint_wifi_icon(p: &Painter, rect: Rect, strength: u8, scale: f32) {
    if !rect_is_valid(rect) {
        return;
    }
    let s = sanitize_scale(scale);
    let bars = 4usize;
    let gap = 2.0 * s;
    let bar_w = ((rect.width() - gap * (bars as f32 - 1.0)) / bars as f32).max(2.0);
    let bottom = rect.bottom() - 3.0 * s;
    let max_h = (rect.height() - 6.0 * s).max(4.0);

    for i in 0..bars {
        let frac = (i as f32 + 1.0) / bars as f32;
        let h = max_h * (0.3 + 0.7 * frac);
        let x = rect.left() + i as f32 * (bar_w + gap);
        let r = Rect::from_min_max(pos2(x, bottom - h), pos2(x + bar_w, bottom));
        let active = (i as u8) < strength.min(4);
        let color = if active {
            palette::TEXT_PRIMARY
        } else {
            palette::TEXT_DIM.gamma_multiply(0.35)
        };
        p.rect_filled(r, paint::radius(1.0 * s), color);
    }

    if strength == 0 {
        p.line_segment(
            [pos2(rect.left() + 2.0 * s, rect.bottom() - 2.0 * s), pos2(rect.right() - 2.0 * s, rect.top() + 2.0 * s)],
            Stroke::new(1.5 * s, palette::BATTERY_LOW),
        );
    }
}

/// Paint battery icon with charge fill, optional charging bolt, and percentage text.
pub fn paint_battery_indicator(p: &Painter, rect: Rect, percent: u8, charging: bool, scale: f32) {
    if !rect_is_valid(rect) {
        return;
    }
    let s = sanitize_scale(scale);
    let pct = percent.min(100);
    let fill_color = if charging {
        palette::BATTERY_CHARGING
    } else if pct <= 15 {
        palette::BATTERY_LOW
    } else {
        palette::BATTERY_OK
    };

    let cy = rect.center().y;
    let body_w = 24.0 * s;
    let body_h = 13.0 * s;
    let cap_w = 2.5 * s;
    let cap_h = 5.5 * s;
    let body = Rect::from_min_size(pos2(rect.left(), cy - body_h * 0.5), vec2(body_w, body_h));
    let cap = Rect::from_min_size(pos2(body.right() + 1.0 * s, cy - cap_h * 0.5), vec2(cap_w, cap_h));

    p.rect_stroke(body, paint::radius(2.5 * s), Stroke::new(1.4 * s, palette::TEXT_IDLE), StrokeKind::Inside);
    p.rect_filled(cap, paint::radius(1.0 * s), palette::TEXT_IDLE);

    let inner = body.shrink(2.2 * s);
    if inner.is_positive() && pct > 0 {
        let level_w = (inner.width() * (pct as f32 / 100.0)).max(1.5 * s);
        let level = Rect::from_min_size(inner.min, vec2(level_w, inner.height()));
        p.rect_filled(level, paint::radius(1.0 * s), fill_color);
    }

    let mut text_x = cap.right() + 5.0 * s;
    if charging {
        let bolt_x = text_x;
        p.text(
            pos2(bolt_x, cy),
            Align2::LEFT_CENTER,
            icons::LIGHTNING,
            w::font(13.0 * s),
            palette::BATTERY_CHARGING,
        );
        text_x += 12.0 * s;
    }

    let label = format!("{pct}%");
    paint::line(
        p,
        pos2(text_x, cy),
        Align2::LEFT_CENTER,
        &label,
        w::font_semibold(13.0 * s),
        palette::TEXT_PRIMARY,
        (rect.right() - text_x).max(1.0),
    );
}

/// Paint a circular user avatar with an online/in-game/away/offline status ring.
pub fn paint_user_avatar(
    p: &Painter,
    rect: Rect,
    initials: &str,
    presence: UserPresence,
    focused: bool,
    scale: f32,
) {
    if !rect_is_valid(rect) {
        return;
    }
    let s = sanitize_scale(scale);
    let radius = rect.width().min(rect.height()) * 0.5;
    let center = rect.center();

    p.circle_filled(center, radius, palette::PILL_BG_ACTIVE);
    let ring_w = if focused { 2.6 * s } else { 2.0 * s };
    let ring_color = if focused {
        palette::SIDEBAR_FOCUS_BG
    } else {
        presence.ring_color()
    };
    p.circle_stroke(center, (radius - ring_w * 0.5).max(0.0), Stroke::new(ring_w, ring_color));

    if !initials.is_empty() {
        p.text(
            center,
            Align2::CENTER_CENTER,
            initials,
            w::font_bold(13.0 * s),
            palette::TEXT_PRIMARY,
        );
    } else {
        p.text(
            center,
            Align2::CENTER_CENTER,
            icons::USER,
            w::font(15.0 * s),
            palette::TEXT_PRIMARY,
        );
    }

    // Small presence dot at bottom-right of the avatar ring.
    let dot_r = 4.0 * s;
    let dot_pos = pos2(center.x + radius * 0.68, center.y + radius * 0.68);
    p.circle_filled(dot_pos, dot_r + 1.2 * s, palette::HEADER_BG);
    p.circle_filled(dot_pos, dot_r, presence.ring_color());
}

/// Paint only the circular status ring and presence dot on top of a real avatar image.
pub fn paint_avatar_ring_overlay(
    p: &Painter,
    rect: Rect,
    presence: UserPresence,
    focused: bool,
    scale: f32,
) {
    if !rect_is_valid(rect) {
        return;
    }
    let s = sanitize_scale(scale);
    let radius = rect.width().min(rect.height()) * 0.5;
    let center = rect.center();
    let ring_w = if focused { 2.6 * s } else { 2.0 * s };
    let ring_color = if focused {
        palette::SIDEBAR_FOCUS_BG
    } else {
        presence.ring_color()
    };
    p.circle_stroke(center, (radius - ring_w * 0.5).max(0.0), Stroke::new(ring_w, ring_color));
    let dot_r = 4.0 * s;
    let dot_pos = pos2(center.x + radius * 0.68, center.y + radius * 0.68);
    p.circle_filled(dot_pos, dot_r + 1.2 * s, palette::HEADER_BG);
    p.circle_filled(dot_pos, dot_r, presence.ring_color());
}

/// Paint a crisp vector Bluetooth rune icon for the top header status cluster.
pub fn paint_bluetooth_icon(p: &Painter, rect: Rect, active: bool, scale: f32) {
    if !rect_is_valid(rect) {
        return;
    }
    let s = sanitize_scale(scale);
    let color = if active { palette::ACCENT_BLUE } else { palette::TEXT_DIM };
    let stroke = Stroke::new((1.5 * s).clamp(1.0, 2.5), color);
    let cx = rect.center().x;
    let top = rect.top() + 3.0 * s;
    let bot = rect.bottom() - 3.0 * s;
    let cy = rect.center().y;
    let dx = (rect.width() * 0.30).max(3.0 * s);
    let dy = ((bot - top) * 0.25).max(3.0 * s);
    let pts = [
        pos2(cx - dx * 0.85, cy - dy),
        pos2(cx + dx, cy + dy),
        pos2(cx, bot),
        pos2(cx, top),
        pos2(cx + dx, cy - dy),
        pos2(cx - dx * 0.85, cy + dy),
    ];
    for pair in pts.windows(2) {
        p.line_segment([pair[0], pair[1]], stroke);
    }
}

/// Paint an active download progress pill inside the Steam top header bar.
pub fn paint_download_pill(
    p: &Painter,
    rect: Rect,
    label: &str,
    progress: f32,
    focused: bool,
    scale: f32,
) {
    if !rect_is_valid(rect) {
        return;
    }
    let s = sanitize_scale(scale);
    let r = paint::radius(4.0 * s);
    let (bg, fg) = if focused {
        (palette::SIDEBAR_FOCUS_BG, palette::SIDEBAR_FOCUS_FG)
    } else {
        (palette::PILL_BG, palette::TEXT_PRIMARY)
    };
    p.rect_filled(rect, r, bg);
    let frac = if progress.is_finite() { progress.clamp(0.0, 1.0) } else { 0.0 };
    if !focused && frac > 0.005 {
        let fill_rect = Rect::from_min_size(rect.min, vec2(rect.width() * frac, rect.height()));
        p.with_clip_rect(fill_rect).rect_filled(rect, r, palette::ACCENT_BLUE.gamma_multiply(0.45));
    }
    if !focused {
        p.rect_stroke(
            rect,
            r,
            Stroke::new(1.0, palette::ACCENT_BLUE.gamma_multiply(0.75)),
            StrokeKind::Inside,
        );
    }
    let icon_pos = pos2(rect.left() + 10.0 * s, rect.center().y);
    p.text(
        icon_pos,
        Align2::LEFT_CENTER,
        icons::DOWNLOAD,
        w::font(13.0 * s),
        if focused { fg } else { palette::ACCENT_BLUE },
    );
    paint::line(
        p,
        pos2(rect.left() + 26.0 * s, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        w::font_semibold(12.5 * s),
        fg,
        (rect.width() - 34.0 * s).max(1.0),
    );
}

/// Paint the left Steam Menu sidebar (`320px` base width) with white-inverted focus pill.
pub fn paint_sidebar(p: &Painter, m: &SidebarMetrics, state: &SidebarState, scale: f32) {
    if !rect_is_valid(m.panel_rect) {
        return;
    }
    let s = sanitize_scale(scale);
    p.rect_filled(m.panel_rect, CornerRadius::ZERO, palette::SIDEBAR_BG);
    p.vline(
        m.panel_rect.right() - 0.5,
        m.panel_rect.y_range(),
        Stroke::new(1.0, palette::HAIRLINE),
    );

    let icon_font = w::font(19.0 * s);
    let label_font = w::font_semibold(17.0 * s);

    for (section, rect) in SidebarSection::ALL.iter().zip(m.item_rects.iter()) {
        if !rect.is_positive() {
            continue;
        }
        let is_focused = state.focused == Some(*section);
        let is_hovered = !is_focused && state.hovered == Some(*section);
        let is_active = *section == state.active;

        let pill_r = paint::radius(8.0 * s);
        let (bg, fg) = if is_focused {
            (Some(palette::SIDEBAR_FOCUS_BG), palette::SIDEBAR_FOCUS_FG)
        } else if is_hovered {
            (Some(palette::SIDEBAR_HOVER_BG), palette::TEXT_PRIMARY)
        } else if is_active {
            (Some(palette::SIDEBAR_HOVER_BG.gamma_multiply(0.6)), palette::TEXT_PRIMARY)
        } else {
            (None, palette::TEXT_IDLE)
        };

        if let Some(fill) = bg {
            p.rect_filled(*rect, pill_r, fill);
        }

        // Subtle left accent bar on active section when not focused.
        if is_active && !is_focused {
            let accent_bar = Rect::from_min_size(
                pos2(rect.left() + 3.0 * s, rect.top() + rect.height() * 0.22),
                vec2(3.0 * s, rect.height() * 0.56),
            );
            p.rect_filled(accent_bar, paint::radius(1.5 * s), palette::ACCENT_BLUE);
        }

        let icon_pos = pos2(rect.left() + 18.0 * s, rect.center().y);
        p.text(icon_pos, Align2::LEFT_CENTER, section.icon(), icon_font.clone(), fg);
        paint::line(
            p,
            pos2(rect.left() + 48.0 * s, rect.center().y),
            Align2::LEFT_CENTER,
            section.label(),
            label_font.clone(),
            fg,
            (rect.width() - 60.0 * s).max(1.0),
        );
    }
}

/// Paint the bottom button prompt footer bar (`40–44px` visual `.BasicFooter`
/// inside the `>= 44px` touch hit band, translucent `rgba(0,0,0,0.55)`).
pub fn paint_footer_bar(
    p: &Painter,
    m: &FooterMetrics,
    prompts: &[FooterPromptItem],
    scale: f32,
) {
    paint_footer_bar_styled(p, m, prompts, scale, false, false);
}

/// Paint the bottom `.BasicFooter` prompt bar with explicit QAM / high-contrast
/// backdrop selection (`rgba(0,0,0,0.55)` translucent vs `#000000` in QAM / high-contrast).
pub fn paint_footer_bar_styled(
    p: &Painter,
    m: &FooterMetrics,
    prompts: &[FooterPromptItem],
    scale: f32,
    in_qam: bool,
    high_contrast: bool,
) {
    if !rect_is_valid(m.bar_rect) {
        return;
    }
    let s = sanitize_scale(scale);
    let visual_rect = paint_footer_backdrop(p, m.bar_rect, s, in_qam, high_contrast);

    if prompts.is_empty() || !rect_is_valid(m.prompts_rect) {
        return;
    }

    let badge_h = (26.0 * s).min(visual_rect.height());
    let badge_font = w::font_bold(13.0 * s);
    let label_font = w::font_medium(14.0 * s);
    let badge_label_gap = 8.0 * s;
    let item_gap = 20.0 * s;

    // Lay out prompts left-to-right, right-aligned inside `prompts_rect`.
    let mut item_widths = Vec::with_capacity(prompts.len());
    let mut total_w = 0.0f32;
    for (idx, item) in prompts.iter().enumerate() {
        let bw = match item.shape {
            GlyphShape::Circle => badge_h,
            GlyphShape::Pill => (paint::text_width(p, item.glyph, badge_font.clone()) + 14.0 * s).max(badge_h),
        };
        let lw = paint::text_width(p, item.label, label_font.clone());
        let w_item = bw + badge_label_gap + lw;
        item_widths.push((bw, lw, w_item));
        total_w += w_item;
        if idx + 1 < prompts.len() {
            total_w += item_gap;
        }
    }

    let cy = visual_rect.center().y;
    let mut x = (m.prompts_rect.right() - total_w).max(m.prompts_rect.left());
    let clipped = p.with_clip_rect(m.prompts_rect);

    for (item, (bw, lw, _)) in prompts.iter().zip(item_widths.into_iter()) {
        let badge_rect = Rect::from_min_size(pos2(x, cy - badge_h * 0.5), vec2(bw, badge_h));
        paint_prompt_badge(&clipped, badge_rect, item.glyph, item.shape, s);
        let label_x = badge_rect.right() + badge_label_gap;
        clipped.text(
            pos2(label_x, cy),
            Align2::LEFT_CENTER,
            item.label,
            label_font.clone(),
            palette::TEXT_IDLE,
        );
        x = label_x + lw + item_gap;
    }
}

/// Compute interactive hit rectangles for each rendered footer prompt item.
pub fn footer_prompt_rects(
    p: &Painter,
    m: &FooterMetrics,
    prompts: &[FooterPromptItem],
    scale: f32,
) -> Vec<(FooterAction, Rect)> {
    let s = sanitize_scale(scale);
    if prompts.is_empty() || !rect_is_valid(m.prompts_rect) {
        return Vec::new();
    }

    let badge_h = (26.0 * s).min(m.prompts_rect.height());
    let badge_font = w::font_bold(13.0 * s);
    let label_font = w::font_medium(14.0 * s);
    let badge_label_gap = 8.0 * s;
    let item_gap = 20.0 * s;

    let mut item_widths = Vec::with_capacity(prompts.len());
    let mut total_w = 0.0f32;
    for (idx, item) in prompts.iter().enumerate() {
        let bw = match item.shape {
            GlyphShape::Circle => badge_h,
            GlyphShape::Pill => (paint::text_width(p, item.glyph, badge_font.clone()) + 14.0 * s).max(badge_h),
        };
        let lw = paint::text_width(p, item.label, label_font.clone());
        let w_item = bw + badge_label_gap + lw;
        item_widths.push(w_item);
        total_w += w_item;
        if idx + 1 < prompts.len() {
            total_w += item_gap;
        }
    }

    let cy = m.prompts_rect.center().y;
    let mut x = (m.prompts_rect.right() - total_w).max(m.prompts_rect.left());
    let mut rects = Vec::with_capacity(prompts.len());
    for (item, w_item) in prompts.iter().zip(item_widths.into_iter()) {
        let rect = Rect::from_min_size(pos2(x, cy - badge_h * 0.5), vec2(w_item, badge_h))
            .intersect(m.prompts_rect);
        rects.push((item.action, rect));
        x += w_item + item_gap;
    }
    rects
}

/// Paint a single circular or pill button glyph badge.
pub fn paint_prompt_badge(p: &Painter, rect: Rect, glyph: &str, shape: GlyphShape, scale: f32) {
    if !rect_is_valid(rect) {
        return;
    }
    let s = sanitize_scale(scale);
    let stroke = Stroke::new(1.0 * s, Color32::from_white_alpha(120));
    match shape {
        GlyphShape::Circle => {
            let r = rect.width().min(rect.height()) * 0.5;
            p.circle_filled(rect.center(), r, palette::PILL_BG);
            p.circle_stroke(rect.center(), (r - stroke.width * 0.5).max(0.0), stroke);
        }
        GlyphShape::Pill => {
            let cr = paint::radius(rect.height() * 0.5);
            p.rect_filled(rect, cr, palette::PILL_BG);
            p.rect_stroke(rect, cr, stroke, StrokeKind::Inside);
        }
    }
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        glyph,
        w::font_bold(13.0 * s),
        palette::TEXT_PRIMARY,
    );
}

/// Convenience helper painting header, optional left sidebar, and footer in one call.
pub fn paint_chrome(
    p: &Painter,
    layout: &ChromeLayout,
    header: &HeaderState<'_>,
    sidebar: Option<&SidebarState>,
    prompts: &[FooterPromptItem],
) {
    paint_top_header(p, &layout.header, header, layout.scale);
    if let Some(sb) = sidebar {
        paint_sidebar(p, &layout.sidebar, sb, layout.scale);
    }
    paint_footer_bar(p, &layout.footer, prompts, layout.scale);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overlap_area(a: Rect, b: Rect) -> f32 {
        let inter = a.intersect(b);
        if inter.is_positive() {
            inter.width() * inter.height()
        } else {
            0.0
        }
    }

    fn assert_non_overlapping(rects: &[(&str, Rect)]) {
        for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                let (na, ra) = rects[i];
                let (nb, rb) = rects[j];
                let area = overlap_area(ra, rb);
                assert!(
                    area <= 1e-4,
                    "expected `{na}` ({ra:?}) and `{nb}` ({rb:?}) not to overlap, got area {area}"
                );
            }
        }
    }

    #[test]
    fn layout_math_at_1280x800_scale_100() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let layout = compute_chrome_layout(screen, 1.0);

        assert!((layout.scale - 1.0).abs() < 1e-5);
        assert!((layout.header.height - 56.0).abs() < 1e-4);
        assert!((layout.sidebar.width - 320.0).abs() < 1e-4);
        assert!((layout.footer.height - 48.0).abs() < 1e-4);

        assert_eq!(layout.header.bar_rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 56.0)));
        assert_eq!(layout.footer.bar_rect, Rect::from_min_max(pos2(0.0, 752.0), pos2(1280.0, 800.0)));
        assert_eq!(layout.sidebar.panel_rect, Rect::from_min_max(pos2(0.0, 56.0), pos2(320.0, 752.0)));
        assert_eq!(layout.content_rect, Rect::from_min_max(pos2(320.0, 56.0), pos2(1280.0, 752.0)));
        assert_eq!(layout.full_content_rect, Rect::from_min_max(pos2(0.0, 56.0), pos2(1280.0, 752.0)));
    }

    #[test]
    fn layout_math_at_1920x1080_scale_150() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let layout = compute_chrome_layout(screen, 1.5);

        assert!((layout.scale - 1.5).abs() < 1e-5);
        assert!((layout.header.height - 84.0).abs() < 1e-4);
        assert!((layout.sidebar.width - 480.0).abs() < 1e-4);
        assert!((layout.footer.height - 72.0).abs() < 1e-4);

        assert_eq!(layout.header.bar_rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1920.0, 84.0)));
        assert_eq!(layout.footer.bar_rect, Rect::from_min_max(pos2(0.0, 1008.0), pos2(1920.0, 1080.0)));
        assert_eq!(layout.sidebar.panel_rect, Rect::from_min_max(pos2(0.0, 84.0), pos2(480.0, 1008.0)));
        assert_eq!(layout.content_rect, Rect::from_min_max(pos2(480.0, 84.0), pos2(1920.0, 1008.0)));
    }

    #[test]
    fn chrome_bounds_never_overlap_at_handheld_and_deck_resolutions() {
        let cases = [
            (Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0)), 1.0_f32),
            (Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0)), 1.5_f32),
            (Rect::from_min_size(pos2(40.0, 20.0), vec2(1920.0, 1080.0)), 1.5_f32),
        ];

        for (screen, scale) in cases {
            let layout = compute_chrome_layout(screen, scale);

            // Top-level chrome bands + content area are disjoint and cover screen.
            assert_non_overlapping(&[
                ("header", layout.header.bar_rect),
                ("sidebar", layout.sidebar.panel_rect),
                ("content", layout.content_rect),
                ("footer", layout.footer.bar_rect),
            ]);
            assert!(screen.contains_rect(layout.header.bar_rect));
            assert!(screen.contains_rect(layout.sidebar.panel_rect));
            assert!(screen.contains_rect(layout.content_rect));
            assert!(screen.contains_rect(layout.footer.bar_rect));

            // Header sub-elements are inside header bar and strictly non-overlapping.
            let h = &layout.header;
            let header_parts = [
                ("tab_strip", h.tab_strip_rect),
                ("search_pill", h.search_pill_rect),
                ("bell", h.bell_rect),
                ("wifi", h.wifi_rect),
                ("battery", h.battery_rect),
                ("clock", h.clock_rect),
                ("avatar", h.avatar_rect),
            ];
            assert_non_overlapping(&header_parts);
            for (name, r) in &header_parts {
                assert!(r.is_positive(), "header element `{name}` must be positive");
                assert!(
                    h.bar_rect.contains_rect(*r),
                    "header element `{name}` ({r:?}) must stay inside header bar ({:?})",
                    h.bar_rect
                );
            }

            // Header tabs are ordered left-to-right and non-overlapping.
            for i in 0..h.tab_rects.len() {
                assert!(h.tab_rects[i].is_positive());
                assert!(h.tab_strip_rect.contains_rect(h.tab_rects[i]));
                if i + 1 < h.tab_rects.len() {
                    assert!(h.tab_rects[i].right() < h.tab_rects[i + 1].left());
                }
            }

            // Sidebar items are inside panel, ordered top-to-bottom, and non-overlapping.
            let sb = &layout.sidebar;
            for i in 0..sb.item_rects.len() {
                assert!(sb.item_rects[i].is_positive());
                assert!(sb.panel_rect.contains_rect(sb.item_rects[i]));
                if i + 1 < sb.item_rects.len() {
                    assert!(sb.item_rects[i].bottom() < sb.item_rects[i + 1].top());
                }
            }

            // Footer prompts rect is inside footer bar.
            assert!(layout.footer.prompts_rect.is_positive());
            assert!(layout.footer.bar_rect.contains_rect(layout.footer.prompts_rect));
        }
    }

    #[test]
    fn sidebar_section_ordering_matches_steam_game_mode() {
        let labels: Vec<&str> = SidebarSection::ALL.iter().map(|s| s.label()).collect();
        assert_eq!(
            labels,
            vec!["主页", "库", "商店", "好友与聊天", "媒体", "下载", "设置", "电源"]
        );
    }

    #[test]
    fn sidebar_focus_and_hover_palette_tokens_match_spec() {
        assert_eq!(palette::BG_DEEPEST, Color32::from_rgb(0x06, 0x0A, 0x0E));
        assert_eq!(palette::SIDEBAR_BG, Color32::from_rgb(0x0E, 0x14, 0x1B));
        assert_eq!(palette::SIDEBAR_FOCUS_BG, Color32::from_rgb(0xFF, 0xFF, 0xFF));
        assert_eq!(palette::SIDEBAR_FOCUS_FG, Color32::from_rgb(0x0E, 0x14, 0x1B));
        assert_eq!(palette::SIDEBAR_HOVER_BG, Color32::from_rgb(0x2D, 0x32, 0x3D));
        assert_eq!(palette::PILL_BG, Color32::from_rgb(0x23, 0x26, 0x2E));
        assert_eq!(palette::HAIRLINE, Color32::from_rgb(0x3D, 0x44, 0x50));
        assert_eq!(palette::TEXT_IDLE, Color32::from_rgb(0xB8, 0xBC, 0xBF));
        assert_eq!(palette::TEXT_DIM, Color32::from_rgb(0x8B, 0x92, 0x9A));
        assert_eq!(palette::ACCENT_BLUE, Color32::from_rgb(0x1A, 0x9F, 0xFF));
        assert_eq!(palette::PLAY_GREEN, Color32::from_rgb(0x59, 0xBF, 0x40));
    }

    #[test]
    fn footer_prompts_respect_swap_ab_dynamically() {
        let normal = default_footer_prompts(false);
        let normal_pairs: Vec<(&str, &str)> = normal.iter().map(|p| (p.glyph, p.label)).collect();
        assert_eq!(
            normal_pairs,
            vec![
                ("A", "选择"),
                ("B", "返回"),
                ("X", "搜索"),
                ("Y", "筛选"),
                ("≡", "菜单"),
                ("···", "快捷菜单"),
            ]
        );
        assert_eq!(normal[0].action, FooterAction::Select);
        assert_eq!(normal[1].action, FooterAction::Back);
        assert_eq!(normal[0].shape, GlyphShape::Circle);
        assert_eq!(normal[4].shape, GlyphShape::Pill);
        assert_eq!(normal[5].shape, GlyphShape::Pill);

        let swapped = default_footer_prompts(true);
        let swapped_pairs: Vec<(&str, &str)> = swapped.iter().map(|p| (p.glyph, p.label)).collect();
        assert_eq!(
            swapped_pairs,
            vec![
                ("B", "选择"),
                ("A", "返回"),
                ("X", "搜索"),
                ("Y", "筛选"),
                ("≡", "菜单"),
                ("···", "快捷菜单"),
            ]
        );
        assert_eq!(swapped[0].action, FooterAction::Select);
        assert_eq!(swapped[1].action, FooterAction::Back);
    }

    #[test]
    fn contextual_footer_splits_left_and_right_and_respects_pad_mode() {
        let kb = i18n_footer_prompts(false, false);
        assert_eq!(kb[0].glyph, "Enter");
        assert_eq!(kb[1].glyph, "Esc");
        assert_eq!(kb[4].glyph, "M");
        assert_eq!(kb[5].glyph, "F2");

        let pad = i18n_footer_prompts(true, true);
        assert_eq!(pad[0].glyph, "B");
        assert_eq!(pad[1].glyph, "A");

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let layout = compute_chrome_layout(screen, 1.0);
        let prompts = [
            ContextualPrompt { glyph: "≡", label: "Menu", shape: GlyphShape::Pill, align_left: true, hint_index: 0 },
            ContextualPrompt { glyph: "A", label: "Select", shape: GlyphShape::Circle, align_left: false, hint_index: 1 },
            ContextualPrompt { glyph: "B", label: "Back", shape: GlyphShape::Circle, align_left: false, hint_index: 2 },
        ];
        let mut rects = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            rects = paint_contextual_footer_bar(ui.painter(), &layout.footer, &prompts, "LB / RB  Switch tabs", 1.0);
        });
        out.textures_delta.clear();
        assert_eq!(rects.len(), 3);
        let menu_rect = rects.iter().find(|(idx, _)| *idx == 0).unwrap().1;
        let select_rect = rects.iter().find(|(idx, _)| *idx == 1).unwrap().1;
        assert!(menu_rect.center().x < layout.footer.bar_rect.center().x, "Menu prompt should sit on the left");
        assert!(select_rect.center().x > layout.footer.bar_rect.center().x, "Select prompt should sit on the right");
    }

    #[test]
    fn header_skip_avatar_paint_omits_fallback_monogram_behind_loaded_avatar() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let layout = compute_chrome_layout(screen, 1.0);

        let fallback_state = HeaderState {
            avatar_initials: "K",
            skip_avatar_paint: false,
            ..Default::default()
        };
        let out_with = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_top_header(ui.painter(), &layout.header, &fallback_state, 1.0);
        });
        let has_monogram_with = out_with.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Text(t) => t.galley.job.text == "K",
            _ => false,
        });
        assert!(has_monogram_with, "fallback avatar should paint monogram when skip_avatar_paint is false");

        let loaded_state = HeaderState {
            avatar_initials: "K",
            skip_avatar_paint: true,
            ..Default::default()
        };
        let out_without = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_top_header(ui.painter(), &layout.header, &loaded_state, 1.0);
        });
        let has_monogram_without = out_without.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Text(t) => t.galley.job.text == "K",
            _ => false,
        });
        assert!(!has_monogram_without, "skip_avatar_paint must suppress monogram behind real avatar image");
    }

    #[test]
    fn header_and_sidebar_hit_targets_meet_44px_across_scales() {
        let cases = [
            (Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0)), 0.67_f32),
            (Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0)), 1.0_f32),
            (Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0)), 1.5_f32),
            (Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0)), f32::NAN),
            (Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0)), 0.0_f32),
            (Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0)), -1.0_f32),
        ];

        for (screen, scale) in cases {
            let layout = compute_chrome_layout(screen, scale);
            assert!(layout.scale.is_finite() && layout.scale >= 0.5);

            let h = &layout.header;
            for (idx, rect) in h.tab_rects.iter().enumerate() {
                assert!(
                    rect.height() >= paint::MIN_HIT_TARGET_PX - 1e-3,
                    "scale={scale:?}: header tab[{idx}] height {:.2} < 44px",
                    rect.height()
                );
            }
            assert!(
                h.search_pill_rect.height() >= paint::MIN_HIT_TARGET_PX - 1e-3,
                "scale={scale:?}: search pill height {:.2} < 44px",
                h.search_pill_rect.height()
            );
            assert!(
                h.bell_rect.height() >= paint::MIN_HIT_TARGET_PX - 1e-3
                    && h.bell_rect.width() >= paint::MIN_HIT_TARGET_PX - 1e-3,
                "scale={scale:?}: bell button {:?} < 44px",
                h.bell_rect.size()
            );
            assert!(
                h.avatar_rect.height() >= paint::MIN_HIT_TARGET_PX - 1e-3
                    && h.avatar_rect.width() >= paint::MIN_HIT_TARGET_PX - 1e-3,
                "scale={scale:?}: avatar button {:?} < 44px",
                h.avatar_rect.size()
            );
            assert!(
                layout.footer.height >= paint::MIN_HIT_TARGET_PX - 1e-3,
                "scale={scale:?}: footer height {:.2} < 44px",
                layout.footer.height
            );
            for (idx, rect) in layout.sidebar.item_rects.iter().enumerate() {
                assert!(
                    rect.height() >= paint::MIN_HIT_TARGET_PX - 1e-3,
                    "scale={scale:?}: sidebar item[{idx}] height {:.2} < 44px",
                    rect.height()
                );
            }

            // Header sub-elements and top-level chrome bands must never overlap.
            assert_non_overlapping(&[
                ("tab_strip", h.tab_strip_rect),
                ("search_pill", h.search_pill_rect),
                ("bell", h.bell_rect),
                ("wifi", h.wifi_rect),
                ("battery", h.battery_rect),
                ("clock", h.clock_rect),
                ("avatar", h.avatar_rect),
            ]);
            assert_non_overlapping(&[
                ("header", layout.header.bar_rect),
                ("sidebar", layout.sidebar.panel_rect),
                ("content", layout.content_rect),
                ("footer", layout.footer.bar_rect),
            ]);
        }

        // Degenerate tiny viewport clamps cleanly to bar height without overlap.
        let tiny = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 140.0));
        let tiny_layout = compute_chrome_layout(tiny, 1.0);
        assert!(tiny_layout.header.bar_rect.contains_rect(tiny_layout.header.search_pill_rect));
        assert!(tiny_layout.header.bar_rect.contains_rect(tiny_layout.header.bell_rect));
        assert!(tiny_layout.header.bar_rect.contains_rect(tiny_layout.header.avatar_rect));
    }

    #[test]
    fn footer_glyphs_are_tofu_safe_and_painters_survive_nan_scale() {
        for swap_ab in [false, true] {
            for item in default_footer_prompts(swap_ab) {
                assert!(footer_glyph_is_tofu_safe(item.glyph), "unsafe glyph: {:?}", item.glyph);
            }
            for use_zh in [false, true] {
                for item in localized_footer_prompts(swap_ab, use_zh) {
                    assert!(footer_glyph_is_tofu_safe(item.glyph), "unsafe glyph: {:?}", item.glyph);
                }
            }
            for pad_mode in [false, true] {
                for item in i18n_footer_prompts(swap_ab, pad_mode) {
                    assert!(footer_glyph_is_tofu_safe(item.glyph), "unsafe glyph: {:?}", item.glyph);
                }
            }
        }
        for glyph in ["A", "B", "X", "Y", "LB", "RB", "Start", "Select"] {
            assert!(footer_glyph_is_tofu_safe(glyph), "canonical glyph must be tofu-safe: {glyph}");
        }

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let layout = compute_chrome_layout(screen, f32::NAN);
        let prompts = default_footer_prompts(false);
        let header_state = HeaderState::default();
        let sidebar_state = SidebarState::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter();
            paint_top_header(p, &layout.header, &header_state, f32::NAN);
            paint_sidebar(p, &layout.sidebar, &sidebar_state, f32::NAN);
            paint_footer_bar(p, &layout.footer, &prompts, f32::NAN);
            paint_download_pill(p, layout.header.search_pill_rect, "50%", f32::NAN, false, f32::NAN);
            paint_bluetooth_icon(p, layout.header.wifi_rect, true, f32::NAN);
            let _ = footer_prompt_rects(p, &layout.footer, &prompts, f32::NAN);
        });
        out.textures_delta.clear();
        assert!(!out.shapes.is_empty());
    }

    #[test]
    fn footer_backdrop_uses_translucent_basic_footer_and_black_in_qam_or_high_contrast() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let layout = compute_chrome_layout(screen, 1.0);
        let prompts = default_footer_prompts(false);

        // Visual height is 40..=44px while hit band remains >= 44px.
        let visual = footer_visual_rect(layout.footer.bar_rect, 1.0);
        assert!(
            (40.0..=44.0).contains(&visual.height()),
            "expected 40..=44px visual footer height, got {}",
            visual.height()
        );
        assert!(layout.footer.bar_rect.height() >= paint::MIN_HIT_TARGET_PX);
        assert_eq!(visual.bottom(), layout.footer.bar_rect.bottom());

        // Standard translucent BasicFooter (`rgba(0,0,0,0.55)`) + 0.05 white top hairline mesh.
        let mut out_std = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_footer_bar(ui.painter(), &layout.footer, &prompts, 1.0);
        });
        out_std.textures_delta.clear();
        let first_fill = out_std
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.rect == visual => Some(r.fill),
                _ => None,
            })
            .expect("footer backdrop rect");
        assert_eq!(first_fill, palette::FOOTER_BG);
        let hairline_meshes = out_std
            .shapes
            .iter()
            .filter(|s| matches!(s.shape, egui::Shape::Mesh(_)))
            .count();
        assert_eq!(hairline_meshes, 1, "footer must emit subtle 0.05 white gradient top hairline mesh");

        // QAM and High-Contrast footers must use solid `#000000`.
        for (in_qam, hc) in [(true, false), (false, true), (true, true)] {
            let mut out_black = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_footer_bar_styled(ui.painter(), &layout.footer, &prompts, 1.0, in_qam, hc);
            });
            out_black.textures_delta.clear();
            let fill = out_black
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Rect(r) if r.rect == visual => Some(r.fill),
                    _ => None,
                })
                .expect("QAM/HC footer backdrop rect");
            assert_eq!(fill, Color32::BLACK);
        }
    }

    #[test]
    fn dynamic_header_opacity_clamps_and_handles_nan_safely() {
        assert_eq!(sanitize_header_bg_opacity(-0.5), 0.0);
        assert_eq!(sanitize_header_bg_opacity(0.0), 0.0);
        assert!((sanitize_header_bg_opacity(0.45) - 0.45).abs() < 1e-6);
        assert_eq!(sanitize_header_bg_opacity(1.5), 1.0);
        assert!((sanitize_header_bg_opacity(f32::NAN) - HEADER_DEFAULT_BG_OPACITY).abs() < 1e-6);
        assert!((sanitize_header_bg_opacity(f32::INFINITY) - HEADER_DEFAULT_BG_OPACITY).abs() < 1e-6);
        assert!((sanitize_header_bg_opacity(f32::NEG_INFINITY) - HEADER_DEFAULT_BG_OPACITY).abs() < 1e-6);

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let layout = compute_chrome_layout(screen, 1.0);
        let state = HeaderState::default();

        // At 0.0 opacity (scroll top on Home/Detail), header bar background rect is omitted.
        let mut out_zero = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_top_header_with_opacity(ui.painter(), &layout.header, &state, 1.0, 0.0);
        });
        out_zero.textures_delta.clear();
        let has_bar_bg_zero = out_zero.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Rect(r) => r.rect == layout.header.bar_rect,
            _ => false,
        });
        assert!(!has_bar_bg_zero, "0.0 opacity must omit header background rect");

        // At 0.90 opacity (scrolled), header bar background rect is painted.
        let mut out_scrolled = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_top_header_with_opacity(ui.painter(), &layout.header, &state, 1.0, 0.90);
        });
        out_scrolled.textures_delta.clear();
        let bar_bg = out_scrolled
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Rect(r) if r.rect == layout.header.bar_rect => Some(r.fill),
                _ => None,
            })
            .expect("scrolled header must paint bar background rect");
        assert_eq!(bar_bg.a(), (0.90_f32 * 255.0).round() as u8);
    }
}
