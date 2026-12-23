//! SteamOS Game Mode 1:1 Game Detail screen (`sp.js` `mod 20297` / `mod 4527` /
//! `mod 96821` / `mod 44658` / `mod 89980`).
//!
//! Empirical Odin 3 / Steam Deck specifications enforced here:
//! - Full-bleed `406px` max Hero (`clamp(336px, 80px + 20vw, 406px)`) extending
//!   directly behind the transparent scroll-fading `40px` Top Bar, layered with
//!   the `75px` `.TopGradient`, smooth bottom blend into `#0e141b`, and publisher-positioned
//!   transparent `library_logo.png` (bold `#ffffff` title fallback when unloaded).
//! - **Strictly ONE horizontal Action Row** (`.PlaySection` / `.ActionRow`):
//!   - Left `218×48px` primary CTA (installed Play solid green on focus, translucent
//!     neutral at rest; `Install`/`Update` blue gradient; download progress;
//!     running `Resume` + `48×48px` red Stop
//!     square, or Soundtrack-safe `Browse files` / `Store Page`).
//!   - Middle inline metadata (`STEAM CLOUD`, `LAST PLAYED`, `PLAY TIME`, optional
//!     `ACHIEVEMENTS`) on the same row (`gap: 20px`).
//!   - Right `48×48px` icon-only squares (`[Controller, Gear]` for games;
//!     `[Favorite, Gear]` for soundtracks) — zero Aurora 2-row 8–9 button wall,
//!     zero `"Launch preview"` / `"Refresh launch preview without starting"` box.
//! - Official lower 4-tab strip (`Activity`, `Your stuff`, `Community`, `Game Info`)
//!   flanked by vector `[LB]`/`[RB]` badges and switchable via `Frame::{lb, rb}`.
//! - Strict Soundtrack safety: Soundtracks never expose `Play`, `Install`,
//!   `Uninstall`, `Controller`, `Compatibility`, or `Properties`.

use egui::{
    Align2, Color32, CornerRadius, Id, Painter, Pos2, Rect, Stroke, StrokeKind, Ui, pos2, vec2,
};
use i18n::t;
use model::{AppId, LibraryLogoAnchor, art};
use ui::{icons, widgets as w};

use super::super::paint::{self, GlyphFamily};
use super::super::steam_skin::{SpMetrics, SpPalette, SpTypography};
use super::super::{BigPicture, DEFAULT_HEADER_BG_OPACITY, Frame};
use super::glyphs::{self, GlyphStyle, SteamGlyph};
use super::primitives::{self, SpButtonKind, SpTabAddon, SpTabItem};

const HEADER_FADE_SCROLL_PX: f32 = 140.0;
const HERO_MIN_HEIGHT_PX: f32 = 336.0;
// The official landscape reference places the action row after a 536px hero
// on a 1920px canvas. Cap the old zoom-scaled preference, not the UI scale.
const HERO_MAX_LANDSCAPE_WIDTH_RATIO: f32 = 67.0 / 240.0;
const ACTION_ROW_PAD_Y_PX: f32 = 16.0;
const ACTION_ICON_GAP_PX: f32 = 10.0;
const STATS_GAP_PX: f32 = 20.0;

/// Measured in o-40/41/42: a 399×91 play face, two 91-square
/// controls, a 19px icon gap and a larger gap before the lower tabs.
/// These are detail-only logical dimensions, not a second UI scale.
const ODIN_DETAIL_PLAY_MIN_WIDTH: f32 = 222.0;
const ODIN_DETAIL_CONTROL_SIDE: f32 = 50.5;
const ODIN_DETAIL_ROW_LEADING_PAD: f32 = 17.0;
const ODIN_DETAIL_ROW_TRAILING_PAD: f32 = 21.8;
const ODIN_DETAIL_ICON_GAP: f32 = 10.5;
const ODIN_DETAIL_STATS_LEADING_GAP: f32 = 17.0;

// ---------- Official Lower 4-Tab Enumeration ----------

/// Official SteamOS Game Detail lower 4 tabs (`sp.js` `Je()` exact order).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum DetailTab {
    #[default]
    Activity,
    YourStuff,
    Community,
    GameInfo,
}

impl DetailTab {
    pub(crate) const ALL: [Self; 4] = [
        Self::Activity,
        Self::YourStuff,
        Self::Community,
        Self::GameInfo,
    ];

    pub(crate) const fn index(self) -> usize {
        match self {
            Self::Activity => 0,
            Self::YourStuff => 1,
            Self::Community => 2,
            Self::GameInfo => 3,
        }
    }

    pub(crate) const fn from_index(idx: usize) -> Self {
        match idx % 4 {
            0 => Self::Activity,
            1 => Self::YourStuff,
            2 => Self::Community,
            _ => Self::GameInfo,
        }
    }

    pub(crate) const fn step(self, delta: isize) -> Self {
        let len = Self::ALL.len() as isize;
        let next = (self.index() as isize + delta).rem_euclid(len) as usize;
        Self::from_index(next)
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Activity => t!("Activity"),
            Self::YourStuff => t!("Your stuff"),
            Self::Community => t!("Community"),
            Self::GameInfo => t!("Game Info"),
        }
    }

    pub(crate) fn id(self) -> Id {
        match self {
            Self::Activity => Id::unique("bp-steam-detail-tab-activity"),
            Self::YourStuff => Id::unique("bp-steam-detail-tab-your-stuff"),
            Self::Community => Id::unique("bp-steam-detail-tab-community"),
            Self::GameInfo => Id::unique("bp-steam-detail-tab-game-info"),
        }
    }
}

// ---------- Read-Only Presentation View-Models ----------

/// Primary CTA mode for the left `218×48px` Game Detail button.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PrimaryCtaKind {
    Play,
    Install,
    Update,
    Downloading { progress: f32, label: String },
    Running { can_resume: bool },
    /// Soundtracks strictly expose `Browse files` (or `Store Page` if not downloaded).
    SoundtrackBrowse { downloaded: bool },
}

/// Compatibility badge summary attached to the `Game Info` tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DetailCompatBadge {
    Verified,
    Playable,
    Unsupported,
    Unknown,
}

impl DetailCompatBadge {
    fn meta(self) -> (&'static str, &'static str, Color32) {
        match self {
            Self::Verified => (icons::CHECK, t!("Deck Verified"), SpPalette::PLAY_GREEN),
            Self::Playable => (icons::INFO, t!("Deck Playable"), SpPalette::AMBER),
            Self::Unsupported => (icons::WARNING, t!("Unsupported"), SpPalette::DESTRUCTIVE_RED),
            Self::Unknown => (icons::QUESTION, t!("Unknown"), SpPalette::GREYNEUTRAL_11),
        }
    }
}

/// Compact activity / news item rendered inside `DetailTab::Activity`.
#[derive(Clone, Debug)]
pub(crate) struct DetailActivityItem {
    pub title: String,
    pub subtitle: String,
    pub open_news_index: Option<usize>,
    /// Publisher-provided art from the very same event, never a captured UI.
    pub image: Option<String>,
}

/// Compact friend-playing entry rendered inside `DetailTab::Activity`.
#[derive(Clone, Debug)]
pub(crate) struct DetailFriendPlaying {
    pub name: String,
    pub in_game_now: bool,
    pub avatar: Option<String>,
}

pub(crate) fn valid_avatar_hash(hash: &str) -> bool {
    hash.len() == 40 && hash.bytes().all(|c| c.is_ascii_hexdigit())
        && hash.bytes().any(|c| c != b'0')
}

impl DetailFriendPlaying {
    pub(crate) fn from_cached(p: &model::Persona) -> Self {
        Self {
            name: p.name.clone(),
            in_game_now: p.in_game(),
            avatar: p.avatar_hash.as_deref().filter(|hash| valid_avatar_hash(hash))
                .map(|hash| art::avatar(Some(hash))),
        }
    }
}

/// Compact achievement entry rendered inside `DetailTab::YourStuff`.
#[derive(Clone, Debug)]
pub(crate) struct DetailAchievementItem {
    pub name: String,
    pub unlocked: bool,
    pub icon: Option<String>,
}

impl DetailAchievementItem {
    pub(crate) fn from_cached(app: AppId, a: &model::Achievement, online: bool) -> Self {
        let hidden = a.hidden && !a.unlocked;
        let asset = |url: &str| -> Option<String> {
            // Player.GetGameAchievements supplies filenames. Only load this
            // app's public image; never load an arbitrary/credentialed URL.
            let stem = format!("https://cdn.akamai.steamstatic.com/steamcommunity/public/images/apps/{app}/");
            let file = url.strip_prefix(&stem)?;
            let (name, ext) = file.rsplit_once('.')?;
            if name.is_empty() || name.len() > 128
                || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
                || !["png", "jpg", "jpeg", "webp"].iter().any(|e| ext.eq_ignore_ascii_case(e))
            {
                return None;
            }
            Some(if online { url.to_owned() } else {
                format!("{}{url}", crate::image_cache::CACHED_ART_PREFIX)
            })
        };
        let icon = if hidden || app == 0 {
            None
        } else if a.unlocked {
            asset(&a.icon).or_else(|| asset(&a.icon_gray))
        } else {
            asset(&a.icon_gray)
        };
        Self {
            name: if hidden { t!("Hidden achievement").to_string() } else { a.name.clone() },
            unlocked: a.unlocked,
            icon,
        }
    }
}

// Use only known PICS category values, not the existence of a launch action,
// a local install, or a template image. An unknown category adds no badge.
pub(crate) fn detail_category_badges(categories: &[u32]) -> Vec<&'static str> {
    [
        (2, t!("Single-player")), (1, t!("Multi-player")), (9, t!("Co-op")),
        (24, t!("Shared/split screen")), (28, t!("Full controller support")),
        (18, t!("Partial controller support")), (22, t!("Achievements")),
        (23, t!("Steam Cloud")), (29, t!("Steam Trading Cards")), (30, t!("Workshop")),
        (44, t!("Remote Play Together")),
    ].into_iter().filter_map(|(id, label)| categories.contains(&id).then_some(label)).collect()
}

/// Complete read-only presentation model built by `screens::build_game_detail_model`.
/// **CRITICAL**: Contains NO `"Launch preview"` or `"Refresh launch preview"` fields —
/// those diagnostics live exclusively in `steam_ui::game_menus` (`Properties -> Compatibility`).
#[derive(Clone, Debug)]
pub(crate) struct GameDetailModel {
    pub app_id: AppId,
    pub name: String,
    pub is_soundtrack: bool,
    pub full_game: Option<(AppId, String)>,
    pub favorite: bool,
    pub active_tab: DetailTab,
    pub primary_cta: PrimaryCtaKind,
    pub cloud_status: String,
    /// Only live synchronization, a retained conflict or confirmed offline
    /// needs a leading Cloud column on the full Steam-style action rail.
    pub cloud_requires_attention: bool,
    pub last_played: String,
    /// Uses the same account-scoped history that produces the relative label.
    pub last_played_unix: Option<u64>,
    pub play_time: String,
    pub compat_badge: DetailCompatBadge,
    pub compat_summary: String,
    pub achievements_unlocked: usize,
    pub achievements_total: usize,
    pub achievements: Vec<DetailAchievementItem>,
    pub dlc_count: usize,
    pub collections: Vec<String>,
    pub category_badges: Vec<&'static str>,
    pub friends_playing: Vec<DetailFriendPlaying>,
    pub activities: Vec<DetailActivityItem>,
    pub has_media_page: bool,
    pub has_workshop_page: bool,
    pub has_community_news_page: bool,
    pub controller_summary: String,
    pub developer_publisher: String,
}

/// Pure user intent returned by [`draw`] and executed by `screens::apply_game_detail_action`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GameDetailAction {
    PrimaryCta,
    StopRunning,
    OpenController,
    OpenGearMenu,
    ToggleFavorite,
    SelectTab(DetailTab),
    OpenProperties,
    OpenCompatibilityDetails,
    OpenStorePage,
    OpenFullGameStore,
    OpenSupport,
    OpenMedia,
    OpenStoreShot(usize),
    OpenWorkshop,
    OpenCommunityNews,
    OpenNewsPost(usize),
    OpenCommunityHub,
    OpenGuides,
    OpenDiscussions,
}

// ---------- Pure Hero & Action Row Geometry (headlessly unit-testable) ----------

/// Pure geometry computed for the Hero + single Action Row (headlessly unit-testable).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GameDetailHeroLayout {
    pub hero_rect: Rect,
    pub top_gradient_rect: Rect,
    pub logo_rect: Rect,
    pub logo_band: Rect,
    pub action_row_rect: Rect,
    pub play_btn_rect: Rect,
    pub stop_btn_rect: Option<Rect>,
    pub stats_rect: Rect,
    /// Right-aligned icon-only squares (`[Controller, Gear]` for games;
    /// `[Favorite, Gear]` for soundtracks).
    pub icon_btn_rects: [Option<Rect>; 3],
}

/// Compute exact Game Detail Hero (`406px` max, extending behind `40px` top bar) and single Action Row layout.
pub(crate) fn compute_detail_hero_layout(
    viewport: Rect,
    top_y: f32,
    header_h: f32,
    is_soundtrack: bool,
    show_stop_square: bool,
    scale: f32,
) -> GameDetailHeroLayout {
    detail_hero_layout(viewport, top_y, header_h, is_soundtrack, show_stop_square, scale, false)
}

fn detail_hero_layout(
    viewport: Rect, top_y: f32, header_h: f32, is_soundtrack: bool,
    show_stop_square: bool, scale: f32, native_rail: bool,
) -> GameDetailHeroLayout {
    detail_hero_layout_scoped(viewport,top_y,header_h,is_soundtrack,show_stop_square,scale,native_rail,false)
}

#[allow(clippy::too_many_arguments)]
fn detail_hero_layout_scoped(viewport: Rect, top_y: f32, header_h: f32, is_soundtrack: bool,
    show_stop_square: bool, scale: f32, native_rail: bool, gap5_install: bool) -> GameDetailHeroLayout {
    let s = primitives::sanitize_scale(scale);
    let safe_vp = if primitives::rect_is_finite(viewport) {
        viewport
    } else {
        Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))
    };
    let safe_top_y = if top_y.is_finite() { top_y } else { safe_vp.top() };
    let safe_header_h = if header_h.is_finite() && header_h >= 0.0 {
        header_h
    } else {
        0.0
    };

    let gutter = (safe_vp.width() * SpMetrics::PAGE_GUTTER_VW)
        .clamp(12.0 * s, (safe_vp.width() * 0.08).max(12.0 * s));
    let inner_left = safe_vp.left() + gutter;
    let inner_right = (safe_vp.right() - gutter).max(inner_left + 1.0);
    let inner_w = (inner_right - inner_left).max(1.0);

    // Full-bleed Hero directly behind the transparent Top Bar (`clamp(336px, 80px + 20vw, 406px)`).
    let hero_top = safe_top_y - safe_header_h;
    let max_hero_h = SpMetrics::DETAIL_HERO_HEIGHT * s;
    let min_hero_h = (HERO_MIN_HEIGHT_PX * s).min(max_hero_h);
    let preferred_hero_h = (80.0 * s + safe_vp.width() * 0.20).clamp(min_hero_h, max_hero_h);
    let full_view_h = safe_vp.height() + 2.0 * safe_header_h;
    // Center the W128 install/gear view: 620px art in a 536px band.
    let preferred_hero_h = if gap5_install && !is_soundtrack { safe_vp.width() * HERO_MAX_LANDSCAPE_WIDTH_RATIO } else { preferred_hero_h };
    let hero_h = preferred_hero_h
        .min(safe_vp.width() * HERO_MAX_LANDSCAPE_WIDTH_RATIO)
        .min(full_view_h * 0.5)
        .max(1.0);
    let hero_rect = Rect::from_min_size(
        pos2(safe_vp.left(), hero_top),
        vec2(safe_vp.width(), hero_h),
    );

    // `.TopGradient` (`75px * s`) ensuring top-bar readability above Hero art.
    let top_grad_h = (SpMetrics::DETAIL_TOP_GRADIENT_HEIGHT * s).min(hero_rect.height());
    let top_gradient_rect = Rect::from_min_size(hero_rect.min, vec2(hero_rect.width(), top_grad_h));

    // Default left-aligned transparent Logo region (`85%` valid vertical region below header).
    let logo_top_bound = hero_rect.top() + safe_header_h.min(hero_rect.height() * 0.35);
    let logo_bottom = (hero_rect.bottom() - 18.0 * s).max(logo_top_bound + 24.0 * s);
    let logo_band = Rect::from_min_max(pos2(inner_left, logo_top_bound), pos2(inner_right, logo_bottom));
    let logo_avail_h = (logo_bottom - logo_top_bound).max(24.0 * s);
    let logo_h = (logo_avail_h * 0.85).max(24.0 * s);
    let logo_w = (inner_w * 0.52).clamp((160.0 * s).min(inner_w), (560.0 * s).min(inner_w));
    let logo_rect = Rect::from_min_max(
        pos2(inner_left, (logo_bottom - logo_h).max(logo_top_bound)),
        pos2(inner_left + logo_w, logo_bottom),
    );

    // Asymmetric padding positions the faces and the independent lower tabs
    // without moving the artwork seam or adding a second action row.
    let (play_h, icon_side, lead, trail, play_w, icon_gap, stats_gap) = if native_rail {
        (ODIN_DETAIL_CONTROL_SIDE, ODIN_DETAIL_CONTROL_SIDE, ODIN_DETAIL_ROW_LEADING_PAD,
            ODIN_DETAIL_ROW_TRAILING_PAD, ODIN_DETAIL_PLAY_MIN_WIDTH, ODIN_DETAIL_ICON_GAP,
            ODIN_DETAIL_STATS_LEADING_GAP)
    } else {
        (SpMetrics::DETAIL_PLAY_HEIGHT, SpMetrics::DETAIL_ICON_BTN_SIZE, ACTION_ROW_PAD_Y_PX,
            ACTION_ROW_PAD_Y_PX, SpMetrics::DETAIL_PLAY_MIN_WIDTH, ACTION_ICON_GAP_PX, STATS_GAP_PX)
    };
    let play_h = (play_h * s).max(paint::MIN_HIT_TARGET_PX);
    let icon_side = (icon_side * s).max(paint::MIN_HIT_TARGET_PX);
    let row_h = play_h.max(icon_side);
    let action_row_rect = Rect::from_min_size(
        pos2(safe_vp.left(), hero_rect.bottom()),
        vec2(safe_vp.width(), row_h + (lead + trail) * s),
    );
    let row_cy = action_row_rect.top() + lead * s + row_h * 0.5;

    let play_w = (play_w * s)
        .min((inner_w * 0.45).max(paint::MIN_HIT_TARGET_PX))
        .max(paint::MIN_HIT_TARGET_PX);
    let play_btn_rect = Rect::from_min_size(
        pos2(inner_left, row_cy - play_h * 0.5),
        vec2(play_w, play_h),
    );

    let icon_gap = icon_gap * s;
    let icon_y = row_cy - icon_side * 0.5;
    let stop_btn_rect = if show_stop_square && !is_soundtrack {
        Some(Rect::from_min_size(
            pos2(play_btn_rect.right() + icon_gap, icon_y),
            vec2(icon_side, icon_side),
        ))
    } else {
        None
    };

    // The native upper row has Controller + Gear (Favorite + Gear on a
    // soundtrack). Game Info remains its own lower tab and focus target.
    let gear_x = (inner_right - icon_side).max(inner_left);
    let other_x = (gear_x - icon_gap - icon_side).max(inner_left);
    let icon_btn_rects = [
        Some(Rect::from_min_size(pos2(other_x, icon_y), vec2(icon_side, icon_side))),
        Some(Rect::from_min_size(pos2(gear_x, icon_y), vec2(icon_side, icon_side))),
        None,
    ];

    let left_after_cta = stop_btn_rect.map_or(play_btn_rect.right(), |r| r.right());
    let right_before_icons = icon_btn_rects
        .iter()
        .flatten()
        .map(|r| r.left())
        .fold(inner_right, f32::min);
    let stats_left = (left_after_cta + stats_gap * s).min(right_before_icons);
    let stats_right = (right_before_icons - 16.0 * s).max(stats_left);
    let stats_rect = Rect::from_min_max(
        pos2(stats_left, row_cy - play_h * 0.5),
        pos2(stats_right, row_cy + play_h * 0.5),
    );

    GameDetailHeroLayout {
        hero_rect,
        top_gradient_rect,
        logo_rect,
        logo_band,
        action_row_rect,
        play_btn_rect,
        stop_btn_rect,
        stats_rect,
        icon_btn_rects,
    }
}

/// Dynamic Game Detail Top Bar opacity (`0.0` at scroll top -> `DEFAULT_HEADER_BG_OPACITY` at `>= 140px * s`).
pub(crate) fn detail_header_bg_opacity(scroll_y: f32, scale: f32) -> f32 {
    if !scroll_y.is_finite() {
        return if scroll_y.is_infinite() && scroll_y.is_sign_positive() {
            DEFAULT_HEADER_BG_OPACITY
        } else {
            0.0
        };
    }
    let s = primitives::sanitize_scale(scale);
    let threshold = (HEADER_FADE_SCROLL_PX * s).max(1.0);
    (scroll_y.max(0.0) / threshold).clamp(0.0, 1.0) * DEFAULT_HEADER_BG_OPACITY
}

// ---------- Canonical Focus IDs ----------

pub(crate) fn detail_play_id(id: AppId) -> Id {
    Id::unique(("bp-steam-detail-play", id))
}

pub(crate) fn detail_controller_id(id: AppId) -> Id {
    Id::unique(("bp-steam-detail-controller", id))
}

#[cfg(test)]
fn detail_info_id(id: AppId) -> Id {
    Id::unique(("bp-steam-detail-info", id))
}

pub(crate) fn detail_gear_id(id: AppId) -> Id {
    Id::unique(("bp-steam-detail-gear", id))
}

fn detail_stop_id(id: AppId) -> Id {
    Id::unique(("bp-steam-detail-stop", id))
}

fn detail_favorite_id(id: AppId) -> Id {
    Id::unique(("bp-steam-detail-favorite", id))
}

// ---------- Authoritative SteamOS Game Detail Renderer ----------

struct DetailDrawInput {
    view: Rect,
    top: f32,
    scale: f32,
    lb: bool,
    rb: bool,
    start: bool,
    glyph_family: GlyphFamily,
    logo_anchor: Option<LibraryLogoAnchor>,
    interface_high_contrast: Option<bool>,
    steam_launcher: bool,
    store_shots: Vec<(usize, String)>,
}

#[derive(Clone, Copy)]
struct DetailPaintStyle {
    scale: f32,
    high_contrast: bool,
    native_rail: bool,
    native_ambient: bool,
}

impl DetailPaintStyle {
    fn for_frame(ui: &Ui, scale: f32, interface_high_contrast: Option<bool>) -> Self {
        Self {
            scale,
            high_contrast: interface_high_contrast.unwrap_or_else(|| detail_high_contrast(ui)),
            native_rail: false,
            native_ambient: false,
        }
    }

    fn with_odin_rail(mut self, steam_launcher: bool, soundtrack: bool, view: Rect, uncovered: Option<bool>) -> Self {
        // Full layouts only: high zoom, narrow and short windows keep the old safe row.
        self.native_rail = steam_launcher && !soundtrack && primitives::rect_is_finite(view)
            && view.width() >= 760.0 * self.scale && view.height() >= 330.0 * self.scale;
        // The geometry is stable behind a menu. Only the uncovered, ordinary
        // page adopts the longer ambient tint; W22's overlay/contrast fallback stays.
        self.native_ambient = self.native_rail && uncovered == Some(false) && !self.high_contrast;
        self
    }
}

// One presentation entry per egui context, never one per game in a large library.
// Cache only inert paint data: artwork readiness, focus routing and mutations remain live.
type CtaPaint = (Option<&'static str>, String, SpButtonKind, Option<f32>);
type FactPaint = (String, String, Option<f32>);

struct DetailPaintModel {
    title: String,
    cta: CtaPaint,
    facts: Vec<FactPaint>,
    tabs: [SpTabItem<'static>; 4],
}

fn detail_paint_version(model: &GameDetailModel, view: Rect, style: DetailPaintStyle,
    steam: bool, ppp: f32, focus: Option<Id>, gear_owns_input: bool, now: Option<u64>) -> Id {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (1u8, model.app_id, &model.name, model.is_soundtrack, model.active_tab, model.favorite,
        model.compat_badge as u8, model.cloud_requires_attention).hash(&mut h);
    std::mem::discriminant(&model.primary_cta).hash(&mut h);
    match &model.primary_cta {
        PrimaryCtaKind::Downloading { progress, label } => (progress.to_bits(), label).hash(&mut h),
        PrimaryCtaKind::Running { can_resume } => can_resume.hash(&mut h),
        PrimaryCtaKind::SoundtrackBrowse { downloaded } => downloaded.hash(&mut h),
        _ => {}
    }
    (&model.cloud_status, &model.last_played, model.last_played_unix, &model.play_time,
        &model.developer_publisher, model.achievements_unlocked, model.achievements_total,
        model.friends_playing.len(), model.activities.is_empty()).hash(&mut h);
    // Date changes at the year boundary, or when a future timestamp becomes valid.
    (now.map(|t| t / 86400), model.last_played_unix.zip(now).is_some_and(|(t,n)| t <= n),
        i18n::language() as u8, focus, gear_owns_input, steam).hash(&mut h);
    (view.width().to_bits(), view.height().to_bits(), style.scale.to_bits(), ppp.to_bits(),
        style.native_rail, style.native_ambient, style.high_contrast).hash(&mut h);
    // Scroll translation is deliberately absent: it moves geometry but does not change labels.
    Id::unique(("sp-detail-model-version", h.finish()))
}

fn detail_paint_model(ui: &Ui, model: &GameDetailModel, view: Rect, style: DetailPaintStyle,
    steam: bool, focus: Option<Id>, gear: bool, now: Option<u64>) -> std::sync::Arc<DetailPaintModel> {
    let version = detail_paint_version(model, view, style, steam, ui.ctx().pixels_per_point(), focus, gear, now);
    let slot = Id::unique("sp-detail-draw-model-v1");
    type Cached = (Id, std::sync::Arc<DetailPaintModel>);
    if let Some((_, hit)) = ui.ctx().data(|d| d.get_temp::<Cached>(slot)).filter(|(v, _)| *v == version) {
        return hit;
    }
    let built = std::sync::Arc::new(DetailPaintModel {
        title: model.name.clone(), cta: resolve_primary_cta(model),
        facts: detail_metadata_entries(model, style.native_rail, now),
        tabs: detail_tab_items(model, style.native_rail, i18n::language() == i18n::Lang::SimplifiedChinese),
    });
    ui.ctx().data_mut(|d| d.insert_temp(slot, (version, built.clone())));
    built
}

/// Authoritative SteamOS Game Mode Game Detail renderer invoked from `screens::game()`.
/// Returns `(total_content_height, Option<GameDetailAction>)`.
pub(crate) fn draw(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame<'_>,
    top: f32,
    model: &GameDetailModel,
) -> (f32, Option<GameDetailAction>) {
    let pad_mode = bp.effective_pad_mode(f.app.prefs.bigpicture_hints);
    let glyph_family = bp.active_glyph_family(pad_mode);
    let steam_surface = bp.is_steam_skin();
    let steam_launcher = steam_surface && !bp.in_game();
    let interface_high_contrast = super::chrome::launcher_detail_high_contrast(bp, ui, steam_surface);
    // The client has a real storefront gallery and a separate local media
    // library, but no public user-submission feed. Never relabel store media
    // as a community submission. Only ask the existing, age-filtered store
    // path while actually viewing the native Community tab.
    let store_shots = if model.active_tab == DetailTab::Community && steam_launcher
        && !model.is_soundtrack && !f.app.demo && model.app_id != 0
        && interface_high_contrast == Some(false) && super::gap2_wide(f.view, f.s) {
        super::super::screens::with_store(f.app, f.actions, |st, cx| {
            st.details_for(cx, model.app_id).map(|d| d.screenshots.iter().enumerate()
                .filter(|(_, shot)| shot.thumb.starts_with("https://")).take(3)
                .map(|(index, shot)| (index, shot.thumb.clone())).collect::<Vec<_>>())
        }).flatten().unwrap_or_default()
    } else { Vec::new() };
    let logo_anchor = f.app.state.apps.as_ref()
        .and_then(|apps| apps.get(&model.app_id))
        .and_then(|app| app.logo_anchor);
    draw_inner(
        bp,
        ui,
        DetailDrawInput {
            view: f.view,
            top,
            scale: f.s,
            lb: f.lb,
            rb: f.rb,
            start: f.start,
            glyph_family,
            logo_anchor,
            interface_high_contrast,
            steam_launcher,
            store_shots,
        },
        model,
    )
}

fn detail_hero_paint_clip(page_clip: Rect, view: Rect, hero: Rect, header_h: f32) -> Rect {
    let top = (view.top() - header_h).max(page_clip.top() - header_h);
    hero.intersect(Rect::from_min_max(pos2(page_clip.left(), top), page_clip.max))
}

fn detail_hero_ui(ui: &mut Ui, view: Rect, hero: Rect, header_h: f32) -> Ui {
    let clip = detail_hero_paint_clip(ui.clip_rect(), view, hero, header_h);
    super::super::menu::clipped_child(ui, hero, clip)
}

fn draw_inner(
    bp: &mut BigPicture,
    ui: &mut Ui,
    input: DetailDrawInput,
    model: &GameDetailModel,
) -> (f32, Option<GameDetailAction>) {
    // A disabled background still draws egui controls. Keep its logical opener
    // for Back, but never paint or consume the detail focus behind the Gear drawer.
    let gear_owns_input = bp.game_gear_menu.as_ref().is_some_and(|g| g.app_id == model.app_id);
    let opener = if gear_owns_input { bp.focus.current.take() } else { None };
    let s = primitives::sanitize_scale(input.scale);
    let view = input.view;
    let style = DetailPaintStyle::for_frame(ui, s, input.interface_high_contrast)
        .with_odin_rail(input.steam_launcher, model.is_soundtrack, view, input.interface_high_contrast);
    let now_unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()
        .map(|d| d.as_secs());
    let prepared = detail_paint_model(ui, model, view, style, input.steam_launcher,
        bp.focus.current, gear_owns_input, now_unix);
    let top = input.top;
    let clip = ui.clip_rect();

    bp.bg_want = Some(model.app_id);

    // 1. Dynamic scroll-fading transparent Top Bar (`0.0` at top -> `0.90` at `>= 140px * s`).
    bp.set_header_bg_opacity(detail_header_bg_opacity(view.top() - top, s));

    // Native gamepad shortcuts: `☰` (`start`) opens Gear Menu; `LB`/`RB` steps lower 4 tabs.
    let mut action = if input.start {
        Some(GameDetailAction::OpenGearMenu)
    } else if input.lb && !input.rb {
        Some(GameDetailAction::SelectTab(model.active_tab.step(-1)))
    } else if input.rb && !input.lb {
        Some(GameDetailAction::SelectTab(model.active_tab.step(1)))
    } else {
        None
    };

    let header_h = super::chrome::header_height(view, s);
    let show_stop_square =
        !model.is_soundtrack && matches!(model.primary_cta, PrimaryCtaKind::Running { .. });
    let layout = if style.native_rail {
        let install = matches!(model.primary_cta, PrimaryCtaKind::Install) && !model.is_soundtrack
            && super::gap2_wide(view,s);
        detail_hero_layout_scoped(view, top, header_h, model.is_soundtrack, show_stop_square, s, true, install)
    } else {
        compute_detail_hero_layout(view, top, header_h, model.is_soundtrack, show_stop_square, s)
    };

    // Base SteamOS `#0e141b` canvas extending behind the `40px` Top Bar.
    let min_canvas_h = (view.height() + header_h).max(760.0 * s);
    let canvas_rect = Rect::from_min_size(
        pos2(view.left(), layout.hero_rect.top()),
        vec2(view.width(), min_canvas_h),
    );
    ui.painter()
        .rect_filled(canvas_rect, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);

    // 2. Full-bleed Hero (`406px` max) + `75px` `.TopGradient` + smooth bottom blend + Logo.
    // The scrolling page Ui is clipped below chrome. Paint the same hero
    // texture and gradient through the reserved header strip only; keep
    // all actions and the rest of the page in the original clipped Ui.
    let hero_ui = detail_hero_ui(ui, view, layout.hero_rect, header_h);
    let behind_gear = !model.is_soundtrack
        && bp.game_gear_menu.as_ref().is_some_and(|gear| gear.app_id == model.app_id);
    let body = paint_hero_banner(&hero_ui, &layout, model, input.logo_anchor, behind_gear, clip, style);
    let caption_below_cover = body.caption_below_cover;
    paint_detail_body_material(ui.painter(), layout.hero_rect, clip, body, style);

    // 3. One action row: primary CTA, optional Stop, metadata and two icon squares.
    let play_id = detail_play_id(model.app_id);
    bp.preferred = Some(play_id);
    let play_hit =
        paint_model_cta(ui, &mut bp.focus, play_id, layout.play_btn_rect, clip, model, style, &prepared.cta);
    if play_hit.activated && action.is_none() {
        action = Some(GameDetailAction::PrimaryCta);
    }

    if let Some(stop_rect) = layout.stop_btn_rect {
        let stop_hit = primitives::sp_button(
            ui,
            &mut bp.focus,
            detail_stop_id(model.app_id),
            stop_rect,
            clip,
            Some(icons::STOP),
            "",
            SpButtonKind::Danger,
            None,
            s,
        );
        if stop_hit.activated && action.is_none() {
            action = Some(GameDetailAction::StopRunning);
        }
    }

    // Middle inline metadata on the same horizontal row.
    paint_detail_facts(ui.painter(), layout.stats_rect, &prepared.facts, style);

    // Right-aligned `48×48px` icon-only squares (strictly ZERO text pills).
    if model.is_soundtrack {
        if let Some(fav_rect) = layout.icon_btn_rects[0] {
            let fav_hit = detail_icon_button(
                ui, &mut bp.focus, detail_favorite_id(model.app_id), fav_rect, clip, icons::STAR,
                if model.favorite { t!("Remove from Favorites") } else { t!("Add to Favorites") }, if model.favorite { SpPalette::AMBER } else { SpPalette::HIGH_EMPHASIS }, style,
            );
            if fav_hit.activated && action.is_none() {
                action = Some(GameDetailAction::ToggleFavorite);
            }
        }
        if let Some(gear_rect) = layout.icon_btn_rects[1] {
            let gear_hit = detail_icon_button(
                ui, &mut bp.focus, detail_gear_id(model.app_id), gear_rect, clip, icons::GEAR,
                t!("Manage"), SpPalette::HIGH_EMPHASIS, style,
            );
            if gear_hit.activated && action.is_none() {
                action = Some(GameDetailAction::OpenGearMenu);
            }
        }
    } else {
        if let Some(ctrl_rect) = layout.icon_btn_rects[0] {
            let ctrl_hit = detail_icon_button(
                ui, &mut bp.focus, detail_controller_id(model.app_id), ctrl_rect, clip, icons::CONTROLLER,
                t!("Controller layout"), SpPalette::HIGH_EMPHASIS, style,
            );
            if ctrl_hit.activated && action.is_none() {
                action = Some(GameDetailAction::OpenController);
            }
        }
        if let Some(gear_rect) = layout.icon_btn_rects[1] {
            let gear_hit = detail_icon_button(
                ui, &mut bp.focus, detail_gear_id(model.app_id), gear_rect, clip, icons::GEAR,
                t!("Manage"), SpPalette::HIGH_EMPHASIS, style,
            );
            if gear_hit.activated && action.is_none() {
                action = Some(GameDetailAction::OpenGearMenu);
            }
        }
    }

    // 4. Lower 4 Official Tabs (`Activity`, `Your stuff`, `Community`, `Game Info`) flanked by `[LB]`/`[RB]`.
    let gutter = (view.width() * SpMetrics::PAGE_GUTTER_VW)
        .clamp(12.0 * s, (view.width() * 0.08).max(12.0 * s));
    let avail_w = (view.width() - 2.0 * gutter).max(1.0);
    let content_w = avail_w.min(SpMetrics::CONTENT_MAX_WIDTH * s);
    let content_left = view.center().x - content_w * 0.5;

    // The detail strip has no full-width rules. Leave the measured air
    // between the action buttons and the selected, rounded label.
    let mut strip_top = layout.action_row_rect.bottom() + 4.0 * s;
    if caption_below_cover {
        let caption = Rect::from_min_size(pos2(content_left, strip_top), vec2(content_w, 53.0 * s));
        if caption.intersect(clip).is_positive() {
            paint::wrapped(ui.painter(), caption.min, &prepared.title, w::font_bold(20.0 * s),
                SpPalette::HIGH_EMPHASIS, content_w, 2);
        }
        strip_top = caption.bottom();
    }
    let flow_strip = Rect::from_min_size(
        pos2(content_left, strip_top),
        vec2(content_w, (44.0 * s).max(paint::MIN_HIT_TARGET_PX)),
    );

    let gap2 = style.native_ambient && super::gap2_wide(view, s)
        && matches!(model.active_tab, DetailTab::Activity | DetailTab::Community);
    let (mut tab_bar_rect, mut body_clip) = gap2_strip_and_clip(flow_strip, clip, view, gap2);
    if gap2 && model.active_tab == DetailTab::Activity && model.full_game.is_some() && flow_strip.top() < view.top() {
        // The pinned band occupies a bounded part of the live viewport.
        tab_bar_rect.max.y = tab_bar_rect.top() + (60.0*s).min(view.height()*0.25);
        body_clip = clip.intersect(Rect::from_min_max(pos2(view.left(),tab_bar_rect.bottom()),view.max));
    }
    if gap2 && tab_bar_rect.top() > flow_strip.top() {
        let band = Rect::from_min_max(pos2(view.left(), tab_bar_rect.top()), pos2(view.right(), tab_bar_rect.bottom()));
        ui.painter().rect_filled(band, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);
    }


    let compat_addon = detail_game_info_addon(model.compat_badge, model.is_soundtrack, style.native_rail);
    if let Some(idx) = detail_tab_strip(
        ui,
        &mut bp.focus,
        tab_bar_rect,
        clip,
        &prepared.tabs,
        model.active_tab.index(),
        input.glyph_family,
        style,
        compat_addon,
    ) && action.is_none()
    {
        action = Some(GameDetailAction::SelectTab(DetailTab::from_index(idx)));
    }

    // 5. Active Lower Tab Content.
    let panel_area = Rect::from_min_size(
        pos2(content_left, flow_strip.bottom() + 18.0 * s),
        vec2(content_w, 1.0),
    );
    let body_ui = gap2.then(|| {
        let mut body = ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()));
        body.set_clip_rect(body_clip);
        body
    });
    let content_ui = body_ui.as_ref().unwrap_or(ui);
    let (panel_h, panel_action) = match model.active_tab {
        DetailTab::Activity => draw_activity_tab(
            bp, content_ui, panel_area, body_clip, model, s, gap2,
            style.native_rail && !style.high_contrast,
        ),
        DetailTab::YourStuff => draw_your_stuff_tab(bp, ui, panel_area, clip, model, s),
        DetailTab::Community => draw_community_tab(bp, content_ui, panel_area, body_clip, model, s, gap2, &input.store_shots),
        DetailTab::GameInfo => draw_game_info_tab(bp, ui, panel_area, clip, model, s),
    };
    if action.is_none() {
        action = panel_action;
    }

    let total_height = (panel_area.top() + panel_h - top + 36.0 * s).max(view.height());
    if gear_owns_input {
        bp.focus.current = opener;
        bp.focus.hide_ring();
        (total_height, None)
    } else {
        (total_height, action)
    }
}


/// Only the small legacy presentation uses cached activity as an ornament.
/// On the native rail a cached post or achievement is not an unread flag.
/// The real counts still appear in the existing properties/content.
fn detail_tab_items(
    model: &GameDetailModel, native_rail: bool, simplified_chinese: bool,
) -> [SpTabItem<'static>; 4] {
    let reference = native_rail && !model.is_soundtrack;
    DetailTab::ALL.map(|tab| SpTabItem {
        id: tab.id(),
        label: if reference && simplified_chinese && tab == DetailTab::Activity {
            "活动"
        } else {
            tab.label()
        },
        count: match tab {
            DetailTab::Activity if !reference && !model.is_soundtrack && !model.friends_playing.is_empty() => {
                Some(model.friends_playing.len())
            }
            DetailTab::YourStuff if !reference && !model.is_soundtrack && model.achievements_total > 0 => {
                Some(model.achievements_unlocked)
            }
            _ => None,
        },
        unread_dot: !reference && tab == DetailTab::Activity && !model.is_soundtrack && !model.activities.is_empty(),
    })
}

/// Category-specific layout for the four detail tabs. First drop the optional
/// shoulder ornaments on compact views; then ellipsize text without overlapping
/// hit targets or stealing space from a label that already fits.
fn detail_tab_widths(available: f32, wanted: [f32; 4]) -> [f32; 4] {
    let floor = paint::MIN_HIT_TARGET_PX.min(available / 4.0);
    let free = (available - 4.0 * floor).max(0.0);
    let flex: f32 = wanted.iter().map(|w| (w - floor).max(0.0)).sum();
    let factor = if flex > 0.0 { (free / flex).min(1.0) } else { 0.0 };
    wanted.map(|w| floor + (w - floor).max(0.0) * factor)
}

fn detail_game_info_addon(status: DetailCompatBadge, soundtrack: bool, native_rail: bool) -> Option<SpTabAddon> {
    (!soundtrack && (native_rail || status != DetailCompatBadge::Unknown)).then(|| {
        let (icon, _, color) = status.meta();
        SpTabAddon { index: DetailTab::GameInfo.index(), icon, color }
    })
}

fn detail_status_badge_width(addon: &SpTabAddon, style: DetailPaintStyle) -> f32 {
    if style.native_rail && matches!(addon.icon, icons::CHECK | icons::QUESTION) {
        24.0 * style.scale
    } else {
        20.0 * style.scale
    }
}

fn detail_paint_status_badge(
    p: &Painter, center: Pos2, addon: &SpTabAddon, style: DetailPaintStyle, focused: bool,
) {
    let s = style.scale;
    let ink = if focused { SpPalette::FOCUS_INK } else { addon.color };
    if !style.native_rail || style.high_contrast {
        p.text(center, Align2::CENTER_CENTER, addon.icon, w::font(15.0 * s), ink);
        return;
    }
    match addon.icon {
        icons::CHECK => {
            let r = 9.25 * s;
            let (disk, mark) = if focused {
                (SpPalette::FOCUS_INK, SpPalette::FOCUS_BG)
            } else {
                (SpPalette::BLUE_8, SpPalette::FOCUS_INK)
            };
            p.circle_filled(center, r, disk);
            let stroke = Stroke::new(2.5 * s, mark);
            let joint = center + vec2(-0.12, 0.34) * r;
            p.line_segment([center + vec2(-0.59, -0.03) * r, joint], stroke);
            p.line_segment([joint, center + vec2(0.59, -0.41) * r], stroke);
        }
        icons::QUESTION => {
            let r = 8.7 * s;
            let stroke = Stroke::new(1.55 * s, ink);
            for i in 0..12 {
                let a = std::f32::consts::TAU * i as f32 / 12.0;
                let b = a + 0.32;
                p.line_segment([center + vec2(a.cos(), a.sin()) * r,
                    center + vec2(b.cos(), b.sin()) * r], stroke);
            }
            p.text(center, Align2::CENTER_CENTER, "?", w::font_bold(10.0 * s), ink);
        }
        // These are actual metadata categories, not alternative Verified art.
        _ => { p.text(center, Align2::CENTER_CENTER, addon.icon, w::font(15.0 * s), ink); }
    }
}

fn detail_stock_tab_label(
    p: &Painter, label: &str, font: egui::FontId, ink: Color32, limit: f32, s: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(label.to_owned(), font, ink, limit.max(1.0));
    // dsh44 first and scrolled frames agree: 0.5 logical px of letter spacing.
    // Apply the same tracking in measurement and painting, without multiplying DPR.
    for section in &mut job.sections {
        section.format.extra_letter_spacing = 0.5 * s;
    }
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    p.layout_job(job)
}

#[allow(clippy::too_many_arguments)]
fn detail_tab_strip(
    ui: &Ui, focus: &mut super::super::focus::Focus, strip: Rect, clip: Rect,
    tabs: &[SpTabItem<'_>; 4], active_idx: usize, family: GlyphFamily, style: DetailPaintStyle,
    addon: Option<SpTabAddon>,
) -> Option<usize> {
    use super::super::focus::Place;
    let DetailPaintStyle { scale: s, high_contrast, .. } = style;
    if !primitives::rect_is_finite(strip) {
        return None;
    }
    let clipped = clip.intersect(strip).intersect(ui.clip_rect());
    let p = ui.painter().with_clip_rect(clipped);
    // The dsh44 detail golden has the same 34px face on first paint and
    // after scrolling, with 16px side padding and an approximately 2px gap.
    // These DOM metrics are logical units; apply the frame scale exactly once.
    let stock_tabs = style.native_rail && !high_contrast;
    let (gap_units, pad_units, face_units) = if stock_tabs {
        (2.0, 16.0, 34.0)
    } else {
        (5.0, 14.0, if style.native_rail { 36.0 } else { 34.0 })
    };
    let label_size = SpTypography::TAB_LABEL * s;
    let font = if stock_tabs { w::font_bold(label_size) } else { w::font_semibold(label_size) };
    let count_font = w::font_bold(11.0 * s);
    let gap_budget = (strip.width() - 4.0 * paint::MIN_HIT_TARGET_PX).max(0.0);
    let gap = (gap_units * s).min(gap_budget / 3.0);
    let pad = pad_units * s;
    let inset = 6.0 * s;
    let count: [Option<(String, f32)>; 4] = tabs.map(|tab| tab.count.map(|n| {
        let text = n.to_string();
        let width = p.layout_no_wrap(text.clone(), count_font.clone(), SpPalette::FIELD_LABEL).size().x;
        (text, width)
    }));
    let labels = tabs.map(|tab| tab.label.to_uppercase());
    let wanted = std::array::from_fn(|i| {
        let tab = tabs[i];
        let label = &labels[i];
        let width = if stock_tabs {
            detail_stock_tab_label(&p, label, font.clone(), SpPalette::FIELD_LABEL, f32::INFINITY, s).size().x
        } else {
            p.layout_no_wrap(label.clone(), font.clone(), SpPalette::FIELD_LABEL).size().x
        };
        width + 2.0 * pad + count[i].as_ref().map_or(0.0, |(_, w)| w + inset)
            + if tab.unread_dot { 11.0 * s } else { 0.0 }
            + addon.as_ref().filter(|a| a.index == i).map_or(0.0, |a| detail_status_badge_width(a, style))
    });
    let glyph_h = 20.0 * s;
    let lb = glyphs::measure_glyph(&p, SteamGlyph::Lb, family, glyph_h, s);
    let rb = glyphs::measure_glyph(&p, SteamGlyph::Rb, family, glyph_h, s);
    // Reserve equal space on each side so differences in badge widths never
    // move the centers of the four actual controls.
    let ornament_w = lb.max(rb) + 12.0 * s;
    let minimum_for_badges: f32 = wanted.iter().map(|w| w.max(paint::MIN_HIT_TARGET_PX)).sum();
    let show_shoulders = family != GlyphFamily::Keyboard
        && strip.width() >= minimum_for_badges + 3.0 * gap + 2.0 * ornament_w;
    let available = strip.width() - 3.0 * gap - if show_shoulders { 2.0 * ornament_w } else { 0.0 };
    let widths = detail_tab_widths(available, wanted);
    let inner_w = widths.iter().sum::<f32>() + 3.0 * gap;
    let mut x = strip.center().x - 0.5 * inner_w;
    let y = strip.center().y;
    if show_shoulders {
        for (glyph, gx, w) in [(SteamGlyph::Lb, x - 12.0 * s - lb, lb),
            (SteamGlyph::Rb, x + inner_w + 12.0 * s, rb)] {
            glyphs::paint_glyph(&p, Rect::from_min_size(pos2(gx, y - glyph_h * 0.5), vec2(w, glyph_h)),
                glyph, family, GlyphStyle::TabFlank, s);
        }
    }

    let mut activated = None;
    for (i, (tab, width)) in tabs.iter().zip(widths).enumerate() {
        let hit_rect = Rect::from_min_size(pos2(x, strip.top()), vec2(width, strip.height()));
        x += width + gap;
        let hit = focus.item(ui, tab.id, hit_rect, clipped, Place::Page);
        if hit.activated { activated = Some(i); }
        if let Some(response) = hit.response {
            response.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        let h = (face_units * s).min(hit_rect.height());
        let face = Rect::from_center_size(hit_rect.center(), vec2(width, h));
        let radius = primitives::corner_radius(h * 0.5);
        let ink = if hit.focused { SpPalette::FOCUS_INK }
            else if active_idx == i { SpPalette::HIGH_EMPHASIS } else { SpPalette::FIELD_LABEL };
        if hit.focused {
            focus.hide_ring();
            p.rect_filled(face, radius, SpPalette::FOCUS_BG);
            if high_contrast {
                p.rect_stroke(face, radius, Stroke::new((2.0 * s).max(1.0), SpPalette::BLUE_8), StrokeKind::Inside);
            }
        } else if active_idx == i {
            p.rect_filled(face, radius, SpPalette::SURFACE_TRANSLUCENT_15);
        } else if hit.glow > 0.01 {
            p.rect_filled(face, radius, SpPalette::SURFACE_TRANSLUCENT_15.gamma_multiply(hit.glow.clamp(0.0, 1.0)));
        }

        let pp = p.with_clip_rect(clipped.intersect(hit_rect));
        let side = pad.min(0.16 * width);
        let full = (width - 2.0 * side).max(1.0);
        let badge = addon.as_ref().filter(|a| {
            a.index == i && full >= (detail_status_badge_width(a, style) + 14.0 * s).min(wanted[i])
        });
        let badge_w = badge.map_or(0.0, |a| detail_status_badge_width(a, style));
        let dot = tab.unread_dot && full - badge_w >= 40.0 * s;
        let dot_w = if dot { 11.0 * s } else { 0.0 };
        let count = count[i].as_ref().filter(|(_, w)| full - badge_w - dot_w - w - inset >= 28.0 * s);
        let count_w = count.map_or(0.0, |(_, w)| w + inset);
        let limit = (full - badge_w - dot_w - count_w).max(1.0);
        let label = &labels[i];
        let stock_label = stock_tabs.then(|| detail_stock_tab_label(&pp, label, font.clone(), ink, limit, s));
        let measured = if let Some(galley) = &stock_label {
            galley.size().x
        } else {
            pp.layout_no_wrap(label.clone(), font.clone(), ink).size().x
        }.min(limit);
        let mut tx = face.center().x - 0.5 * (measured + count_w + dot_w + badge_w);
        if let Some(galley) = stock_label {
            paint::line_galley(&pp, pos2(tx, y), Align2::LEFT_CENTER, label, galley, ink);
        } else {
            paint::line(&pp, pos2(tx, y), Align2::LEFT_CENTER, label, font.clone(), ink, limit);
        }
        tx += measured;
        if let Some((value, w)) = count {
            paint::line(&pp, pos2(tx + inset, y), Align2::LEFT_CENTER, value, count_font.clone(), ink, *w + 1.0);
            tx += count_w;
        }
        if dot {
            pp.circle_filled(pos2(tx + 7.0 * s, y), 2.5 * s, SpPalette::BLUE_8);
            tx += dot_w;
        }
        if let Some(badge) = badge {
            let center = pos2(tx + (badge_w * 0.5) + 2.0 * s, y);
            detail_paint_status_badge(&pp, center, badge, style, hit.focused);
        }
    }
    activated
}

// ---------- Hero & Action Row Painting Helpers ----------

fn resolve_primary_cta(model: &GameDetailModel) -> (Option<&'static str>, String, SpButtonKind, Option<f32>) {
    // Hard Soundtrack safety guard: never render Play / Install / Update / Resume for a soundtrack.
    if model.is_soundtrack {
        let downloaded = matches!(
            model.primary_cta,
            PrimaryCtaKind::SoundtrackBrowse { downloaded: true }
        );
        return if downloaded {
            (
                Some(icons::FOLDER),
                t!("Browse files").to_uppercase(),
                SpButtonKind::Neutral,
                None,
            )
        } else {
            (
                Some(icons::STORE),
                t!("Store Page").to_uppercase(),
                SpButtonKind::Neutral,
                None,
            )
        };
    }

    match &model.primary_cta {
        PrimaryCtaKind::Play => (
            Some(icons::PLAY),
            t!("Play").to_string(),
            SpButtonKind::PlayGreen,
            None,
        ),
        PrimaryCtaKind::Install => (
            Some(icons::DOWNLOAD),
            t!("Install").to_uppercase(),
            SpButtonKind::InstallBlue,
            None,
        ),
        PrimaryCtaKind::Update => (
            Some(icons::REFRESH),
            t!("Update").to_uppercase(),
            SpButtonKind::InstallBlue,
            None,
        ),
        PrimaryCtaKind::Downloading { progress, label } => {
            let frac = if progress.is_finite() {
                progress.clamp(0.0, 1.0)
            } else {
                0.0
            };
            let text = if label.is_empty() {
                format!("{}%", (frac * 100.0).round() as u32)
            } else {
                label.to_uppercase()
            };
            (
                Some(icons::DOWNLOAD),
                text,
                SpButtonKind::InstallBlue,
                Some(frac),
            )
        }
        PrimaryCtaKind::Running { can_resume } => {
            let text = if *can_resume {
                t!("Resume").to_uppercase()
            } else {
                t!("Playing now").to_uppercase()
            };
            (Some(icons::PLAY), text, SpButtonKind::PlayGreen, None)
        }
        PrimaryCtaKind::SoundtrackBrowse { downloaded } => {
            if *downloaded {
                (
                    Some(icons::FOLDER),
                    t!("Browse files").to_uppercase(),
                    SpButtonKind::Neutral,
                    None,
                )
            } else {
                (
                    Some(icons::STORE),
                    t!("Store Page").to_uppercase(),
                    SpButtonKind::Neutral,
                    None,
                )
            }
        }
    }
}

#[cfg(test)]
fn detail_primary_cta_button(
    ui: &Ui, focus: &mut super::super::focus::Focus, id: Id, rect: Rect, clip: Rect,
    model: &GameDetailModel, style: DetailPaintStyle,
) -> super::super::focus::Hit {
    paint_model_cta(ui, focus, id, rect, clip, model, style, &resolve_primary_cta(model))
}

fn paint_model_cta(
    ui: &Ui, focus: &mut super::super::focus::Focus, id: Id, rect: Rect, clip: Rect,
    model: &GameDetailModel, style: DetailPaintStyle, (icon, label, kind, progress): &CtaPaint,
) -> super::super::focus::Hit {
    if !model.is_soundtrack && matches!(model.primary_cta, PrimaryCtaKind::Play) {
        detail_installed_play_button(ui, focus, id, rect, clip, label, style)
    } else if !model.is_soundtrack && matches!(model.primary_cta, PrimaryCtaKind::Install)
        && style.native_ambient && !style.high_contrast
    {
        detail_native_install_button(ui, focus, id, rect, clip, label, style.scale)
    } else {
        primitives::sp_button(ui, focus, id, rect, clip, *icon, label, *kind, *progress, style.scale)
    }
}


/// The ordinary Odin install CTA keeps its action and hit target. Its focused
/// shell is flat blue with the glyph and label in the leading action slots.
fn detail_native_install_button(
    ui: &Ui, focus: &mut super::super::focus::Focus, id: Id, rect: Rect, clip: Rect,
    label: &str, scale: f32,
) -> super::super::focus::Hit {
    use super::super::focus::{Hit, Place};
    if !primitives::rect_is_finite(rect) {
        return Hit { focused: false, activated: false, glow: 0.0, response: None };
    }
    let s = primitives::sanitize_scale(scale);
    let hit_rect = Rect::from_center_size(rect.center(), vec2(
        rect.width().max(paint::MIN_HIT_TARGET_PX),
        rect.height().max(paint::MIN_HIT_TARGET_PX),
    ));
    let mut hit = focus.item(ui, id, hit_rect, clip, Place::Page);
    hit.response = hit.response.map(|r| r.on_hover_cursor(egui::CursorIcon::PointingHand));
    let p = ui.painter();
    let radius = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    if hit.focused {
        focus.hide_ring();
        p.rect_filled(rect, radius, SpPalette::BLUE_8);
    } else {
        // We have a focused official reference. Keep the established idle face.
        primitives::sp_horizontal_gradient(p, rect, radius, SpPalette::INSTALL_GRADIENT_START,
            SpPalette::INSTALL_GRADIENT_END);
    }

    let p = p.with_clip_rect(rect.intersect(clip).intersect(p.clip_rect()));
    let pad = (18.0 * s).min(rect.width() * 0.14);
    let ico_w = (23.0 * s).min(rect.width() * 0.20);
    let ico_h = (22.0 * s).min(rect.height() * 0.52);
    let logo = Rect::from_min_size(
        pos2(rect.left() + pad, rect.center().y - ico_h * 0.5 - s),
        vec2(ico_w, ico_h),
    );
    let at = |x, y| pos2(logo.left() + x * ico_w, logo.top() + y * ico_h);
    let ink = SpPalette::HIGH_EMPHASIS;
    let line = Stroke::new((3.1 * s).min(ico_w * 0.20).max(1.0), ink);
    p.line_segment([at(0.50, 0.02), at(0.50, 0.55)], line);
    p.line_segment([at(0.24, 0.36), at(0.50, 0.62)], line);
    p.line_segment([at(0.76, 0.36), at(0.50, 0.62)], line);
    for (x0, y0, x1, y1) in [(0.0, 0.68, 0.15, 1.0), (0.85, 0.68, 1.0, 1.0), (0.0, 0.84, 1.0, 1.0)] {
        p.rect_filled(Rect::from_min_max(at(x0, y0), at(x1, y1)), CornerRadius::ZERO, ink);
    }
    let label_x = logo.right() + (18.0 * s).min(rect.width() * 0.12);
    let _ = paint::line(&p, pos2(label_x, rect.center().y), Align2::LEFT_CENTER, label,
        w::font((SpTypography::PLAY_BUTTON - 3.0) * s), ink, (rect.right() - pad - label_x).max(1.0));
    hit
}

const DETAIL_PLAY_IDLE_FACE: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 34);

fn detail_high_contrast(ui: &Ui) -> bool {
    ui.ctx().data(|d| {
        d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
    })
}

/// The installed, non-running Play CTA uses the face of the actual focused state.
/// Keep this treatment local: downloads, Resume, soundtracks and all other
/// Steam-skin buttons still render through the shared primitive unchanged.
fn detail_installed_play_button(
    ui: &Ui, focus: &mut super::super::focus::Focus, id: Id, rect: Rect, clip: Rect,
    label: &str, style: DetailPaintStyle,
) -> super::super::focus::Hit {
    use super::super::focus::{Hit, Place};
    let DetailPaintStyle { scale: s, high_contrast, .. } = style;
    if !primitives::rect_is_finite(rect) {
        return Hit { focused: false, activated: false, glow: 0.0, response: None };
    }
    let hit_rect = Rect::from_center_size(rect.center(), vec2(
        rect.width().max(paint::MIN_HIT_TARGET_PX),
        rect.height().max(paint::MIN_HIT_TARGET_PX),
    ));
    let mut hit = focus.item(ui, id, hit_rect, clip, Place::Page);
    hit.response = hit.response.map(|r| r.on_hover_cursor(egui::CursorIcon::PointingHand));

    let p = ui.painter();
    let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    if hit.focused {
        focus.hide_ring();
    }
    if hit.focused && high_contrast {
        let drop = egui::epaint::Shadow {
            offset: [0, (3.0 * s).clamp(0.0, 127.0) as i8],
            blur: (12.0 * s).clamp(1.0, 255.0) as u8,
            spread: 0,
            color: SpPalette::SHADOW_SUBTLE,
        };
        p.add(drop.as_shape(rect, cr));
    }
    let face = if hit.focused { SpPalette::PLAY_GREEN } else { DETAIL_PLAY_IDLE_FACE };
    p.rect_filled(rect, cr, face);
    if hit.focused && high_contrast {
        // The native focused face is already green; keep added definition in accessibility mode.
        p.rect_stroke(
            rect.expand(1.5 * s), cr,
            Stroke::new((2.0 * s).max(1.5), SpPalette::FOCUS_BG), StrokeKind::Outside,
        );
    }

    // o-40/o-41/o-42: a solid start triangle in a fixed leading slot,
    // never a glyph/text group that shifts when translation width changes.
    let ink = SpPalette::HIGH_EMPHASIS;
    let w = rect.width();
    let pad = (20.0 * s).min(w * 0.14);
    let icon_w = (18.0 * s).min(w * 0.19);
    let icon_h = (20.0 * s).min(rect.height() * 0.46);
    let gap = (19.0 * s).min(w * 0.12);
    let x = rect.left() + pad;
    let y = rect.center().y;
    let label_x = x + icon_w + gap;
    let size = (SpTypography::PLAY_BUTTON - 3.0) * s;
    let mut job = egui::text::LayoutJob::simple(
        label.to_owned(), w::font(size), ink, (rect.right() - pad - label_x).max(1.0),
    );
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    let title = p.layout_job(job);
    let clipped = p.with_clip_rect(rect.intersect(p.clip_rect()));
    clipped.add(egui::Shape::convex_polygon(
        vec![pos2(x, y - icon_h * 0.5), pos2(x + icon_w, y), pos2(x, y + icon_h * 0.5)],
        ink, Stroke::NONE,
    ));
    let title_pos = Align2::LEFT_CENTER.anchor_size(pos2(label_x, y), title.size()).min;
    clipped.galley(title_pos, title, ink);
    hit
}

/// Keep these exact glyph metrics local to the game action strip; the
/// 40px controller toolbar and the AuroraDefault button renderer are separate.
fn detail_icon_button(
    ui: &Ui, focus: &mut super::super::focus::Focus, id: Id, rect: Rect, clip: Rect,
    icon: &str, hint: &str, normal_ink: Color32, style: DetailPaintStyle,
) -> super::super::focus::Hit {
    use super::super::focus::{Hit, Place};
    let DetailPaintStyle { scale: s, high_contrast, .. } = style;
    if !primitives::rect_is_finite(rect) {
        return Hit { focused: false, activated: false, glow: 0.0, response: None };
    }
    let hit_rect = Rect::from_center_size(rect.center(), vec2(
        rect.width().max(paint::MIN_HIT_TARGET_PX),
        rect.height().max(paint::MIN_HIT_TARGET_PX),
    ));
    let mut hit = focus.item(ui, id, hit_rect, clip, Place::Page);
    let p = ui.painter();
    let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    if hit.focused {
        focus.hide_ring();
        let shade = egui::epaint::Shadow {
            offset: [0, (3.0 * s).clamp(0.0, 127.0) as i8],
            blur: (12.0 * s).clamp(1.0, 255.0) as u8,
            spread: 0,
            color: SpPalette::SHADOW_SUBTLE,
        };
        p.add(shade.as_shape(rect, cr));
    }
    p.rect_filled(rect, cr, if hit.focused { SpPalette::FOCUS_BG } else { SpPalette::ICON_BTN_BG });
    if hit.focused && high_contrast {
        p.rect_stroke(rect.expand(1.5 * s), cr,
            Stroke::new((2.0 * s).max(1.5), SpPalette::BLUE_8), StrokeKind::Outside);
    }
    let size = if icon == icons::CONTROLLER { 30.0 } else { 24.0 };
    let ink = if hit.focused { SpPalette::FOCUS_INK } else { normal_ink };
    let clipped = ui.painter().with_clip_rect(ui.clip_rect().intersect(clip).intersect(rect));
    if let Some(mesh) = style.native_rail
        .then(|| detail_solid_icon(icon, rect, s, ink)).flatten()
    {
        clipped.add(egui::Shape::mesh(mesh));
    } else {
        clipped.text(rect.center(), Align2::CENTER_CENTER, icon, w::font(size * s), ink);
    }
    if let Some(response) = hit.response.take() {
        hit.response = Some(response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(hint));
    }
    hit
}

/// Solid silhouettes for the native detail strip only. Holes reveal the
/// real face below (including a translucent idle face), not a painted color.
fn detail_solid_icon(icon: &str, rect: Rect, s: f32, ink: Color32) -> Option<egui::Mesh> {
    use std::sync::OnceLock;
    static PAD: OnceLock<egui::Mesh> = OnceLock::new();
    static GEAR: OnceLock<egui::Mesh> = OnceLock::new();
    let (template, diameter) = match icon {
        icons::CONTROLLER => (PAD.get_or_init(detail_pad_mesh), 25.0),
        icons::GEAR => (GEAR.get_or_init(detail_gear_mesh), 21.6),
        _ => return None,
    };
    let radius = 0.5 * (diameter * s).min(0.62 * rect.width().min(rect.height()));
    if !radius.is_finite() || radius <= 0.0 {
        return None;
    }
    let mut mesh = template.clone();
    for v in &mut mesh.vertices {
        v.pos = rect.center() + v.pos.to_vec2() * radius;
        v.color = ink;
    }
    Some(mesh)
}

fn detail_pad_mesh() -> egui::Mesh {
    // Positive outer contour, with the directional pad and four button
    // apertures cut out. Normalized half-width=1; grips have a central notch.
    let shell = [
        [-0.98, 0.39], [-0.94, 0.09], [-0.83, -0.26], [-0.72, -0.50],
        [-0.57, -0.64], [-0.42, -0.70], [0.42, -0.70], [0.57, -0.64],
        [0.72, -0.50], [0.83, -0.26], [0.94, 0.09], [0.98, 0.39],
        [1.0, 0.58], [0.95, 0.70], [0.85, 0.72], [0.76, 0.68],
        [0.48, 0.39], [0.36, 0.32], [-0.36, 0.32], [-0.48, 0.39],
        [-0.76, 0.68], [-0.85, 0.72], [-0.95, 0.70], [-1.0, 0.58],
    ];
    let cross = [
        [-0.48, -0.40], [-0.37, -0.40], [-0.37, -0.29], [-0.27, -0.29],
        [-0.27, -0.18], [-0.37, -0.18], [-0.37, -0.07], [-0.48, -0.07],
        [-0.48, -0.18], [-0.59, -0.18], [-0.59, -0.29], [-0.48, -0.29],
    ];
    let cutouts = [(0.48, -0.45), (0.63, -0.30), (0.33, -0.30), (0.48, -0.15)]
        .map(|(x, y)| detail_icon_circle::<8>(x, y, 0.068));
    detail_fill_contours(&[&shell, &cross, &cutouts[0], &cutouts[1], &cutouts[2], &cutouts[3]])
}

fn detail_icon_circle<const N: usize>(x: f32, y: f32, radius: f32) -> [[f32; 2]; N] {
    std::array::from_fn(|i| {
        let a = std::f32::consts::TAU * i as f32 / N as f32;
        let (sin, cos) = a.sin_cos();
        [x + radius * cos, y + radius * sin]
    })
}

fn detail_gear_mesh() -> egui::Mesh {
    let shell: [[f32; 2]; 32] = std::array::from_fn(|i| {
        let (offset, radius) = [(-22.5, 0.78), (-10.0, 1.0), (10.0, 1.0), (22.0, 0.78)][i % 4];
        let a = (i / 4) as f32 * std::f32::consts::FRAC_PI_4 + offset * std::f32::consts::PI / 180.0;
        let (sin, cos) = a.sin_cos();
        [radius * cos, radius * sin]
    });
    let hub = detail_icon_circle::<16>(0.0, 0.0, 0.34);
    detail_fill_contours(&[&shell, &hub])
}

/// Tessellate these fixed, non-crossing contours once. The horizontal
/// sweeps pair edges by even/odd fill so idle icons need no opaque backing.
/// Frame paints only translate and tint the resulting mesh.
fn detail_fill_contours(contours: &[&[[f32; 2]]]) -> egui::Mesh {
    let mut rows: Vec<f32> = contours.iter().flat_map(|path| path.iter().map(|pt| pt[1])).collect();
    rows.sort_by(f32::total_cmp);
    rows.dedup_by(|a, b| (*a - *b).abs() < 1e-5);
    let mut mesh = egui::Mesh::default();
    let mut spans = Vec::new();
    for row in rows.windows(2) {
        let (y0, y1) = (row[0], row[1]);
        let mid = (y0 + y1) * 0.5;
        spans.clear();
        for path in contours {
            for (a, b) in path.iter().zip(path.iter().cycle().skip(1)) {
                if mid <= a[1].min(b[1]) || mid >= a[1].max(b[1]) {
                    continue;
                }
                let x_at = |y| a[0] + (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1]);
                spans.push((x_at(mid), x_at(y0), x_at(y1)));
            }
        }
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        for pair in spans.chunks_exact(2) {
            let [left, right] = [pair[0], pair[1]];
            let i = mesh.vertices.len() as u32;
            for (x, y) in [(left.1, y0), (right.1, y0), (left.2, y1), (right.2, y1)] {
                mesh.colored_vertex(pos2(x, y), Color32::WHITE);
            }
            mesh.add_triangle(i, i + 1, i + 2);
            mesh.add_triangle(i + 1, i + 3, i + 2);
        }
    }
    mesh
}

/// Place publisher art in its own per-app slot without relocating fallback text.
fn detail_logo_slot(
    layout: &GameDetailHeroLayout, anchor: Option<LibraryLogoAnchor>, local_override: bool,
) -> (Rect, Align2) {
    use LibraryLogoAnchor::*;
    let anchor = if local_override { BottomLeft } else { anchor.unwrap_or(BottomLeft) };
    if anchor == BottomLeft {
        return (layout.logo_rect, Align2::LEFT_BOTTOM);
    }
    let band = layout.logo_band;
    let size = layout.logo_rect.size();
    let x = band.center().x - size.x * 0.5;
    let (y, alignment) = match anchor {
        CenterTop => (band.top(), Align2::CENTER_TOP),
        CenterCenter => (band.center().y - size.y * 0.5, Align2::CENTER_CENTER),
        CenterBottom => (band.bottom() - size.y, Align2::CENTER_BOTTOM),
        BottomLeft => unreachable!("handled above"),
    };
    (Rect::from_min_size(pos2(x, y), size), alignment)
}

const DETAIL_BODY_WASH_COLUMNS: usize = 6;
type DetailWash = [Color32; DETAIL_BODY_WASH_COLUMNS];

#[derive(Default)]
struct DetailBodyMaterial {
    caption_below_cover: bool,
    texture: Option<egui::load::SizedTexture>,
    wash: Option<DetailWash>,
}

fn paint_hero_banner(
    ui: &Ui, layout: &GameDetailHeroLayout, model: &GameDetailModel,
    logo_anchor: Option<LibraryLogoAnchor>, behind_gear: bool, page_clip: Rect, style: DetailPaintStyle,
) -> DetailBodyMaterial {
    let DetailPaintStyle { scale: s, high_contrast, .. } = style;
    let hero_rect = layout.hero_rect;
    if !primitives::rect_is_finite(hero_rect) {
        return DetailBodyMaterial::default();
    }

    let hero_url = crate::builtin::library::game_art_hero(model.app_id);
    let header_url = art::header(model.app_id);
    let hero_ready = w::paint_cover(ui, hero_rect, &hero_url, CornerRadius::ZERO);
    let backdrop = if hero_ready {
        Some(hero_url.as_str())
    } else if w::image_state(ui, &hero_url) == w::ImageState::Missing
        && w::paint_cover(ui, hero_rect, &header_url, CornerRadius::ZERO)
    {
        Some(header_url.as_str())
    } else {
        None
    };
    let hero_visible = hero_rect.intersect(ui.clip_rect()).is_positive();
    let body_visible = detail_ambient_band(hero_rect, style).intersect(page_clip).is_positive();
    let wants_underlay = !model.is_soundtrack && !high_contrast && (hero_visible || body_visible);
    // The detail page and its Gear overlay share one bounded async variant of
    // the artwork that actually drew. Use the real soft texture when ready.
    let soft_hero = (wants_underlay || (behind_gear && hero_visible))
        .then(|| backdrop.and_then(|url| detail_soft_art_texture(ui, hero_rect, url, false)))
        .flatten();
    if behind_gear && let Some(art) = soft_hero {
        paint_detail_art(ui, hero_rect, art, None);
    }
    super::chrome::remember_detail_backdrop(ui, model.app_id, hero_rect, backdrop.map(str::to_owned));
    if backdrop.is_none() {
        primitives::sp_vertical_gradient(
            ui.painter(),
            hero_rect,
            SpPalette::GREYNEUTRAL_6,
            SpPalette::GREYNEUTRAL_2,
        );
    }

    // Layer 1: artwork-only top veil behind the transparent chrome.
    paint_detail_top_veil(ui.painter(), layout, style, &hero_url, hero_ready, behind_gear);

    let underlay = if wants_underlay { soft_hero } else { None };
    let wash = if style.native_ambient && body_visible && !behind_gear && !high_contrast {
        if !hero_ready {
            // A previously drawn page/artwork cannot color a pending or missing Hero.
            ui.ctx().data_mut(|data| data.remove::<DetailWashCache>(detail_wash_cache_id()));
            None
        } else if underlay.is_none() {
            ready_detail_wash(ui, model.app_id, hero_rect, &hero_url)
        } else {
            None
        }
    } else {
        None
    };
    // Protect the real art/body seam as soon as sharp Hero art is ready.
    // The optional ambient decode may be slow, unsupported, or local-only.
    // Neither it nor a cropped fallback header determines sharp Hero opacity.
    let native_edge = hero_ready && !model.is_soundtrack && !high_contrast;
    let (edge, shade) = detail_hero_edge_shade(hero_rect, native_edge);
    primitives::sp_vertical_gradient(ui.painter(), edge, Color32::TRANSPARENT, shade);

    // Existing user artwork and a missing product logo retain the local left-bottom preference.
    let logo_url = crate::builtin::library::game_art_logo(model.app_id);
    let local_override = logo_url.starts_with("file://") || hero_url.starts_with("file://");
    let (slot, align) = detail_logo_slot(layout, logo_anchor, local_override);
    let blurred_logo = behind_gear && w::image_state(ui, &logo_url) == w::ImageState::Ready
        && detail_soft_art_texture(ui, slot, &logo_url, true)
            .is_some_and(|art| paint_detail_art(ui, slot, art, Some(align)));
    let missing_logo = !blurred_logo && !w::paint_contain(ui, slot, &logo_url, align);
    if missing_logo && show_detail_title_fallback(backdrop.is_some(), &model.name) {
        paint_hero_title(ui.painter(), layout.logo_rect, &model.name, s);
    }
    DetailBodyMaterial { texture: underlay, wash,
        caption_below_cover: missing_logo && backdrop.is_some() && !model.name.trim().is_empty() }
}


/// Calibrate the existing 75pt reference veil only over the real native Hero.
/// Do not rescale the artwork, recolor the viewport, or change the fallback,
/// focus/readability overlay, and modal paths.
fn paint_detail_top_veil(
    p: &Painter, layout: &GameDetailHeroLayout, style: DetailPaintStyle,
    hero_url: &str, hero_ready: bool, behind_gear: bool,
) {
    let mut rect = layout.top_gradient_rect;
    if style.native_ambient && !style.high_contrast && hero_ready && !behind_gear
        && !hero_url.starts_with("file://")
        && primitives::rect_is_finite(rect) && primitives::rect_is_finite(layout.hero_rect)
    {
        // Match the local 1.9/1.8 reference calibration without moving the Hero
        // seam or depending on a fixed pixel coordinate or a game's colors.
        rect.max.y = (rect.top() + rect.height() * (19.0 / 18.0)).min(layout.hero_rect.bottom());
    }
    primitives::sp_vertical_gradient(p, rect, SpPalette::BAR_TRANSLUCENT_BG, Color32::TRANSPARENT);
}

/// The native reference retains the scenery down to the artwork/body seam.
fn detail_hero_edge_shade(hero: Rect, native_edge: bool) -> (Rect, Color32) {
    let start = if native_edge { 0.84 } else { 0.42 };
    let shade = if native_edge {
        Color32::from_black_alpha(38)
    } else {
        SpPalette::GREYNEUTRAL_2
    };
    (Rect::from_min_max(pos2(hero.left(), hero.top() + hero.height() * start), hero.max), shade)
}

fn detail_hero_cover_uv(art: egui::load::SizedTexture, rect: Rect) -> Option<Rect> {
    detail_cover_uv(art.size, rect)
}

fn detail_cover_uv(image: egui::Vec2, rect: Rect) -> Option<Rect> {
    if !primitives::rect_is_finite(rect) || !image.x.is_finite() || !image.y.is_finite()
        || image.x <= 0.0 || image.y <= 0.0
    {
        return None;
    }
    let fit = rect.size() / image;
    let uv = rect.size() / (image * fit.x.max(fit.y));
    Some(Rect::from_center_size(pos2(0.5, 0.5), uv))
}

fn detail_ambient_band(hero: Rect, style: DetailPaintStyle) -> Rect {
    let height = if style.native_ambient { 330.0 } else { 222.0 };
    Rect::from_min_size(pos2(hero.left(), hero.bottom()), vec2(hero.width(), height * style.scale))
}

#[derive(Clone)]
struct DetailWashCache {
    app: AppId,
    uri: String,
    aspect_bucket: u32,
    wash: DetailWash,
}

fn detail_wash_cache_id() -> Id {
    Id::unique("sp-detail-current-body-wash")
}

/// One viewport-local value. The URI must be exactly the sized source used
/// for the sharp Hero; never start a new decode when CPU pixels are gone.
fn ready_detail_wash(ui: &Ui, app: AppId, hero: Rect, hero_url: &str) -> Option<DetailWash> {
    let uri = w::sized_url(hero_url, hero.size() * ui.ctx().pixels_per_point(), true);
    if uri == hero_url { return None; }
    detail_cached_wash(ui.ctx(), app, hero, &uri, || {
        crate::sized_images::with_existing_sized_image(&uri, |image| detail_sample_wash(image, hero)).flatten()
    })
}

fn detail_cached_wash(
    ctx: &egui::Context, app: AppId, hero: Rect, uri: &str, sample: impl FnOnce() -> Option<DetailWash>,
) -> Option<DetailWash> {
    if !primitives::rect_is_finite(hero) { return None; }
    let aspect = hero.width() / hero.height();
    if !aspect.is_finite() || aspect <= 0.0 { return None; }
    let aspect_bucket = (aspect * 4096.0).round() as u32;
    let slot = detail_wash_cache_id();
    if let Some(wash) = ctx.data_mut(|data| {
        let old = data.get_temp::<DetailWashCache>(slot)?;
        if old.app == app && old.uri == uri && old.aspect_bucket == aspect_bucket {
            Some(old.wash)
        } else {
            data.remove::<DetailWashCache>(slot);
            None
        }
    }) { return Some(wash); }
    let wash = sample()?;
    ctx.data_mut(|data| data.insert_temp(slot, DetailWashCache { app, uri: uri.to_owned(), aspect_bucket, wash }));
    Some(wash)
}

/// Six overlapping means across the lower visible crop. Sample a bounded
/// grid (<=288 pixels total) of the existing raster, not a picture or copied
/// capture. Transparent placeholders do not contribute a false color.
fn detail_sample_wash(image: &egui::ColorImage, hero: Rect) -> Option<DetailWash> {
    let [width, height] = image.size;
    if width == 0 || height == 0 || width.checked_mul(height)? != image.pixels.len() {
        return None;
    }
    let uv = detail_cover_uv(vec2(width as f32, height as f32), hero)?;
    let mut wash = [Color32::TRANSPARENT; DETAIL_BODY_WASH_COLUMNS];
    for (i, color) in wash.iter_mut().enumerate() {
        let center = i as f32 / (DETAIL_BODY_WASH_COLUMNS - 1) as f32;
        let left = (center - 0.22).max(0.0);
        let right = (center + 0.22).min(1.0);
        let mut channels = [0u32; 3];
        let mut count = 0;
        for iy in 0..6 {
            let fy = 0.54 + ((iy as f32 + 0.5) / 6.0) * 0.44;
            let y = ((uv.top() + uv.height() * fy).clamp(0.0, 1.0) * (height - 1) as f32).round() as usize;
            for ix in 0..8 {
                let fx = left + (right - left) * (ix as f32 + 0.5) / 8.0;
                let x = ((uv.left() + uv.width() * fx).clamp(0.0, 1.0) * (width - 1) as f32).round() as usize;
                let pixel = image.pixels[y * width + x];
                if pixel.a() < 192 { continue; }
                let [r, g, b, _] = pixel.to_srgba_unmultiplied();
                channels[0] += u32::from(r);
                channels[1] += u32::from(g);
                channels[2] += u32::from(b);
                count += 1;
            }
        }
        if count == 0 { return None; }
        let [r, g, b] = channels.map(|v| ((v + count / 2) / count) as u8);
        *color = Color32::from_rgb(r, g, b);
    }
    Some(wash)
}

fn paint_detail_body_material(
    p: &Painter, hero: Rect, page_clip: Rect, body: DetailBodyMaterial, style: DetailPaintStyle,
) {
    if let Some(art) = body.texture {
        paint_detail_art_underlay(p, hero, page_clip, art, style);
        return;
    }
    if !style.native_ambient || style.high_contrast { return; }
    let Some(wash) = body.wash else { return; };
    let band = detail_ambient_band(hero, style);
    let clip = band.intersect(page_clip).intersect(p.clip_rect());
    if !clip.is_positive() { return; }
    let mut mesh = egui::Mesh::default();
    let rows = [(0.0, 65), (0.42, 54), (0.84, 38), (1.0, 0)];
    for (fy, alpha) in rows {
        let y = band.top() + fy * band.height();
        for (i, color) in wash.iter().enumerate() {
            let x = band.left() + i as f32 / (DETAIL_BODY_WASH_COLUMNS - 1) as f32 * band.width();
            mesh.colored_vertex(pos2(x, y), Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha));
        }
    }
    let stride = DETAIL_BODY_WASH_COLUMNS as u32;
    for y in 0..rows.len() as u32 - 1 {
        for x in 0..stride - 1 {
            let left = y * stride + x;
            let below = left + stride;
            mesh.add_triangle(left, left + 1, below);
            mesh.add_triangle(left + 1, below + 1, below);
        }
    }
    p.with_clip_rect(clip).add(egui::Shape::mesh(mesh));
}

/// Ambient color behind the action/tabs, not a second copy of the visible hero.
/// The same bounded real artwork supplies a longer color field on Odin; no
/// new decode, full-screen fill, interaction or user/account data is needed.
fn paint_detail_art_underlay(
    p: &Painter, hero: Rect, clip: Rect, art: egui::load::SizedTexture, style: DetailPaintStyle,
) {
    let Some(uv) = detail_hero_cover_uv(art, hero) else { return; };
    let band = detail_ambient_band(hero, style);
    let h = band.height();
    let clipped = band.intersect(clip).intersect(p.clip_rect());
    if !clipped.is_positive() { return; }
    let stops: &[(f32, u8)] = if style.native_ambient {
        &[(0.0, 76), (0.42, 64), (0.84, 42), (1.0, 0)]
    } else {
        &[(0.0, 76), (0.42, 56), (1.0, 0)]
    };
    let mut mesh = egui::Mesh::with_texture(art.id);
    for &(t, opacity) in stops {
        let py = band.top() + t * h;
        let sy = uv.bottom() - 0.44 * uv.height() * t;
        let color = Color32::WHITE.gamma_multiply(opacity as f32 / 255.0);
        for (x, sx) in [(band.left(), uv.left()), (band.right(), uv.right())] {
            mesh.vertices.push(egui::epaint::Vertex { pos: pos2(x, py), uv: pos2(sx, sy), color });
        }
    }
    for row in 0..stops.len() as u32 - 1 {
        let i = 2 * row;
        mesh.add_triangle(i, i + 1, i + 2);
        mesh.add_triangle(i + 1, i + 3, i + 2);
    }
    p.with_clip_rect(clipped).add(egui::Shape::mesh(mesh));
}

fn detail_gear_art_uri(url: &str, size: egui::Vec2, pixels_per_point: f32) -> Option<String> {
    if !size.x.is_finite() || !size.y.is_finite() || size.x <= 0.0 || size.y <= 0.0
        || !pixels_per_point.is_finite() || pixels_per_point <= 0.0 {
        return None;
    }
    let px = size * pixels_per_point;
    let px = (px * (512.0 / px.x.max(px.y)).min(0.3)).max(vec2(16.0, 16.0));
    let mut uri = w::sized_url(url, px, false);
    if uri == url { return None; } // Local/animated or unsupported formats retain regular art.
    uri.push_str(w::BLUR_SUFFIX);
    Some(uri)
}

fn detail_gear_art_shape(
    art: egui::load::SizedTexture, rect: Rect, contain: Option<Align2>,
) -> Option<egui::Shape> {
    let cover_uv = detail_hero_cover_uv(art, rect)?;
    let (rect, uv) = if let Some(align) = contain {
        let fit = rect.size() / art.size;
        let full_uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
        (align.align_size_within_rect(art.size * fit.x.min(fit.y), rect), full_uv)
    } else {
        (rect, cover_uv)
    };
    Some(egui::Shape::image(art.id, rect, uv, Color32::WHITE))
}

fn detail_soft_art_texture(
    ui: &Ui, rect: Rect, url: &str, is_logo: bool,
) -> Option<egui::load::SizedTexture> {
    let uri = detail_gear_art_uri(url, rect.size(), ui.ctx().pixels_per_point())?;
    // Share one cached backdrop between detail/gear and a separate logo
    // variant; browsing many games must not pin one texture per app.
    let slot = Id::unique(("sp-detail-gear-soft-art", is_logo));
    let old = ui.ctx().data_mut(|data| {
        let previous = data.get_temp::<String>(slot);
        if previous.as_deref() == Some(uri.as_str()) { return None; }
        data.insert_temp(slot, uri.clone());
        previous
    });
    if let Some(old) = old {
        ui.ctx().forget_image(&old);
    }
    match ui.ctx().try_load_texture(&uri, egui::TextureOptions::LINEAR, egui::load::SizeHint::default()) {
        Ok(egui::load::TexturePoll::Ready { texture }) => Some(texture),
        _ => None,
    }
}

fn paint_detail_art(ui: &Ui, rect: Rect, art: egui::load::SizedTexture, contain: Option<Align2>) -> bool {
    let Some(shape) = detail_gear_art_shape(art, rect, contain) else { return false; };
    ui.painter().with_clip_rect(rect.intersect(ui.clip_rect())).add(shape);
    true
}

/// Anchor the measured galley, not a one-line font estimate: a wrapped
/// title must remain in the same bottom-left safe area as transparent artwork.
fn show_detail_title_fallback(has_cover: bool, name: &str) -> bool {
    !has_cover && !name.trim().is_empty()
}

fn paint_hero_title(p: &Painter, safe: Rect, title: &str, s: f32) -> Rect {
    let size = (SpTypography::PAGE_TITLE * 1.85 * s).clamp(24.0 * s, 44.0 * s);
    let ink = SpPalette::HIGH_EMPHASIS;
    if !safe.is_positive() { return Rect::from_min_size(safe.min, egui::Vec2::ZERO); }
    let shape_title = |size: f32, rows: usize| {
        let mut job = egui::text::LayoutJob::simple(title.to_owned(), w::font_bold(size), ink, safe.width());
        job.wrap.max_rows = rows;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        p.layout_job(job)
    };
    let mut galley = shape_title(size, 2);
    // A short hero can have width for only part of a second line. Re-shape
    // rather than clipping off the first line of the name above its safe area.
    if galley.size().y > safe.height() {
        galley = shape_title(size, 1);
        if galley.size().y > safe.height() {
            let fitted = (size * safe.height() / galley.size().y).min(size);
            galley = shape_title(fitted.max(1.0), 1);
        }
    }
    let bounds = Align2::LEFT_BOTTOM.anchor_size(safe.left_bottom(), galley.size());
    p.with_clip_rect(safe.intersect(p.clip_rect())).galley(bounds.min, galley, ink);
    bounds.intersect(safe)
}

/// The localization is for display only; never match the localized Cloud
/// text or infer synchronization success from the presence of an install.
pub(crate) fn detail_cloud_needs_attention(syncing: bool, conflict: bool, online: bool) -> bool {
    syncing || conflict || !online
}


/// The native zh-CN rail omits the year only when it is the same UTC
/// calendar year. Preserve the established full date for older history and
/// all other locales; future/unknown history follows the existing fallback.
fn detail_last_played_date(
    unix: u64, native: bool, now: Option<u64>, simplified_chinese: bool,
) -> Option<String> {
    let now = now.filter(|&now| native && unix > 0 && unix <= now)?;
    if simplified_chinese {
        let (year, month, day) = ui::calendar_date(unix);
        if year == ui::calendar_date(now).0 {
            return Some(format!("{month}月{day}日"));
        }
    }
    Some(ui::date(unix))
}

fn detail_last_played_label(native: bool, simplified_chinese: bool) -> &'static str {
    if native && simplified_chinese { "最后运行日期" } else { t!("Last played") }
}

fn detail_metadata_entries(
    model: &GameDetailModel, native_rail: bool, now_unix: Option<u64>,
) -> Vec<(String, String, Option<f32>)> {
    let mut entries = Vec::with_capacity(4);
    if model.is_soundtrack {
        entries.push((
            t!("Soundtracks").to_uppercase(),
            if model.developer_publisher.is_empty() {
                t!("Details").to_string()
            } else {
                model.developer_publisher.clone()
            },
            None,
        ));
    } else {
        if !model.cloud_status.is_empty() && (!native_rail || model.cloud_requires_attention) {
            entries.push((
                t!("Steam Cloud").to_uppercase(),
                model.cloud_status.clone(),
                None,
            ));
        }
        let zh = i18n::language() == i18n::Lang::SimplifiedChinese;
        let date = model.last_played_unix.and_then(|ts| detail_last_played_date(ts, native_rail, now_unix, zh));
        if let Some(last) = date.or_else(|| (!model.last_played.is_empty()).then(|| model.last_played.clone())) {
            entries.push((detail_last_played_label(native_rail, zh).to_uppercase(), last, None));
        }
        if !model.play_time.is_empty() {
            entries.push((
                t!("Play time").to_uppercase(),
                model.play_time.clone(),
                None,
            ));
        }
        if let Some((unlocked, fraction)) = inline_achievement_progress(model.achievements_unlocked, model.achievements_total) {
            entries.push((
                t!("Achievements").to_uppercase(),
                format!("{unlocked}/{}", model.achievements_total),
                Some(fraction),
            ));
        }
    }

    entries
}

#[cfg(test)]
fn paint_inline_metadata(
    p: &Painter, stats_rect: Rect, model: &GameDetailModel, style: DetailPaintStyle, now_unix: Option<u64>,
) {
    let facts = detail_metadata_entries(model, style.native_rail, now_unix);
    paint_detail_facts(p, stats_rect, &facts, style);
}

fn paint_detail_facts(p: &Painter, stats_rect: Rect, entries: &[FactPaint], style: DetailPaintStyle) {
    let DetailPaintStyle { scale: s, native_rail, high_contrast, .. } = style;
    if !primitives::rect_is_finite(stats_rect) || stats_rect.width() < 60.0 * s {
        return;
    }
    if !stats_rect.intersect(p.clip_rect()).is_positive() { return; }
    if entries.is_empty() { return; }

    // dsh44 detail.{default,manage-focus}: real history labels are
    // 12px/700 at 70% white; values are 16px/500 white. Use local UI
    // scale, not the capture DPR, and preserve high-contrast/legacy styles.
    let (label_font, value_font, label_ink, value_ink) = match (native_rail, high_contrast) {
        (true, false) => (
            w::font_bold(SpTypography::FIELD_DESC * s),
            w::font_medium(SpTypography::FIELD_LABEL * s),
            Color32::from_rgba_unmultiplied_const(255, 255, 255, 179),
            SpPalette::HIGH_EMPHASIS,
        ),
        (true, true) => (
            w::font_bold(13.5 * s),
            w::font_semibold(17.0 * s),
            SpPalette::GREYNEUTRAL_12,
            SpPalette::HIGH_EMPHASIS,
        ),
        (false, _) => (
            w::font_bold(SpTypography::FIELD_DESC * s),
            w::font_semibold(SpTypography::ACTIVITY_META * s),
            SpPalette::GREYNEUTRAL_11,
            SpPalette::FIELD_LABEL,
        ),
    };
    let col_gap = STATS_GAP_PX * s;
    let label_y = stats_rect.center().y - (if native_rail { 13.0 } else { 9.0 }) * s;
    let value_y = stats_rect.center().y + 10.0 * s;
    let clipped = p.with_clip_rect(stats_rect.intersect(p.clip_rect()));

    let mut x = stats_rect.left();
    for (i, (label, value, progress)) in entries.iter().enumerate() {
        let remaining = stats_rect.right() - x;
        if remaining < 56.0 * s {
            break;
        }
        let lw = paint::text_width(p, label, label_font.clone());
        let vw = paint::text_width(p, value, value_font.clone());
        // Before painting a long status/date, reserve readable slots for all
        // following facts, including when play time is absent. Never fabricate a
        // positive column when the strip cannot actually fit another one.
        let following = entries.len() - i - 1;
        let hi = inline_metadata_cap(remaining, following, col_gap, s);
        let lo = (64.0 * s).min(hi);
        let desired = if progress.is_some() { vw.ceil() + 72.0 * s + 1.0 } else { vw };
        let col_w = lw.max(desired).clamp(lo, hi);
        // Bound the glyph ink to its own fact; a fractional wrap width can
        // round up in the galley cache even when the strip's clip is exact.
        let column = Rect::from_min_max(pos2(x, stats_rect.top()), pos2(x + col_w, stats_rect.bottom()));
        let fact_painter = clipped.with_clip_rect(column.intersect(clipped.clip_rect()));
        let meter = progress.and_then(|frac| inline_progress_columns(vw, col_w, s)
            .map(|(value_w, track_w)| (frac, value_w, track_w)));

        let _ = paint::line(
            &fact_painter,
            pos2(x, label_y),
            Align2::LEFT_CENTER,
            label,
            label_font.clone(),
            label_ink,
            col_w,
        );
        let _ = paint::line(
            &fact_painter,
            pos2(x, value_y),
            Align2::LEFT_CENTER,
            value,
            value_font.clone(),
            value_ink,
            meter.map_or(col_w, |(_, value_w, _)| value_w),
        );
        if let Some((frac, _, track_w)) = meter {
            let h = (4.0 * s).min(stats_rect.height() * 0.25);
            let track = Rect::from_min_size(pos2(x + col_w - track_w, value_y - h * 0.5), vec2(track_w, h));
            let round = primitives::corner_radius(h * 0.5);
            clipped.rect_filled(track, round, SpPalette::GREYNEUTRAL_8);
            if frac > 0.0 {
                let fill = Rect::from_min_size(track.min, vec2(track.width() * frac, h));
                let color = if frac >= 1.0 { SpPalette::PLAY_GREEN } else { SpPalette::BLUE_8 };
                clipped.rect_filled(fill, primitives::corner_radius(h.min(fill.width()) * 0.5), color);
            }
        }
        x += col_w + col_gap;
    }
}

fn inline_metadata_cap(remaining: f32, following: usize, gap: f32, scale: f32) -> f32 {
    let min_column = 56.0 * scale;
    let fit = ((remaining - min_column).max(0.0) / (min_column + gap)).floor() as usize;
    let reserved = following.min(fit) as f32 * (min_column + gap);
    (remaining - reserved).max(0.0).min(180.0 * scale)
}

/// Unknown / absent achievements are not modeled as a zero-percent bar.
fn inline_achievement_progress(unlocked: usize, total: usize) -> Option<(usize, f32)> {
    if total == 0 {
        return None;
    }
    let unlocked = unlocked.min(total);
    Some((unlocked, unlocked as f32 / total as f32))
}

/// Keep the count readable first. If the current column can't fit both,
/// leave the existing count-only presentation instead of clipping the bar.
fn inline_progress_columns(value_width: f32, column_width: f32, s: f32) -> Option<(f32, f32)> {
    if !value_width.is_finite() || !column_width.is_finite() || !s.is_finite()
        || value_width < 0.0 || column_width <= 0.0 || s <= 0.0
    {
        return None;
    }
    let value_w = value_width.ceil() + 1.0;
    let track_w = (column_width - value_w - 8.0 * s).min(64.0 * s);
    (track_w >= 32.0 * s).then_some((value_w, track_w))
}

// ---------- Lower 4 Tab Content Renderers ----------

fn paint_notice_box(p: &Painter, left: f32, top: f32, width: f32, text: &str, s: f32) -> f32 {
    let h = 76.0 * s;
    let rect = Rect::from_min_size(pos2(left, top), vec2(width, h));
    let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    p.rect_filled(rect, cr, SpPalette::GREYNEUTRAL_6.gamma_multiply(0.55));
    p.rect_stroke(
        rect,
        cr,
        Stroke::new(1.0, SpPalette::GREYNEUTRAL_8.gamma_multiply(0.45)),
        StrokeKind::Inside,
    );
    let _ = paint::line(
        p,
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        w::font(SpTypography::ACTIVITY_META * s),
        SpPalette::GREYNEUTRAL_11,
        (width - 32.0 * s).max(1.0),
    );
    h
}

// The body keeps its natural scroll origin even when the tab strip is pinned.
// Never register a second tab hit target or add the pin distance to content height.
fn gap2_strip_and_clip(flow: Rect, clip: Rect, view: Rect, enabled: bool) -> (Rect, Rect) {
    if !enabled || flow.top() >= view.top() { return (flow, clip); }
    let pinned = flow.translate(vec2(0.0, view.top() - flow.top()));
    let body = Rect::from_min_max(pos2(clip.left(), clip.top().max(pinned.bottom())), clip.max);
    (pinned, body)
}

fn gap2_community_tile(area: Rect, index: usize, scale: f32) -> Rect {
    let gap = 10.0 * scale;
    let w = ((area.width() - 2.0 * gap) / 3.0).max(1.0);
    let h = w * (9.0 / 16.0) + 36.0 * scale;
    Rect::from_min_size(pos2(area.left() + (index % 3) as f32 * (w + gap),
        area.top() + (index / 3) as f32 * (h + gap)), vec2(w, h))
}

// The media card registers the same semantic ID as the legacy row. Download
// art only when visible. Missing/network-failed art gets a neutral icon, never
// a borrowed image. Pointer, D-pad and scrolling all share this one rectangle.
#[allow(clippy::too_many_arguments)]
fn gap2_card(bp: &mut BigPicture, ui: &Ui, rect: Rect, clip: Rect, id: Id, title: &str,
    subtitle: Option<&str>, icon: &str, image: Option<&str>, s: f32) -> bool {
    use super::super::focus::Place;
    let hit = bp.focus.item(ui, id, rect, clip, Place::Page);
    if hit.focused { bp.focus.hide_ring(); }
    if !rect.intersects(clip) { return hit.activated; }
    let pad = 10.0 * s;
    let footer = if subtitle.is_some() { 54.0 } else { 36.0 } * s;
    let split = (rect.bottom() - footer).max(rect.top());
    let visual = Rect::from_min_max(rect.min, pos2(rect.right(), split));
    let p = ui.painter().with_clip_rect(clip.intersect(rect));
    let radius = primitives::corner_radius(2.0 * s);
    let (face, ink) = if hit.focused {
        (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
    } else { (SpPalette::GREYNEUTRAL_6, SpPalette::HIGH_EMPHASIS) };
    p.rect_filled(rect, radius, face);
    if visual.intersects(clip) {
        p.rect_filled(visual, radius, Color32::from_rgb(27, 33, 40));
        if !image.is_some_and(|url| w::paint_cover(ui, visual, url, radius)) {
            p.text(visual.center(), Align2::CENTER_CENTER, icon, w::font(32.0 * s), SpPalette::GREYNEUTRAL_11);
        }
    }
    // Fit the horizontal intersection only. Scrolling vertically must not
    // pin the caption to the viewport or slide it out of its metadata band.
    let visible = p.clip_rect().intersect(rect);
    let left = (rect.left() + pad).max(visible.left());
    let right = (rect.right() - pad).min(visible.right());
    if right > left {
        paint::line(&p, pos2(left, split + 17.0*s), Align2::LEFT_CENTER,
            title, w::font_semibold(16.0*s), ink, right - left);
        if let Some(text) = subtitle {
            paint::line(&p, pos2(left, split + 38.0*s), Align2::LEFT_CENTER,
                text, w::font(13.0*s), ink, right - left);
        }
    }
    if hit.focused {
        p.rect_stroke(rect, radius, Stroke::new(2.0*s, SpPalette::FOCUS_BG), StrokeKind::Inside);
    }
    hit.activated
}

fn draw_photo_meta_row(
    ui: &Ui, row: Rect, clip: Rect, label: &str, value: &str, asset: Option<&str>, s: f32,
) {
    let p = ui.painter().with_clip_rect(clip.intersect(row));
    let Some(url) = asset.filter(|_| row.width() >= 136.0 * s) else {
        primitives::sp_row_info(&p, row, label, value, s);
        return;
    };
    let side = (28.0 * s).min(row.height() - 4.0 * s);
    if side <= 0.0 {
        primitives::sp_row_info(&p, row, label, value, s);
        return;
    }
    let art = Rect::from_center_size(
        pos2(row.left() + 14.0 * s + side * 0.5, row.center().y),
        vec2(side, side),
    );
    if clip.contains_rect(art) {
        // The ordinary cache keeps the asset key bound to the hash/URL. A
        // missing or evicted image never gets another user's art.
        w::paint_cover(ui, art, url, primitives::corner_radius(3.0 * s));
    }
    let text = Rect::from_min_max(pos2(row.left() + side + 8.0 * s, row.top()), row.max);
    p.line_segment(
        [row.left_bottom(), text.left_bottom()],
        Stroke::new(s.max(1.0), SpPalette::FIELD_SEPARATOR),
    );
    primitives::sp_row_info(&p, text, label, value, s);
}

// dsh44 library.detail.default and scrolled1: the Friends block uses
// a normal-case 18px medium white heading, not the generic 12px small
// uppercase section label. Preserve the existing row/scroll extent.
fn paint_detail_friends_heading(p: &Painter, rect: Rect, title: &str, s: f32, stock: bool) {
    if stock && primitives::rect_is_finite(rect) && rect.is_positive() {
        let p = p.with_clip_rect(rect.intersect(p.clip_rect()));
        paint::line(&p, rect.left_center(), Align2::LEFT_CENTER, title,
            w::font_medium(18.0 * s), SpPalette::HIGH_EMPHASIS, rect.width());
    } else {
        primitives::sp_section_header(p, rect, title, s);
    }
}

fn draw_activity_tab(
    bp: &mut BigPicture,
    ui: &Ui,
    area: Rect,
    clip: Rect,
    model: &GameDetailModel,
    s: f32,
    gap2: bool,
    stock_friends_heading: bool,
) -> (f32, Option<GameDetailAction>) {
    let left = area.left();
    let width = area.width();
    let mut y = area.top();
    let mut action = None;
    let header_h = 28.0 * s;
    let row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s);
    let sub_row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT + 16.0, s);

    if model.is_soundtrack {
        y += paint_notice_box(
            ui.painter(),
            left,
            y,
            width,
            t!("Soundtracks are downloaded in Steam. Aurora only browses their files."),
            s,
        ) + 12.0 * s;
        return (y - area.top(), None);
    }

    // The gap14 activity states came from a real demo's detail tab, not the community news reader.
    // Without a known full-game relationship, keep the prior activity layout unchanged.
    let demo_unit = (gap2 && model.full_game.is_some() && s.is_finite() && s > 0.0)
        .then_some(s * 0.55);
    if let (Some((parent, name)), Some(u)) = (&model.full_game, demo_unit) {
        let (h, open) = super::gap14::full_game(bp, ui, area, clip, model.app_id, *parent, name, u);
        y += h + 28.0*u;
        if open { action = Some(GameDetailAction::OpenFullGameStore); }
    }

    // Friends playing section.
    if !model.friends_playing.is_empty() {
        paint_detail_friends_heading(
            ui.painter(),
            Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
            t!("Friends"),
            s,
            stock_friends_heading,
        );
        y += header_h + 4.0 * s;
        for friend in model.friends_playing.iter().take(6) {
            let status = if friend.in_game_now {
                t!("In-Game")
            } else {
                t!("Playing now")
            };
            draw_photo_meta_row(
                ui, Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                clip, &friend.name, status, friend.avatar.as_deref(), s,
            );
            y += row_h;
        }
        y += 14.0 * s;
    }

    // In the native demo timeline the posts themselves follow the Activity
    // heading. The general News destination remains accessible after the feed.
    primitives::sp_section_header(
        ui.painter(),
        Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
        if demo_unit.is_some() { t!("Activity") } else { t!("Updates") },
        s,
    );
    y += header_h + 4.0 * s;

    let news_link = |bp: &mut BigPicture, y| {
        primitives::sp_row_action(
            ui,
            &mut bp.focus,
            Id::unique(("bp-steam-detail-activity-news", model.app_id)),
            Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
            clip,
            t!("News"),
            None,
            Some(t!("Open")),
            false,
            s,
        ).activated
    };
    if model.has_community_news_page && demo_unit.is_none() {
        if news_link(bp, y) && action.is_none() {
            action = Some(GameDetailAction::OpenCommunityNews);
        }
        y += row_h;
    }

    let mut previous_news = None;
    // Register all model-provided posts in page coordinates, including those outside today's clip.
    // Focus::item clips pointer interaction only; Page scrolling then reveals the focused row.
    for (idx, item) in model.activities.iter().enumerate() {
        if let Some(u) = demo_unit {
            let id = item.open_news_index.map(|_| Id::unique(("bp-steam-detail-activity-post",model.app_id,idx)));
            let context = super::gap14::activity_context(&item.subtitle, id.is_some(), &mut previous_news);
            let (h, open) = super::gap14::activity_entry(bp, ui, Rect::from_min_size(pos2(left,y),area.size()),
                clip, &item.title, context, id, item.image.as_deref(), u);
            if open && action.is_none() { action = item.open_news_index.map(GameDetailAction::OpenNewsPost); }
            y += h;
            continue;
        }
        let sub = (!item.subtitle.is_empty()).then_some(item.subtitle.as_str());
        if let Some(news_idx) = item.open_news_index {
            if gap2 && let Some(url) = item.image.as_deref().filter(|url| !url.is_empty()) {
                let card_w = (width * (2.0 / 3.0)).min(620.0 * s);
                let h = card_w * (9.0 / 16.0) + if sub.is_some() { 54.0 } else { 36.0 } * s;
                let r = Rect::from_min_size(pos2(left, y), vec2(card_w, h));
                if gap2_card(bp, ui, r, clip, Id::unique(("bp-steam-detail-activity-post", model.app_id, idx)),
                    &item.title, sub, icons::IMAGE, Some(url), s) && action.is_none() {
                    action = Some(GameDetailAction::OpenNewsPost(news_idx));
                }
                y += h + 10.0 * s;
                continue;
            }
            let h = if sub.is_some() { sub_row_h } else { row_h };
            let hit = primitives::sp_row_action(
                ui,
                &mut bp.focus,
                Id::unique(("bp-steam-detail-activity-post", model.app_id, idx)),
                Rect::from_min_size(pos2(left, y), vec2(width, h)),
                clip,
                &item.title,
                sub,
                Some(t!("Open")),
                false,
                s,
            );
            if hit.activated && action.is_none() {
                action = Some(GameDetailAction::OpenNewsPost(news_idx));
            }
            y += h;
        } else {
            primitives::sp_row_info(
                ui.painter(),
                Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                &item.title,
                &item.subtitle,
                s,
            );
            y += row_h;
        }
    }

    if model.has_community_news_page && demo_unit.is_some() {
        if news_link(bp, y) && action.is_none() {
            action = Some(GameDetailAction::OpenCommunityNews);
        }
        y += row_h;
    }

    if model.activities.is_empty() && !model.has_community_news_page {
        if !model.play_time.is_empty() {
            primitives::sp_row_info(
                ui.painter(),
                Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                t!("Play time"),
                &model.play_time,
                s,
            );
            y += row_h + 10.0 * s;
        }
        y += paint_notice_box(ui.painter(), left, y, width, t!("Nothing here yet"), s);
    }

    (y - area.top(), action)
}

fn draw_your_stuff_tab(
    bp: &mut BigPicture,
    ui: &Ui,
    area: Rect,
    clip: Rect,
    model: &GameDetailModel,
    s: f32,
) -> (f32, Option<GameDetailAction>) {
    let left = area.left();
    let width = area.width();
    let mut y = area.top();
    let mut action = None;
    let header_h = 28.0 * s;
    let row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s);
    let sub_row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT + 16.0, s);

    if model.is_soundtrack {
        y += paint_notice_box(
            ui.painter(),
            left,
            y,
            width,
            t!("Soundtracks are downloaded in Steam. Aurora only browses their files."),
            s,
        ) + 12.0 * s;
        return (y - area.top(), None);
    }

    // Achievements progress & shelf.
    primitives::sp_section_header(
        ui.painter(),
        Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
        t!("Achievements"),
        s,
    );
    y += header_h + 4.0 * s;

    if model.achievements_total > 0 {
        let unlocked = model.achievements_unlocked.min(model.achievements_total);
        let frac = (unlocked as f32 / model.achievements_total as f32).clamp(0.0, 1.0);
        let pct = (frac * 100.0).round() as u32;
        let card_h = 68.0 * s;
        let card = Rect::from_min_size(pos2(left, y), vec2(width, card_h));
        let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
        let p = ui.painter();
        p.rect_filled(card, cr, SpPalette::GREYNEUTRAL_6);
        p.rect_stroke(card, cr, Stroke::new(1.0, SpPalette::GREYNEUTRAL_8), StrokeKind::Inside);

        let pad_x = 14.0 * s;
        let top_y = card.top() + 18.0 * s;
        let title_txt = format!("{}  {}", icons::TROPHY, t!("Achievements"));
        let summary_txt = format!("{unlocked} / {} ({pct}%)", model.achievements_total);
        let _ = paint::line(
            p,
            pos2(card.left() + pad_x, top_y),
            Align2::LEFT_CENTER,
            &title_txt,
            w::font_semibold(SpTypography::FIELD_LABEL * s),
            SpPalette::HIGH_EMPHASIS,
            (width * 0.58).max(40.0 * s),
        );
        let _ = paint::line(
            p,
            pos2(card.right() - pad_x, top_y),
            Align2::RIGHT_CENTER,
            &summary_txt,
            w::font_semibold(SpTypography::ACTIVITY_META * s),
            SpPalette::GREYNEUTRAL_11,
            (width * 0.36).max(40.0 * s),
        );

        let bar_h = 8.0 * s;
        let bar_rect = Rect::from_min_size(
            pos2(card.left() + pad_x, card.bottom() - 18.0 * s - bar_h * 0.5),
            vec2((width - pad_x * 2.0).max(1.0), bar_h),
        );
        let bar_cr = primitives::corner_radius(bar_h * 0.5);
        p.rect_filled(bar_rect, bar_cr, SpPalette::GREYNEUTRAL_3);
        if frac > 0.0 {
            let fill_w = (bar_rect.width() * frac).max(bar_h.min(bar_rect.width()));
            let fill_col = if frac >= 1.0 {
                SpPalette::PLAY_GREEN
            } else {
                SpPalette::BLUE_8
            };
            p.rect_filled(
                Rect::from_min_size(bar_rect.min, vec2(fill_w, bar_rect.height())),
                bar_cr,
                fill_col,
            );
        }
        y = card.bottom() + 8.0 * s;

        for item in model.achievements.iter().take(6) {
            let state = if item.unlocked {
                t!("Unlocked")
            } else {
                t!("Locked")
            };
            draw_photo_meta_row(
                ui, Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                clip, &item.name, state, item.icon.as_deref(), s,
            );
            y += row_h;
        }
    } else {
        primitives::sp_row_info(
            ui.painter(),
            Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
            t!("Achievements"),
            t!("No achievements"),
            s,
        );
        y += row_h;
    }

    // DLC summary.
    if model.dlc_count > 0 {
        y += 14.0 * s;
        primitives::sp_section_header(
            ui.painter(),
            Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
            t!("DLC"),
            s,
        );
        y += header_h + 4.0 * s;
        let dlc_val = model.dlc_count.to_string();
        primitives::sp_row_info(
            ui.painter(),
            Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
            t!("DLC"),
            &dlc_val,
            s,
        );
        y += row_h;
    }

    // Screenshots / Media shortcut.
    if model.has_media_page {
        y += 14.0 * s;
        primitives::sp_section_header(
            ui.painter(),
            Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
            t!("Media"),
            s,
        );
        y += header_h + 4.0 * s;
        let hit = primitives::sp_row_action(
            ui,
            &mut bp.focus,
            Id::unique(("bp-steam-detail-media", model.app_id)),
            Rect::from_min_size(pos2(left, y), vec2(width, sub_row_h)),
            clip,
            t!("Screenshots"),
            Some(t!("Media")),
            Some(t!("Open")),
            false,
            s,
        );
        if hit.activated && action.is_none() {
            action = Some(GameDetailAction::OpenMedia);
        }
        y += sub_row_h;
    }

    // Notes preview.
    y += 14.0 * s;
    primitives::sp_section_header(
        ui.painter(),
        Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
        t!("Notes"),
        s,
    );
    y += header_h + 4.0 * s;
    primitives::sp_row_info(
        ui.painter(),
        Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
        t!("Notes"),
        t!("Nothing here yet"),
        s,
    );
    y += row_h;

    (y - area.top(), action)
}

#[allow(clippy::too_many_arguments)]
fn draw_community_tab(
    bp: &mut BigPicture,
    ui: &Ui,
    area: Rect,
    clip: Rect,
    model: &GameDetailModel,
    s: f32,
    gap2: bool,
    store_shots: &[(usize, String)],
) -> (f32, Option<GameDetailAction>) {
    let left = area.left();
    let width = area.width();
    let mut y = area.top();
    let mut action = None;
    let header_h = 28.0 * s;
    let row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s);

    primitives::sp_section_header(
        ui.painter(),
        Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
        t!("Community"),
        s,
    );
    y += header_h + 4.0 * s;

    let mut rows: Vec<(Id, &'static str, GameDetailAction)> = vec![
        (
            Id::unique(("bp-steam-detail-comm-hub", model.app_id)),
            t!("Community Hub"),
            GameDetailAction::OpenCommunityHub,
        ),
        (
            Id::unique(("bp-steam-detail-comm-guides", model.app_id)),
            t!("Guides"),
            GameDetailAction::OpenGuides,
        ),
    ];
    if model.has_workshop_page && !model.is_soundtrack {
        rows.push((
            Id::unique(("bp-steam-detail-comm-workshop", model.app_id)),
            t!("Workshop"),
            GameDetailAction::OpenWorkshop,
        ));
    }
    rows.push((
        Id::unique(("bp-steam-detail-comm-discussions", model.app_id)),
        t!("Discussions"),
        GameDetailAction::OpenDiscussions,
    ));

    if gap2 {
        if !store_shots.is_empty() {
            let title = t!("Store screenshots");
            primitives::sp_section_header(ui.painter(), Rect::from_min_size(pos2(left, y),
                vec2(width, header_h)), title, s);
            let gallery = Rect::from_min_size(pos2(left, y + header_h + 4.0*s), vec2(width, 1.0));
            for (i, (original, url)) in store_shots.iter().take(3).enumerate() {
                let rect = gap2_community_tile(gallery, i, s);
                if gap2_card(bp, ui, rect, clip, Id::unique(("bp-steam-detail-store-shot", model.app_id, *original)),
                    &format!("{} {}", title, original + 1), None, icons::CAMERA, Some(url), s) && action.is_none() {
                    action = Some(GameDetailAction::OpenStoreShot(*original));
                }
                y = rect.bottom() + 14.0*s;
            }
        }
        if model.has_media_page {
            rows.push((Id::unique(("bp-steam-detail-comm-media", model.app_id)), t!("Screenshots"),
                GameDetailAction::OpenMedia));
        }
        let grid = Rect::from_min_size(pos2(left, y), vec2(width, 1.0));
        for (i, (id, label, act)) in rows.into_iter().enumerate() {
            let rect = gap2_community_tile(grid, i, s);
            let icon = match act {
                GameDetailAction::OpenCommunityHub => icons::USERS,
                GameDetailAction::OpenGuides => icons::BOOKS,
                GameDetailAction::OpenWorkshop => icons::PUZZLE,
                GameDetailAction::OpenMedia => icons::CAMERA,
                _ => icons::CHATS,
            };
            if gap2_card(bp, ui, rect, clip, id, label, None, icon, None, s) && action.is_none() {
                action = Some(act);
            }
            y = rect.bottom();
        }
        return (y - area.top(), action);
    }

    for (id, label, act) in rows {
        let hit = primitives::sp_row_action(
            ui,
            &mut bp.focus,
            id,
            Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
            clip,
            label,
            None,
            Some(t!("Open")),
            false,
            s,
        );
        if hit.activated && action.is_none() {
            action = Some(act);
        }
        y += row_h;
    }

    (y - area.top(), action)
}

fn draw_game_info_tab(
    bp: &mut BigPicture,
    ui: &Ui,
    area: Rect,
    clip: Rect,
    model: &GameDetailModel,
    s: f32,
) -> (f32, Option<GameDetailAction>) {
    let left = area.left();
    let width = area.width();
    let mut y = area.top();
    let mut action = None;
    let header_h = 28.0 * s;
    let row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s);
    let sub_row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT + 16.0, s);

    // Compatibility section (STRICTLY hidden on Soundtracks).
    if !model.is_soundtrack {
        primitives::sp_section_header(
            ui.painter(),
            Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
            t!("Compatibility"),
            s,
        );
        y += header_h + 4.0 * s;

        let (badge_icon, badge_label, _) = model.compat_badge.meta();
        let compat_title = format!("{badge_icon}  {badge_label}");
        let compat_sub = (!model.compat_summary.is_empty()).then_some(model.compat_summary.as_str());
        let h = if compat_sub.is_some() { sub_row_h } else { row_h };
        let hit = primitives::sp_row_action(
            ui,
            &mut bp.focus,
            Id::unique(("bp-steam-detail-info-compat", model.app_id)),
            Rect::from_min_size(pos2(left, y), vec2(width, h)),
            clip,
            &compat_title,
            compat_sub,
            Some(t!("Details")),
            false,
            s,
        );
        if hit.activated && action.is_none() {
            action = Some(GameDetailAction::OpenCompatibilityDetails);
        }
        y += h + 14.0 * s;
    }

    // Game details, controller support (games only), and collections membership.
    primitives::sp_section_header(
        ui.painter(),
        Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
        t!("Details"),
        s,
    );
    y += header_h + 4.0 * s;

    if !model.is_soundtrack && !model.controller_summary.is_empty() {
        primitives::sp_row_info(
            ui.painter(),
            Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
            t!("Controller"),
            &model.controller_summary,
            s,
        );
        y += row_h;
    }
    if !model.developer_publisher.is_empty() {
        primitives::sp_row_info(
            ui.painter(),
            Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
            t!("Developer"),
            &model.developer_publisher,
            s,
        );
        y += row_h;
    }
    if !model.collections.is_empty() {
        let joined = model.collections.join(", ");
        primitives::sp_row_info(
            ui.painter(),
            Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
            t!("Collections"),
            &joined,
            s,
        );
        y += row_h;
    }

    if !model.is_soundtrack && !model.category_badges.is_empty() {
        let right = area.right() - 14.0 * s;
        let start_x = left + 14.0 * s;
        let p = ui.painter().with_clip_rect(clip);
        let mut x = start_x;
        let mut painted = false;
        for label in &model.category_badges {
            let ink = SpPalette::HIGH_EMPHASIS;
            let badge_w = (paint::text_width(&p, label, w::font_bold(15.0 * s)) + 18.0 * s).max(28.0 * s);
            if badge_w > right - start_x {
                continue;
            }
            if x + badge_w > right {
                y += 34.0 * s;
                x = start_x;
            }
            let r = paint::badge(&p, pos2(x, y + 3.0 * s), Align2::LEFT_TOP, label, s,
                SpPalette::GREYNEUTRAL_6, ink);
            x = r.right() + 6.0 * s;
            painted = true;
        }
        if painted {
            y += 34.0 * s;
        }
    }

    // Quick links (`Store Page`, `Support`, and `Properties` for non-soundtracks only).
    y += 14.0 * s;
    primitives::sp_section_header(
        ui.painter(),
        Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
        t!("Features"),
        s,
    );
    y += header_h + 4.0 * s;

    let mut links: Vec<(Id, &'static str, GameDetailAction)> = vec![
        (
            Id::unique(("bp-steam-detail-info-store", model.app_id)),
            t!("Store Page"),
            GameDetailAction::OpenStorePage,
        ),
        (
            Id::unique(("bp-steam-detail-info-support", model.app_id)),
            t!("Support"),
            GameDetailAction::OpenSupport,
        ),
    ];
    if !model.is_soundtrack {
        links.push((
            Id::unique(("bp-steam-detail-info-properties", model.app_id)),
            t!("Properties"),
            GameDetailAction::OpenProperties,
        ));
    }

    for (id, label, act) in links {
        let hit = primitives::sp_row_action(
            ui,
            &mut bp.focus,
            id,
            Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
            clip,
            label,
            None,
            Some(t!("Open")),
            false,
            s,
        );
        if hit.activated && action.is_none() {
            action = Some(act);
        }
        y += row_h;
    }

    (y - area.top(), action)
}

#[cfg(test)]
mod tests {
    #[test]
    fn w194_install_and_gear_keep_live_hit_regions_below_center_cropped_hero() {
        let view=Rect::from_min_size(pos2(0.,72.),vec2(1920.,936.));
        let layout=detail_hero_layout_scoped(view,72.,72.,false,false,1.8,true,true);
        assert!((layout.hero_rect.height()-536.).abs()<0.1);
        assert!(((620.-layout.hero_rect.height())*0.5-42.).abs()<0.1);
        assert!(layout.play_btn_rect.is_positive());
        assert!(layout.icon_btn_rects.iter().flatten().all(|r| r.is_positive() && !r.intersects(layout.play_btn_rect)));
        // At 1920x936 the landscape-ratio cap already gives 536 on the legacy
        // path too (preferred 604.8 is capped to 536), so the reference
        // condition must never shrink the hero below the fallback height.
        let fallback=detail_hero_layout(view,72.,72.,false,false,1.8,true);
        assert!(layout.hero_rect.height()>=fallback.hero_rect.height());
    }


    #[test]
    fn w30_odin_install_has_a_solid_focused_face_and_unchanged_real_action_target() {
        use super::super::super::focus::Focus;
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let rect = Rect::from_min_size(pos2(54.0, 566.6), vec2(399.6, 90.9));
        let mut model = sample_game_model(DetailTab::Activity);
        model.primary_cta = PrimaryCtaKind::Install;
        let id = detail_play_id(model.app_id);
        let draw = |model: &GameDetailModel, native, contrast, press| {
            let mut focus = Focus::default();
            let mut activated = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.current = Some(id);
                focus.begin(ui, None, press);
                let style = DetailPaintStyle::for_frame(ui, 1.8, Some(contrast))
                    .with_odin_rail(native, model.is_soundtrack, view, Some(contrast));
                let hit = detail_primary_cta_button(ui, &mut focus, id, rect, view, model, style);
                assert!(hit.focused);
                let response = ui.ctx().read_response(id).expect("same real primary target");
                assert_eq!(response.interact_rect, rect);
                activated = hit.activated;
            });
            out.textures_delta.clear();
            let mut fill = false;
            let mut white_outline = false;
            let mut label_x = None;
            let mut progress_clip = None;
            let label = resolve_primary_cta(model).1;
            for shape in &out.shapes {
                match &shape.shape {
                    egui::Shape::Rect(r) => {
                        if r.rect == rect && r.fill == SpPalette::BLUE_8 {
                            let painted = shape.clip_rect.intersect(rect);
                            fill |= painted == rect;
                            if painted.is_positive() && painted != rect {
                                progress_clip = Some(painted.width() / rect.width());
                            }
                        }
                        white_outline |= r.stroke.width > 0.0 && r.stroke.color == SpPalette::FOCUS_BG
                            && r.rect.contains_rect(rect);
                    }
                    egui::Shape::Text(t) if t.galley.job.text == label => label_x = Some(t.pos.x),
                    _ => {}
                }
            }
            (fill, white_outline, label_x, activated, progress_clip)
        };
        let regular = draw(&model, true, false, true);
        assert!(regular.0 && !regular.1 && regular.3);
        assert!((regular.2.unwrap() - 160.2).abs() < 0.1);
        let high_contrast = draw(&model, true, true, false);
        assert!(!high_contrast.0 && high_contrast.1 && !high_contrast.3);
        let other = draw(&model, false, false, false);
        assert!(!other.0 && other.1);
        model.primary_cta = PrimaryCtaKind::Update;
        assert!(!draw(&model, true, false, false).0, "do not restyle an update");
        model.primary_cta = PrimaryCtaKind::Downloading { progress: 0.4, label: "Fixture download".into() };
        let progress = draw(&model, true, false, false);
        assert!(!progress.0 && (progress.4.unwrap() - 0.4).abs() < 0.01,
            "existing download fill is clipped to the real progress");
        model.is_soundtrack = true;
        model.primary_cta = PrimaryCtaKind::SoundtrackBrowse { downloaded: false };
        assert!(!draw(&model, true, false, false).0, "soundtrack must never gain Install");
    }



    #[test]
    fn w29_odin_detail_top_veil_extends_only_for_an_uncovered_ready_product_hero() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let layout = detail_hero_layout(view, view.top(), 72.0, false, false, 1.8, true);
        let origin = layout.hero_rect.top();
        let observe = |native, contrast, covered, path, ready, behind_gear, sample: &GameDetailHeroLayout| {
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let style = DetailPaintStyle::for_frame(ui, 1.8, Some(contrast)).with_odin_rail(
                    native, false, view, if covered { None } else { Some(contrast) },
                );
                paint_detail_top_veil(ui.painter(), sample, style, path, ready, behind_gear);
            });
            frame.textures_delta.clear();
            let meshes = frame.shapes.into_iter().filter_map(|shape| match shape.shape {
                egui::Shape::Mesh(mesh) => Some(mesh),
                _ => None,
            }).collect::<Vec<_>>();
            assert_eq!(meshes.len(), 1, "one native or legacy gradient, never both");
            let mesh = &meshes[0];
            assert_eq!(mesh.vertices.len(), 4);
            assert_eq!(mesh.indices.len(), 6);
            assert_eq!(mesh.vertices[0].color, SpPalette::BAR_TRANSLUCENT_BG);
            assert_eq!(mesh.vertices[2].color, Color32::TRANSPARENT);
            assert_eq!(mesh.vertices[0].pos, sample.top_gradient_rect.min);
            assert_eq!(mesh.vertices[1].pos.x, sample.top_gradient_rect.right());
            assert!(mesh.vertices[2].pos.y <= sample.hero_rect.bottom());
            mesh.vertices[2].pos.y
        };
        let remote = "https://example.invalid/hero.png";
        assert!((observe(true, false, false, remote, true, false, &layout) - origin - 142.5).abs() < 0.01);
        for (native, hc, covered, url, ready, gear) in [
            (false, false, false, remote, true, false),
            (true, true, false, remote, true, false),
            (true, false, true, remote, true, false),
            (true, false, false, remote, false, false),
            (true, false, false, remote, true, true),
            (true, false, false, "file:///user-art/hero.png", true, false),
        ] {
            assert!((observe(native, hc, covered, url, ready, gear, &layout) - origin - 135.0).abs() < 0.01);
        }
        let mut short = layout;
        short.hero_rect.max.y = origin + 28.0;
        short.top_gradient_rect.max.y = short.hero_rect.bottom();
        assert_eq!(observe(true, false, false, remote, true, false, &short), short.hero_rect.bottom());
    }



    #[test]
    fn w194_gap2_pin_preserves_flow_offsets_and_clips_under_fixed_strip() {
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let initial = Rect::from_min_size(pos2(54.0, 100.0), vec2(1812.0, 79.0));
        assert!(super::super::gap2_wide(view, 1.8));
        for (w, h, s) in [(800.0, 936.0, 1.8), (1920.0, 300.0, 1.8),
            (1920.0, 936.0, 3.0), (1920.0, 936.0, f32::NAN)] {
            assert!(!super::super::gap2_wide(Rect::from_min_size(Pos2::ZERO, vec2(w,h)), s));
        }
        for delta in [0.0, 133.0, 224.0, 364.0, 595.0] {
            let natural = initial.translate(vec2(0.0, -delta));
            let (shown, body) = gap2_strip_and_clip(natural, view, view, true);
            assert_eq!(shown.top(), natural.top().max(view.top()));
            assert_eq!(shown.size(), natural.size());
            assert_eq!(body.bottom(), view.bottom());
            if delta > 0.0 { assert_eq!(body.top(), shown.bottom()); }
            assert_eq!(gap2_strip_and_clip(natural, view, view, false), (natural, view));
        }
    }

    #[test]
    fn w194_gap2_community_grid_wraps_without_overlapping_hit_rects() {
        let grid = Rect::from_min_size(pos2(54.0, 200.0), vec2(1812.0, 1.0));
        let tiles = (0..5).map(|i| gap2_community_tile(grid, i, 1.8)).collect::<Vec<_>>();
        assert_eq!(tiles[0].left(), grid.left());
        assert!((tiles[2].right() - grid.right()).abs() < 0.01);
        assert_eq!(tiles[3].left(), tiles[0].left());
        assert_eq!(tiles[3].top()-tiles[0].bottom(), 18.0);
        for (i,r) in tiles.iter().enumerate() {
            assert!(r.is_positive());
            assert!(tiles[i+1..].iter().all(|other| !r.intersects(*other)));
        }
    }

    #[test]
    fn store_screenshot_header_uses_the_active_catalog() {
        // Isolate the process-wide language setting from other UI tests.
        const CHILD: &str = "AURORA_TEST_STORE_SCREENSHOT_HEADER_LOCALES";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let name = thread.name().expect("named test thread");
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name]).env(CHILD, "1").output().unwrap();
            let stdout = String::from_utf8_lossy(&result.stdout);
            assert!(result.status.success() && stdout.contains("1 passed"),
                "{stdout}{}", String::from_utf8_lossy(&result.stderr));
            return;
        }

        let model = sample_game_model(DetailTab::Community);
        let shots = [(0, String::new())];
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        for lang in i18n::Lang::ALL {
            i18n::set_language(lang);
            let expected = t!("Store screenshots");
            assert!(!expected.trim().is_empty(), "{lang:?}: empty gallery title");
            let mut bp = BigPicture::default();
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                // An empty card clip suppresses artwork requests; headers paint on the panel.
                bp.focus.begin(ui, None, false);
                let _ = draw_community_tab(&mut bp, ui, screen, Rect::NOTHING, &model, 1.0, true, &shots);
            });
            let header = expected.to_uppercase();
            assert!(flatten_clipped_shapes(&out.shapes).iter().any(|shape|
                matches!(shape, Shape::Text(text) if text.galley.text() == header.as_str())
            ), "{lang:?}: missing gallery header {expected:?}");
        }
    }

    #[test]
    fn w194_gap2_gallery_opens_original_filtered_shot_not_grid_position() {
        let mut bp = BigPicture::default();
        let ctx = egui::Context::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1920.0,1080.0));
        let model = sample_game_model(DetailTab::Community);
        let sources = vec![(2usize, "https://example.invalid/2.png".into()),
            (5, "https://example.invalid/5.png".into())];
        let mut result = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
            let rect = Rect::from_min_size(pos2(54.0,200.0), vec2(1812.0,1.0));
            bp.focus.current = Some(Id::unique(("bp-steam-detail-store-shot", model.app_id, 5usize)));
            bp.focus.begin(ui, None, true);
            // Offscreen target retains pad activation without initiating a fetch.
            result = draw_community_tab(&mut bp, ui, rect, Rect::NOTHING, &model, 1.8, true, &sources).1;
        });
        out.textures_delta.clear();
        assert_eq!(result, Some(GameDetailAction::OpenStoreShot(5)));
    }

    #[test]
    fn w195_gap14_demo_card_and_real_post_keep_separate_focus_and_actions() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1920.,1080.));
        let area = Rect::from_min_size(pos2(54.,200.),vec2(1812.,1.));
        let mut model = sample_game_model(DetailTab::Activity);
        model.full_game = Some((142,"Parent fixture".into()));
        model.activities[0].open_news_index = Some(9);
        for (id, action) in [
            (Id::unique(("w195-full-game-store",model.app_id,142u32)),GameDetailAction::OpenFullGameStore),
            (Id::unique(("bp-steam-detail-activity-post",model.app_id,0usize)),GameDetailAction::OpenNewsPost(9)),
        ] {
            let mut actual = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect:Some(view), ..Default::default() }, |ui| {
                bp.focus.current=Some(id);bp.focus.begin(ui,None,true);
                actual=draw_activity_tab(&mut bp,ui,area,Rect::NOTHING,&model,1.8,true,false).1;
            });
            out.textures_delta.clear();
            assert_eq!(actual,Some(action));
        }
    }

    #[test]
    fn a_late_offscreen_activity_still_has_a_focus_target_and_action() {
        let ctx = egui::Context::default();
        let view = Rect::from_min_size(Pos2::ZERO,vec2(1280.0,800.0));
        let mut model = sample_game_model(DetailTab::Activity);
        model.friends_playing.clear();
        model.full_game = None;
        let item = DetailActivityItem { title: "Article".into(), subtitle: String::new(),
            open_news_index: Some(13), image: None };
        model.activities = vec![item; 12];
        let id = Id::unique(("bp-steam-detail-activity-post",model.app_id,11usize));
        let mut bp = BigPicture::default();
        let mut frame = ctx.run_ui(egui::RawInput { screen_rect:Some(view), ..Default::default() },|ui|{
            bp.focus.current = Some(id);
            bp.focus.begin(ui,None,true);
            let (_,action) = draw_activity_tab(&mut bp,ui,view.translate(vec2(0.,900.)),view,&model,1.,true,false);
            assert_eq!(action,Some(GameDetailAction::OpenNewsPost(13)));
            assert!(bp.focus.focused().is_some_and(|(r,_)| !r.intersects(view)));
        });
        frame.textures_delta.clear();
    }

    #[test]
    fn w201_activity_news_navigation_respects_demo_post_grouping() {
        let ctx = egui::Context::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1920., 1080.));
        let area = Rect::from_min_size(pos2(54., 200.), vec2(1812., 1.));
        let mut model = sample_game_model(DetailTab::Activity);
        model.full_game = Some((142, "Parent fixture".into()));
        model.friends_playing.clear();
        model.has_community_news_page = true;
        model.activities[0].open_news_index = Some(9);
        let news = Id::unique(("bp-steam-detail-activity-news", model.app_id));
        let post = Id::unique(("bp-steam-detail-activity-post", model.app_id, 0usize));
        for group_demo_posts in [false, true] {
            let mut positions = Vec::new();
            for (id, expected) in [(post, GameDetailAction::OpenNewsPost(9)),
                                    (news, GameDetailAction::OpenCommunityNews)] {
                let mut bp = BigPicture::default();
                let mut position = None;
                let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                    bp.focus.current = Some(id);
                    bp.focus.begin(ui, None, true);
                    let (_, action) = draw_activity_tab(&mut bp, ui, area, Rect::NOTHING, &model, 1.8, group_demo_posts, false);
                    assert_eq!(action.as_ref(), Some(&expected));
                    position = bp.focus.focused().map(|(rect, _)| rect);
                });
                frame.textures_delta.clear();
                positions.push(position.expect("registered focus target"));
            }
            if group_demo_posts { assert!(positions[0].bottom() <= positions[1].top()); }
            else { assert!(positions[1].bottom() <= positions[0].top()); }
        }
    }

    #[test]
    fn w32_detail_story_caption_elides_at_both_parent_edges() {
        let title = "超长活动标题 LongUnbrokenEventTitle".repeat(8);
        for (physical, density) in [(vec2(1920.0, 1080.0), 1.5), (vec2(1280.0, 720.0), 1.0)] {
            let screen = Rect::from_min_size(Pos2::ZERO, physical / density);
            let rect = Rect::from_min_size(pos2(42.0, 160.0), vec2(280.0, 180.0));
            let mut clip = rect;
            clip.min.x += 40.0;
            clip.max.x -= 76.0;
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(density);
            let out = ctx.run_ui(input, |ui| {
                bp.focus.begin(ui, None, false);
                gap2_card(&mut bp, ui, rect, clip, Id::unique("w32-story"), &title, None, "", None, 1.0);
            });
            assert!(flatten_clipped_shapes(&out.shapes).iter().any(|s| matches!(s, Shape::Text(t)
                if t.galley.text() == title.as_str() && t.galley.elided
                && clip.expand(0.5).contains_rect(t.galley.rect.translate(t.pos.to_vec2())))));
        }
    }

    #[test]
    fn w194_gap2_live_cards_return_the_original_news_and_community_actions() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let area = Rect::from_min_size(pos2(54.0, 200.0), vec2(1812.0, 1.0));
        let mut model = sample_game_model(DetailTab::Community);
        model.friends_playing.clear(); model.has_community_news_page = false;
        model.activities[0].open_news_index = Some(7);
        // An offscreen art test must not initiate image loading.
        model.activities[0].image = Some("https://example.invalid/event.png".into());
        for (community, source, wanted) in [
            (true, Id::unique(("bp-steam-detail-comm-guides", model.app_id)), GameDetailAction::OpenGuides),
            (false, Id::unique(("bp-steam-detail-activity-post", model.app_id, 0usize)), GameDetailAction::OpenNewsPost(7)),
        ] {
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                bp.focus.current = Some(source);
                bp.focus.begin(ui, None, true);
                result = if community { draw_community_tab(&mut bp, ui, area, view, &model, 1.8, true, &[]).1 }
                    else { draw_activity_tab(&mut bp, ui, area, Rect::NOTHING, &model, 1.8, true, false).1 };
            });
            out.textures_delta.clear();
            assert_eq!(result, Some(wanted));
        }
    }

    #[test]
    fn w28_odin_detail_tabs_hide_unverified_ornaments_and_keep_real_pointer_activation() {
        use super::super::super::focus::Focus;
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let strip = Rect::from_min_size(pos2(54.0, 696.0), vec2(1812.0, 79.2));
        let mut model = sample_game_model(DetailTab::Activity);
        model.friends_playing = vec![DetailFriendPlaying { name: "Fixture".into(), in_game_now: true, avatar: None }];
        model.achievements_unlocked = 1;
        model.achievements_total = 2;
        model.activities = vec![DetailActivityItem {
            title: "Old activity fixture".into(), subtitle: String::new(), open_news_index: None, image: None,
        }];
        let tabs = detail_tab_items(&model, true, true);
        let compact = detail_tab_items(&model, false, true);
        assert_eq!(tabs.map(|tab| tab.id), DetailTab::ALL.map(DetailTab::id));
        assert_eq!(tabs[0].label, "活动");
        assert!(tabs.iter().all(|tab| tab.count.is_none() && !tab.unread_dot));
        assert_eq!(detail_tab_items(&model, true, false)[0].label, DetailTab::Activity.label());
        assert_eq!(compact[0].count, Some(1));
        assert_eq!(compact[1].count, Some(1));
        assert_eq!(model.friends_playing.len(), 1);
        assert_eq!(inline_achievement_progress(model.achievements_unlocked, model.achievements_total), Some((1, 0.5)));
        let badge = detail_game_info_addon(DetailCompatBadge::Verified, model.is_soundtrack, true).unwrap();
        assert_eq!(badge.index, DetailTab::GameInfo.index());
        let mut focus = Focus::default();
        let frame = |focus: &mut Focus, time, events| {
            let mut result = (None, Rect::NOTHING);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(time), events, ..Default::default()
            }, |ui| {
                focus.begin(ui, None, false);
                let style = DetailPaintStyle::for_frame(ui, 1.8, Some(false))
                    .with_odin_rail(true, false, view, Some(false));
                let live_addon = detail_game_info_addon(DetailCompatBadge::Verified, model.is_soundtrack, true);
                result.0 = detail_tab_strip(ui, focus, strip, view, &tabs, 0, GlyphFamily::Keyboard, style, live_addon);
                for tab in &tabs {
                    let rect = ui.ctx().read_response(tab.id).expect("real tab hit").interact_rect;
                    assert!(rect.width() >= paint::MIN_HIT_TARGET_PX && rect.height() >= paint::MIN_HIT_TARGET_PX);
                }
                result.1 = ui.ctx().read_response(DetailTab::YourStuff.id()).unwrap().interact_rect;
                focus.end(&[DetailTab::Activity.id()], DetailTab::Activity.id());
            });
            out.textures_delta.clear();
            result
        };
        let p = frame(&mut focus, 1.0, vec![]).1.center();
        frame(&mut focus, 1.1, vec![egui::Event::PointerMoved(p)]);
        let edge = |pressed| egui::Event::PointerButton {
            pos: p, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(frame(&mut focus, 1.2, vec![edge(true)]).0, None);
        assert_eq!(frame(&mut focus, 1.3, vec![edge(false)]).0, Some(DetailTab::YourStuff.index()));
    }



    #[test]
    fn w27_odin_detail_history_compacts_only_current_year_cn() {
        let last = 1_797_465_600; // 2026-12-17 00:00 UTC
        let now = last + 3 * 86_400;
        assert_eq!(ui::calendar_date(last), (2026, 12, 17));
        assert_eq!(detail_last_played_date(last, true, Some(now), true).as_deref(), Some("12月17日"));
        assert_eq!(detail_last_played_label(true, true), "最后运行日期");
        assert_eq!(detail_last_played_date(last, true, Some(now), false), Some(ui::date(last)));
        let previous = 1_767_225_599; // 2025-12-31 23:59 UTC
        assert_eq!(detail_last_played_date(previous, true, Some(now), true), Some(ui::date(previous)));
        assert_eq!(detail_last_played_date(last, false, Some(now), true), None);
        assert_eq!(detail_last_played_date(now + 1, true, Some(now), true), None);
        assert_eq!(detail_last_played_date(0, true, Some(now), true), None);
        assert_eq!(detail_last_played_date(last, true, None, true), None);
        assert_eq!(detail_last_played_label(false, true), t!("Last played"));
        assert_eq!(detail_last_played_label(true, false), t!("Last played"));
    }


    use super::*;
    use egui::Shape;

    fn contrasting_detail_pixels() -> egui::ColorImage {
        const WIDTH: usize = 72;
        const HEIGHT: usize = 32;
        let pixels = (0..WIDTH * HEIGHT).map(|n| {
            if n / WIDTH < 8 {
                Color32::WHITE
            } else if n % WIDTH < WIDTH / 2 {
                Color32::from_rgb(165, 50, 22)
            } else {
                Color32::from_rgb(22, 50, 165)
            }
        }).collect();
        egui::ColorImage::new([WIDTH, HEIGHT], pixels)
    }

    #[test]
    fn w25_detail_body_fallback_uses_only_current_decoded_crop_without_pinning_pixels() {
        let ctx = egui::Context::default();
        let hero = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 536.0));
        let src = contrasting_detail_pixels();
        let red = Color32::from_rgb(165, 50, 22);
        let blue = Color32::from_rgb(22, 50, 165);
        let pixels = detail_sample_wash(&src, hero).expect("opaque source");
        assert_eq!(pixels.first(), Some(&red));
        assert_eq!(pixels.last(), Some(&blue));
        assert!(!pixels.contains(&Color32::WHITE), "band is from the same visible lower crop");
        assert!(pixels[2].r() > pixels[3].r() && pixels[2].b() < pixels[3].b(),
                "neighboring samples blend genuine colors, not fabricated stops");
        let decoded = std::sync::Arc::new(src);
        let count = std::sync::Arc::strong_count(&decoded);
        let first = detail_cached_wash(&ctx, 41, hero, "one", || detail_sample_wash(&decoded, hero));
        assert_eq!(first, Some(pixels));
        assert_eq!(std::sync::Arc::strong_count(&decoded), count, "only the tiny colors survive");
        assert_eq!(detail_cached_wash(&ctx, 41, hero.translate(vec2(0.0, -24.0)), "one",
            || panic!("same app, exact source and crop should not resample")), first);
        let narrower = Rect::from_min_size(hero.min, vec2(1600.0, hero.height()));
        assert!(detail_cached_wash(&ctx, 41, narrower, "one", || None).is_none());
        assert_eq!(detail_cached_wash(&ctx, 41, hero, "one", || Some(pixels)), first);
        assert!(detail_cached_wash(&ctx, 42, hero, "one", || None).is_none(), "cannot reuse another app's pixels");
        assert_eq!(detail_cached_wash(&ctx, 41, hero, "one", || Some(pixels)), first);
        assert!(detail_cached_wash(&ctx, 41, hero, "different-sized-uri", || None).is_none());
        let invisible = egui::ColorImage::new([4, 4], vec![Color32::TRANSPARENT; 16]);
        assert!(detail_sample_wash(&invisible, hero).is_none());
    }

    #[test]
    fn w25_detail_body_material_uses_real_wash_only_until_soft_texture_is_ready() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let hero = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 536.0));
        let clip = Rect::from_min_max(pos2(20.0, 550.0), pos2(1900.0, 1004.0));
        let decoded = contrasting_detail_pixels();
        let wash = detail_sample_wash(&decoded, hero);
        let soft = egui::load::SizedTexture::new(egui::TextureId::User(512), vec2(512.0, 200.0));
        let frame = |when: f64, loaded: bool, contrast: Option<bool>, os: bool, supplied: bool| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(when),
                ..Default::default() }, |ui| {
                let style = DetailPaintStyle::for_frame(ui, 1.8, contrast)
                    .with_odin_rail(os, false, view, contrast);
                let material = DetailBodyMaterial { caption_below_cover: false, texture: loaded.then_some(soft), wash: supplied.then_some(wash).flatten() };
                paint_detail_body_material(ui.painter(), hero, clip, material, style);
            });
            out.textures_delta.clear();
            out.shapes.into_iter().filter_map(|row| match row.shape {
                Shape::Mesh(mesh) => Some((row.clip_rect, mesh)),
                _ => None,
            }).collect::<Vec<_>>()
        };
        let pending = frame(1.0, false, Some(false), true, true);
        assert_eq!(pending.len(), 1, "a ready sharp source should not fall back to a flat black body");
        let (used_clip, material) = &pending[0];
        assert_eq!(*used_clip, clip);
        assert_ne!(material.texture_id, soft.id);
        assert_eq!(material.vertices.len(), 4 * DETAIL_BODY_WASH_COLUMNS);
        assert!(material.is_valid());
        assert!(material.vertices[0].color.r() > material.vertices[0].color.b());
        let right = &material.vertices[DETAIL_BODY_WASH_COLUMNS - 1];
        assert!(right.color.r() < right.color.b());
        assert!(material.vertices.iter().any(|v| v.pos.y > 1004.0 && v.color.a() > 32));
        assert_eq!(material.vertices.last().unwrap().color.a(), 0);
        let ready = frame(1.1, true, Some(false), true, true);
        assert_eq!(ready.len(), 1, "never paint both textures");
        assert_eq!(ready[0].1.texture_id, soft.id);
        for (i, (mode, odin, supplied)) in [
            (Some(true), true, true), (None, true, true),
            (Some(false), false, true), (Some(false), true, false),
        ].into_iter().enumerate() {
            assert!(frame(2.0 + i as f64, false, mode, odin, supplied).is_empty(),
                "protected, other-platform and no-source frames must retain their old surface");
        }
    }

    #[test]
    fn tb2_detail_friends_heading_uses_golden_type_only_for_stock_presentation() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 480.0));
        let s = 1.5;
        let row = Rect::from_min_size(pos2(40.0, 70.0), vec2(300.0, 28.0 * s));
        for stock in [false, true] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let mut frame = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| paint_detail_friends_heading(ui.painter(), row, "Friends", s, stock));
            frame.textures_delta.clear();
            let expected = if stock { "Friends" } else { "FRIENDS" };
            let shape = frame.shapes.iter().find_map(|clipped| match &clipped.shape {
                Shape::Text(text) if text.galley.text() == expected => Some(text),
                _ => None,
            }).expect("painted friends heading");
            let format = &shape.galley.job.sections[0].format;
            let (font, color) = if stock {
                (w::font_medium(18.0 * s), SpPalette::HIGH_EMPHASIS)
            } else {
                (w::font_bold(SpTypography::FIELD_DESC * s), SpPalette::LABEL_SUBTEXT)
            };
            assert_eq!(format.font_id, font);
            assert_eq!(format.color, color);
            assert!(row.expand(0.02).contains_rect(Rect::from_min_size(shape.pos, shape.galley.size())));
        }
    }

    #[test]
    fn tb2_detail_fact_type_matches_golden_without_affecting_high_contrast_or_legacy() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(920.0, 520.0));
        let facts = [
            ("LAST PLAYED".into(), "Today".into(), None),
            ("PLAY TIME".into(), "15.7 hours".into(), None),
        ];
        for s in [1.0, 1.8] {
            let stats = Rect::from_min_size(pos2(180.0, 96.0), vec2(520.0, 60.0 * s));
            for (native_rail, high_contrast) in [(true, false), (true, true), (false, false), (false, true)] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                let mut frame = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| paint_detail_facts(ui.painter(), stats, &facts, DetailPaintStyle {
                    scale: s, native_rail, high_contrast, native_ambient: false,
                }));
                frame.textures_delta.clear();
                let find = |label: &str| frame.shapes.iter().find_map(|item| match &item.shape {
                    Shape::Text(t) if t.galley.text() == label => Some((t, item.clip_rect)),
                    _ => None,
                }).expect("painted fact");
                let (caption, clip) = find("LAST PLAYED");
                let (value, value_clip) = find("Today");
                let (other, other_clip) = find("PLAY TIME");
                let (label_font, value_font, label_ink, value_ink) = match (native_rail, high_contrast) {
                    (true, false) => (w::font_bold(12.0 * s), w::font_medium(16.0 * s),
                       Color32::from_rgba_unmultiplied_const(255, 255, 255, 179), Color32::WHITE),
                    (true, true) => (w::font_bold(13.5 * s), w::font_semibold(17.0 * s),
                        SpPalette::GREYNEUTRAL_12, Color32::WHITE),
                    _ => (w::font_bold(12.0 * s), w::font_semibold(SpTypography::ACTIVITY_META * s),
                        SpPalette::GREYNEUTRAL_11, SpPalette::FIELD_LABEL),
                };
                let label_format = &caption.galley.job.sections[0].format;
                let value_format = &value.galley.job.sections[0].format;
                assert_eq!(label_format.font_id, label_font);
                assert_eq!(value_format.font_id, value_font);
                assert_eq!(label_format.color, label_ink);
                assert_eq!(value_format.color, value_ink);
                assert_eq!(caption.pos.x, stats.left());
                assert_eq!(value.pos.x, stats.left());
                assert_eq!(clip, value_clip);
                assert!(stats.contains_rect(clip) && stats.contains_rect(other_clip));
                assert!(clip.right() <= other.pos.x);
                assert!(caption.pos.y + caption.galley.size().y <= value.pos.y);
            }
        }
    }

    #[test]
    fn w24_odin_detail_facts_hide_idle_cloud_and_show_only_account_history() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let stats = Rect::from_min_size(pos2(484.0, 566.6), vec2(1040.0, 90.9));
        let mut model = sample_game_model(DetailTab::Activity);
        let then = 1_767_225_599;
        let now = 1_767_485_000;
        model.cloud_status = "quiet-cloud-fixture".into();
        model.last_played = "relative-history-fixture".into();
        model.last_played_unix = Some(then);
        model.play_time = "actual-play-time-fixture".into();
        model.achievements_total = 0;
        let paint = |model: &GameDetailModel, native| {
            let mut frame = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                let style = DetailPaintStyle::for_frame(ui, 1.8, Some(false))
                    .with_odin_rail(native, false, view, Some(false));
                paint_inline_metadata(ui.painter(), stats, model, style, Some(now));
            });
            frame.textures_delta.clear();
            flatten_clipped_shapes(&frame.shapes).into_iter().filter_map(|s| match s {
                Shape::Text(text) => Some((text.galley.job.text.clone(), text.pos,
                    text.galley.job.sections[0].format.font_id.size)),
                _ => None,
            }).collect::<Vec<_>>()
        };
        let legacy = paint(&model, false);
        assert!(legacy.iter().any(|r| r.0 == model.cloud_status));
        assert!(legacy.iter().any(|r| r.0 == model.last_played));
        let normal = paint(&model, true);
        assert!(!normal.iter().any(|r| r.0 == model.cloud_status), "quiet install is not a verified sync");
        let date = normal.iter().find(|r| r.0 == ui::date(then)).expect("account's real last-played date");
        let played = normal.iter().find(|r| r.0 == model.play_time).expect("real play time");
        assert!((date.1.x - stats.left()).abs() < 0.001 && date.1.x < played.1.x);
        assert!((date.2 - SpTypography::FIELD_LABEL * 1.8).abs() < 0.001);
        for (time, use_relative) in [(None, true), (Some(0), true), (Some(now + 1), true)] {
            model.last_played_unix = time;
            assert_eq!(paint(&model, true).iter().any(|r| r.0 == model.last_played), use_relative);
        }
        for (sync, conflict, online, status) in [
            (true, false, true, "actual-sync-fixture"), (false, true, true, "actual-conflict-fixture"),
            (false, false, false, "confirmed-offline-fixture"),
        ] {
            model.cloud_status = status.into();
            model.cloud_requires_attention = detail_cloud_needs_attention(sync, conflict, online);
            assert!(model.cloud_requires_attention);
            let observed = paint(&model, true);
            assert!((observed.iter().find(|r| r.0 == status).unwrap().1.x - stats.left()).abs() < 0.001);
            assert!(observed.iter().any(|r| r.0 == model.play_time));
        }
        assert!(!detail_cloud_needs_attention(false, false, true));
    }

    #[test]
    fn w24_odin_detail_compatibility_badge_keeps_real_states_without_new_focus() {
        use super::super::super::focus::Focus;
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let strip = Rect::from_min_size(pos2(54.0, 696.0), vec2(1812.0, 79.2));
        let tabs = DetailTab::ALL.map(|tab| SpTabItem {
            id: tab.id(), label: tab.label(), count: None, unread_dot: false,
        });
        for (idx, (status, native, hc, has_blue, has_question)) in [
            (DetailCompatBadge::Verified, true, false, true, false),
            (DetailCompatBadge::Playable, true, false, false, false),
            (DetailCompatBadge::Unsupported, true, false, false, false),
            (DetailCompatBadge::Unknown, true, false, false, true),
            (DetailCompatBadge::Verified, true, true, false, false),
            (DetailCompatBadge::Verified, false, false, false, false),
            (DetailCompatBadge::Unknown, false, false, false, false),
        ].into_iter().enumerate() {
            let mut focus = Focus::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.0 + idx as f64 * 0.1),
                ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                let style = DetailPaintStyle::for_frame(ui, 1.8, Some(hc))
                    .with_odin_rail(native, false, view, Some(hc));
                assert!(detail_game_info_addon(status, true, native).is_none(), "soundtrack remains passive");
                let addon = detail_game_info_addon(status, false, style.native_rail);
                assert_eq!(detail_tab_strip(ui, &mut focus, strip, view, &tabs, 0, GlyphFamily::Keyboard, style, addon), None);
                for tab in &tabs {
                    assert!(ui.ctx().read_response(tab.id).is_some(), "the same real tab must remain clickable");
                }
            });
            out.textures_delta.clear();
            let shapes = flatten_clipped_shapes(&out.shapes);
            let blue_badge = shapes.iter().any(|s| matches!(s, Shape::Circle(c)
                if c.fill == SpPalette::BLUE_8 && c.radius > 16.0 && (c.center.y - strip.center().y).abs() < 0.001));
            assert_eq!(blue_badge, has_blue, "only the true native Verified state paints a blue seal");
            assert_eq!(shapes.iter().any(|s| matches!(s, Shape::Text(text) if text.galley.job.text == "?")),
                has_question, "unknown must never look like verified");
        }
    }

    #[test]
    fn w23_odin_detail_action_and_tab_band_match_measured_reference_without_moving_hero() {
        let screen = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let layout = detail_hero_layout(screen, 72.0, 72.0, false, false, 1.8, true);
        let legacy = compute_detail_hero_layout(screen, 72.0, 72.0, false, false, 1.8);
        let near = |actual: f32, expected: f32| assert!((actual - expected).abs() < 1.0,
            "{actual} is not within 1px of {expected}");
        assert_eq!(layout.hero_rect, legacy.hero_rect);
        assert_eq!(layout.logo_rect, legacy.logo_rect);
        assert_eq!(layout.action_row_rect.top(), 536.0);
        near(layout.play_btn_rect.left(), 54.0);
        near(layout.play_btn_rect.right(), 453.0);
        near(layout.play_btn_rect.top(), 567.0);
        near(layout.play_btn_rect.bottom(), 658.0);
        near(layout.stats_rect.left(), 484.0);
        near(layout.action_row_rect.bottom() + 26.0 * 1.8, 743.5);
        let [Some(pad), Some(gear), None] = layout.icon_btn_rects else { panic!("two actual icon slots"); };
        near(pad.left(), 1666.0);
        near(pad.right(), 1757.0);
        near(gear.left(), 1776.0);
        near(gear.right(), 1867.0);
        for b in [layout.play_btn_rect, pad, gear] {
            near(b.center().y, 612.5);
            assert!(b.height() >= paint::MIN_HIT_TARGET_PX && b.width() >= paint::MIN_HIT_TARGET_PX);
            assert!(screen.contains_rect(b));
        }
        let running = detail_hero_layout(screen, 72.0, 72.0, false, true, 1.8, true);
        let stop = running.stop_btn_rect.expect("real Stop when running");
        assert!(stop.left() > running.play_btn_rect.right() && stop.right() < running.stats_rect.left());
        assert!(running.stats_rect.right() < running.icon_btn_rects[0].unwrap().left());
        let scrolled = detail_hero_layout(screen, 32.0, 72.0, false, false, 1.8, true);
        assert_eq!(scrolled.play_btn_rect, layout.play_btn_rect.translate(vec2(0.0, -40.0)));
    }

    #[test]
    fn w23_odin_detail_icon_silhouettes_keep_true_focus_pointer_and_knockouts() {
        use super::super::super::focus::Focus;
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let layout = detail_hero_layout(view, 72.0, 72.0, false, false, 1.8, true);
        let ids = [detail_controller_id(440), detail_gear_id(440)];
        let rects = [layout.icon_btn_rects[0].unwrap(), layout.icon_btn_rects[1].unwrap()];
        let icons = [icons::CONTROLLER, icons::GEAR];
        let in_mesh = |mesh: &egui::Mesh, point: Pos2| mesh.indices.chunks_exact(3).any(|ix| {
            let a = mesh.vertices[ix[0] as usize].pos;
            let b = mesh.vertices[ix[1] as usize].pos;
            let c = mesh.vertices[ix[2] as usize].pos;
            let cross = |o: Pos2, x: Pos2, y: Pos2| {
                let p = x - o;
                let q = y - o;
                p.x * q.y - p.y * q.x
            };
            if cross(a, b, c).abs() < 1e-5 { return false; }
            let v = [cross(a, b, point), cross(b, c, point), cross(c, a, point)];
            v.iter().all(|x| *x >= -1e-4) || v.iter().all(|x| *x <= 1e-4)
        });
        for i in 0..2 {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            paint::set_reduced_motion_ctx(&ctx, true);
            let mut focus = Focus::default();
            focus.current = Some(ids[i]);
            let mut active = [false; 2];
            let mut frame = |t, accept, events| {
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(t), events, ..Default::default()
                }, |ui| {
                    focus.begin(ui, None, accept);
                    let style = DetailPaintStyle::for_frame(ui, 1.8, Some(false))
                        .with_odin_rail(true, false, view, Some(false));
                    for j in 0..2 {
                        let hit = detail_icon_button(ui, &mut focus, ids[j], rects[j], screen,
                            icons[j], "diagnostic", SpPalette::HIGH_EMPHASIS, style);
                        let actual = hit.response.unwrap().interact_rect;
                        // Re-centering can move an edge by one f32 ULP. The
                        // entire visible face must still be the click target.
                        assert!(actual.min.distance(rects[j].min) < 0.001);
                        assert!(actual.max.distance(rects[j].max) < 0.001);
                        assert!(actual.width() >= paint::MIN_HIT_TARGET_PX);
                        active[j] = hit.activated;
                    }
                    focus.end(&ids, ids[i]);
                });
                out.textures_delta.clear();
                (out.shapes, active)
            };
            let (shapes, hits) = frame(1.0, true, vec![]);
            assert!(hits[i] && !hits[1 - i]);
            for j in 0..2 {
                let glyph = shapes.iter().filter_map(|row| match &row.shape {
                    Shape::Mesh(mesh) if !mesh.vertices.is_empty() && mesh.vertices.iter()
                        .all(|v| rects[j].contains(v.pos)) => Some(mesh),
                    _ => None,
                }).next().expect("the bound action must paint a filled mesh, not an outline glyph");
                assert!(glyph.is_valid() && glyph.indices.len() < 1200);
                let ink = if i == j { SpPalette::FOCUS_INK } else { SpPalette::HIGH_EMPHASIS };
                assert!(glyph.vertices.iter().all(|v| v.color == ink));
                let c = rects[j].center();
                let (hole, body) = if j == 0 {
                    (c + vec2(-9.5, -5.2), c + vec2(-15.5, -4.5))
                } else {
                    (c, c + vec2(10.5, 1.0))
                };
                assert!(!in_mesh(glyph, hole), "icon opening must expose the actual face");
                assert!(in_mesh(glyph, body));
                let face = if i == j { SpPalette::FOCUS_BG } else { SpPalette::ICON_BTN_BG };
                assert!(shapes.iter().any(|row| matches!(&row.shape, Shape::Rect(r)
                    if r.rect == rects[j] && r.fill == face)));
            }
            let pos = rects[i].center();
            let button = |pressed| egui::Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            assert_eq!(frame(1.2, false, vec![egui::Event::PointerMoved(pos)]).1, [false, false]);
            assert_eq!(frame(1.3, false, vec![button(true)]).1, [false, false]);
            let (_, released) = frame(1.4, false, vec![button(false)]);
            assert!(released[i] && !released[1 - i]);
        }
    }

    #[test]
    fn w23_odin_detail_ambient_reaches_lower_body_without_changing_covered_or_high_contrast_modes() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let hero = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 536.0));
        let clip = Rect::from_min_max(pos2(20.0, 940.0), pos2(1900.0, 1004.0));
        let art = egui::load::SizedTexture::new(egui::TextureId::User(512), vec2(512.0, 200.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            for (odin, sound, viewport, contrast, rail, ambient) in [
                (true, false, view, Some(false), true, true),
                (true, false, view, Some(true), true, false),
                (true, false, view, None, true, false),
                (false, false, view, Some(false), false, false),
                (true, true, view, Some(false), false, false),
                (true, false, Rect::from_min_size(view.min, vec2(640.0, 360.0)), Some(false), false, false),
            ] {
                let style = DetailPaintStyle::for_frame(ui, 1.8, contrast)
                    .with_odin_rail(odin, sound, viewport, contrast);
                assert_eq!(style.native_rail, rail);
                assert_eq!(style.native_ambient, ambient);
                paint_detail_art_underlay(ui.painter(), hero, clip, art, style);
            }
        });
        out.textures_delta.clear();
        let mut meshes = out.shapes.iter().filter_map(|row| match &row.shape {
            Shape::Mesh(mesh) if mesh.texture_id == art.id => Some((row.clip_rect, mesh)),
            _ => None,
        });
        let (bounds, mesh) = meshes.next().expect("the native material must reach below the old band");
        assert!(meshes.next().is_none(), "covered/contrast/legacy material must not reach the lower band");
        assert_eq!(bounds, clip);
        assert!(mesh.is_valid() && mesh.vertices.len() == 8);
        assert!(mesh.vertices.iter().any(|v| v.pos.y > 1004.0 && v.color.a() >= 40));
        assert_eq!(mesh.vertices.last().unwrap().color.a(), 0);
        let uv = detail_hero_cover_uv(art, hero).unwrap();
        assert!(mesh.vertices.iter().all(|v| uv.expand(1e-5).contains(v.uv)));
    }

    #[test]
    fn w18_detail_native_pill_keeps_same_order_and_real_pointer_selection() {
        use super::super::super::focus::{Dir, Focus};
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let strip = Rect::from_min_size(pos2(40.0, 80.0), vec2(720.0, 84.0));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 360.0));
        let tabs = DetailTab::ALL.map(|tab| SpTabItem {
            id: tab.id(), label: tab.label(), count: (tab == DetailTab::YourStuff).then_some(7),
            unread_dot: tab == DetailTab::Activity,
        });
        let badge = || Some(SpTabAddon { index: 3, icon: icons::CHECK, color: SpPalette::PLAY_GREEN });
        let mut state = (None, [Rect::ZERO; 4]);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(0.0), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            state.0 = detail_tab_strip(ui, &mut focus, strip, screen, &tabs, 0, GlyphFamily::Xbox, DetailPaintStyle::for_frame(ui, 1.9, None), badge());
            assert_eq!(state.0, None);
            state.1 = tabs.map(|tab| ui.ctx().read_response(tab.id).unwrap().interact_rect);
        });
        out.textures_delta.clear();
        assert!(state.1.windows(2).all(|r| r[0].right() < r[1].left()));
        assert!((state.1[0].left() + state.1[3].right() - 2.0 * strip.center().x).abs() < 0.01);
        assert!(out.shapes.iter().any(|x| matches!(&x.shape, Shape::Rect(fill)
            if fill.fill == SpPalette::SURFACE_TRANSLUCENT_15 && fill.rect.center() == state.1[0].center()
                && fill.corner_radius.nw > 20)));
        let point = state.1[2].center();
        let button = |pressed| egui::Event::PointerButton {
            pos: point, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        for (i, events) in [vec![egui::Event::PointerMoved(point)], vec![button(true)], vec![button(false)]].into_iter().enumerate() {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some((i + 1) as f64 / 60.0),
                events, ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                state.0 = detail_tab_strip(ui, &mut focus, strip, screen, &tabs, 0, GlyphFamily::Xbox, DetailPaintStyle::for_frame(ui, 1.9, None), badge());
            });
            out.textures_delta.clear();
        }
        assert_eq!(state.0, Some(DetailTab::Community.index()));
        focus.current = Some(DetailTab::Community.id());
        focus.by_pointer = false;
        for (i, (dir, accept)) in [(Some(Dir::Right), false), (None, true)].into_iter().enumerate() {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some((i + 4) as f64 / 60.0),
                ..Default::default() }, |ui| {
                focus.begin(ui, dir, accept);
                state.0 = detail_tab_strip(ui, &mut focus, strip, screen, &tabs, 0, GlyphFamily::Xbox, DetailPaintStyle::for_frame(ui, 1.9, None), badge());
            });
            out.textures_delta.clear();
        }
        assert_eq!(state.0, Some(DetailTab::GameInfo.index()));
    }

    #[test]
    fn tb2_detail_tab_pill_matches_dom_metrics_without_shrinking_hit_height() {
        use super::super::super::focus::Focus;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1008.0));
        let s = 1.5;
        let strip = Rect::from_min_size(pos2(54.0, 700.0), vec2(1812.0, 44.0 * s));
        let labels = ["Activity", "Your content", "Community", "Game info"];
        let tabs = DetailTab::ALL.map(|tab| SpTabItem {
            id: tab.id(),
            label: labels[tab.index()],
            count: None,
            unread_dot: false,
        });
        for (native, contrast, gap, pad, height) in [
            (true, false, 2.0, 16.0, 34.0),
            (true, true, 5.0, 14.0, 36.0),
            (false, false, 5.0, 14.0, 34.0),
        ] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let mut focus = Focus::default();
            let mut hits = [Rect::NOTHING; 4];
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    focus.begin(ui, None, false);
                    let style = DetailPaintStyle::for_frame(ui, s, Some(contrast))
                        .with_odin_rail(native, false, screen, Some(false));
                    assert_eq!(
                        detail_tab_strip(ui, &mut focus, strip, screen, &tabs, 0, GlyphFamily::Keyboard, style, None),
                        None,
                    );
                    hits = tabs.map(|tab| ui.ctx().read_response(tab.id).unwrap().interact_rect);
                },
            );
            out.textures_delta.clear();
            assert!(hits.iter().all(|hit| (hit.height() - strip.height()).abs() < 0.01));
            assert!(hits.windows(2).all(|pair| (pair[1].left() - pair[0].right() - gap * s).abs() < 0.01));
            let face = out.shapes.iter().find_map(|item| match &item.shape {
                Shape::Rect(rect) if rect.fill == SpPalette::SURFACE_TRANSLUCENT_15 => Some(rect.rect),
                _ => None,
            }).expect("active tab face");
            assert!(hits[0].expand(0.01).contains_rect(face));
            assert!((face.height() - height * s).abs() < 0.01);
            let title = out.shapes.iter().find_map(|item| match &item.shape {
                Shape::Text(t) if t.galley.text() == "ACTIVITY" => Some(t),
                _ => None,
            }).expect("painted active label");
            let size = 12.0 * s;
            let font = if native && !contrast { w::font_bold(size) } else { w::font_semibold(size) };
            let format = &title.galley.job.sections[0].format;
            assert_eq!(format.font_id, font);
            assert_eq!(format.extra_letter_spacing, if native && !contrast { 0.5 * s } else { 0.0 });
            assert!((face.width() - title.galley.size().x - pad * 2.0 * s).abs() < 0.02);
        }
    }

    #[test]
    fn w18_detail_tab_strip_handles_localized_labels_at_narrow_zoom() {
        use super::super::super::focus::Focus;
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 360.0));
        let strip = Rect::from_min_size(pos2(36.0, 48.0), vec2(202.0, 64.0));
        let tabs = ["Actividad detallada", "Deine gespeicherten Inhalte", "Une communauté très longue",
            "Sous-titres et informations de compatibilité"].map(|label| SpTabItem {
                id: Id::unique(label), label, count: Some(999), unread_dot: true,
            });
        let mut hits = [Rect::ZERO; 4];
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.begin(ui, None, false);
            assert_eq!(detail_tab_strip(ui, &mut focus, strip, screen, &tabs, 2, GlyphFamily::Xbox, DetailPaintStyle::for_frame(ui, 2.6, None),
                Some(SpTabAddon { index: 3, icon: icons::CHECK, color: SpPalette::PLAY_GREEN })), None);
            hits = tabs.map(|t| ui.ctx().read_response(t.id).unwrap().interact_rect);
        });
        out.textures_delta.clear();
        assert!(hits.iter().all(|r| r.width() >= paint::MIN_HIT_TARGET_PX - 0.01 && strip.expand(0.01).contains_rect(*r)));
        assert!(hits.windows(2).all(|r| r[0].right() < r[1].left()));
    }

    #[test]
    fn w18_detail_does_not_paint_shoulders_in_keyboard_mode() {
        use super::super::super::focus::Focus;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 360.0));
        let strip = Rect::from_min_size(pos2(40.0, 40.0), vec2(880.0, 66.0));
        for (family, expect) in [(GlyphFamily::Keyboard, false), (GlyphFamily::Xbox, true)] {
            let ctx = egui::Context::default();
            let mut focus = Focus::default();
            let tabs = DetailTab::ALL.map(|tab| SpTabItem {
                id: tab.id(), label: tab.label(), count: None, unread_dot: false,
            });
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                assert_eq!(detail_tab_strip(ui, &mut focus, strip, screen, &tabs, 0, family, DetailPaintStyle::for_frame(ui, 1.5, None), None), None);
            });
            out.textures_delta.clear();
            for label in ["LB", "RB"] {
                assert_eq!(out.shapes.iter().any(|c| matches!(&c.shape,
                    Shape::Text(t) if t.galley.text() == label)), expect);
            }
        }
    }

    #[test]
    fn w18_detail_gear_art_keeps_crop_anchor_and_bounds_decode_size() {
        let rect = Rect::from_min_size(pos2(10.0, 20.0), vec2(1000.0, 200.0));
        let texture = egui::load::SizedTexture::new(egui::TextureId::User(43), vec2(400.0, 200.0));
        let Shape::Mesh(cover) = detail_gear_art_shape(texture, rect, None).unwrap() else { panic!("image quad") };
        let Shape::Mesh(logo) = detail_gear_art_shape(texture, rect, Some(Align2::LEFT_BOTTOM)).unwrap() else { panic!("image quad") };
        assert!(cover.vertices.iter().all(|v| rect.contains(v.pos) && v.uv.y >= 0.29 && v.uv.y <= 0.71));
        assert!(logo.vertices.iter().all(|v| v.pos.x < 411.0 && rect.contains(v.pos)));
        assert!(detail_gear_art_uri("file:///local-art.png", rect.size(), 1.0).is_none());
        assert!(detail_gear_art_uri("https://example.invalid/hero.webp", rect.size(), f32::NAN).is_none());
        let uri = detail_gear_art_uri("https://example.invalid/hero.webp", rect.size(), 2.0).unwrap();
        assert!(uri.ends_with(",blur"));
        assert_eq!(w::parse_sized(uri.strip_suffix(w::BLUR_SUFFIX).unwrap()),
            Some(("https://example.invalid/hero.webp", false, 512, 128)));
    }


    #[test]
    fn w21_ready_sharp_hero_keeps_edge_when_the_ambient_decode_cannot_draw() {
        struct HeroFixture {
            sharp_uri: String,
            art: egui::load::SizedTexture,
        }
        impl egui::load::TextureLoader for HeroFixture {
            fn id(&self) -> &str { "w21-ready-detail-hero" }
            fn load(
                &self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: egui::load::SizeHint,
            ) -> egui::load::TextureLoadResult {
                use egui::load::{LoadError, TexturePoll};
                if uri == self.sharp_uri || uri.strip_prefix(self.sharp_uri.as_str())
                    .is_some_and(|suffix| suffix.starts_with("#sir-fit="))
                {
                    if uri.ends_with(w::BLUR_SUFFIX) {
                        return Ok(TexturePoll::Pending { size: None });
                    }
                    return Ok(TexturePoll::Ready { texture: self.art });
                }
                Err(LoadError::NotSupported)
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }

        let mut model = sample_game_model(DetailTab::Activity);
        model.app_id = 21_704_183;
        let url = crate::builtin::library::game_art_hero(model.app_id);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let layout = compute_detail_hero_layout(view, 72.0, 72.0, false, false, 1.8);
        let art = egui::load::SizedTexture::new(egui::TextureId::User(217), vec2(1920.0, 622.0));

        for (ready, high_contrast, interface_high_contrast, wants_native_edge) in [
            (true, false, None, true),
            (true, true, None, false),
            (false, false, None, false),
            (true, true, Some(false), true),
            (true, true, Some(true), false),
        ] {
            let ctx = egui::Context::default();
            if ready {
                ctx.add_texture_loader(std::sync::Arc::new(HeroFixture { sharp_uri: url.clone(), art }));
            }
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), high_contrast));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let child = super::super::super::menu::clipped_child(ui, layout.hero_rect, screen);
                let style = DetailPaintStyle::for_frame(&child, 1.8, interface_high_contrast);
                let body = paint_hero_banner(&child, &layout, &model, None, false, view, style);
                assert!(body.texture.is_none() && body.wash.is_none(),
                    "there is no soft texture in the fixture");
            });
            out.textures_delta.clear();
            let (edge, shade) = detail_hero_edge_shade(layout.hero_rect, wants_native_edge);
            let shapes = flatten_clipped_shapes(&out.shapes);
            let painted_hero = shapes.iter().any(|s| match s {
                Shape::Mesh(mesh) => mesh.texture_id == art.id,
                Shape::Rect(rect) => rect.brush.as_ref().is_some_and(|brush| brush.fill_texture_id == art.id),
                _ => false,
            });
            assert_eq!(painted_hero, ready, "the normal texture must really be painted");
            assert!(shapes.iter().any(|s| matches!(s, Shape::Mesh(mesh)
                if mesh.vertices.iter().any(|v| v.pos == edge.left_top() && v.color == Color32::TRANSPARENT)
                    && mesh.vertices.iter().any(|v| v.pos == edge.right_bottom() && v.color == shade))),
                "sharp-ready / inherited / interface = {ready}/{high_contrast}/{interface_high_contrast:?}");
        }
    }

    #[test]
    fn w21_installed_play_paints_native_leading_triangle_and_keeps_accessible_focus() {
        use super::super::super::focus::Focus;
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let id = detail_play_id(21_704_183);
        let rect = Rect::from_min_size(pos2(54.0, 567.0), vec2(399.0, 91.0));
        let s = 1.9;
        let (px, label_x) = (rect.left() + 20.0 * s, rect.left() + 57.0 * s);
        for (at, label, high_contrast) in [(1.0, "Play", false), (1.1, "Iniciar el juego", false),
            (1.2, "Play", true)]
        {
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), high_contrast));
            let mut focus = Focus::default();
            focus.current = Some(id);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(at), ..Default::default()
            }, |ui| {
                focus.begin(ui, None, false);
                let hit = detail_installed_play_button(ui, &mut focus, id, rect, screen, label, DetailPaintStyle::for_frame(ui, s, None));
                assert!(hit.focused && !hit.activated);
                assert_eq!(hit.response.unwrap().interact_rect, rect);
                focus.end(&[id], id);
            });
            out.textures_delta.clear();
            let shapes = flatten_clipped_shapes(&out.shapes);
            assert!(shapes.iter().any(|s| matches!(s, Shape::Path(path)
                if path.closed && path.fill == SpPalette::HIGH_EMPHASIS && path.points.len() == 3
                    && (path.points[0].x - px).abs() < 0.001
                    && (path.points[1].y - rect.center().y).abs() < 0.001)));
            assert!(shapes.iter().any(|s| matches!(s, Shape::Text(text)
                if text.galley.text() == label && (text.pos.x - label_x).abs() < 0.001)));
            assert!(shapes.iter().any(|s| matches!(s, Shape::Rect(r)
                if r.rect == rect && r.fill == SpPalette::PLAY_GREEN)));
            assert_eq!(shapes.iter().any(|s| matches!(s, Shape::Rect(r)
                if r.rect.width() > rect.width() && r.stroke.color == SpPalette::FOCUS_BG)), high_contrast);
        }
    }


    #[test]
    fn w22_detail_icon_preserves_real_focus_without_borrowing_fps_outline() {
        use super::super::super::focus::Focus;
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let inherited = Id::unique("aurora_decky_live_high_contrast");
        ctx.data_mut(|d| d.insert_temp(inherited, true));
        let icon_id = detail_gear_id(440);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
        let rect = Rect::from_min_size(pos2(80.0, 100.0), vec2(48.0, 48.0));
        for (at, interface, has_rim) in [(1.0, Some(false), false), (1.1, Some(true), true), (1.2, None, true)] {
            let mut focus = Focus::default();
            focus.current = Some(icon_id);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(at),
                ..Default::default() }, |ui| {
                focus.begin(ui, None, true);
                let style = DetailPaintStyle::for_frame(ui, 1.0, interface);
                let hit = detail_icon_button(ui, &mut focus, icon_id, rect, screen,
                    icons::GEAR, "Manage", SpPalette::HIGH_EMPHASIS, style);
                assert!(hit.focused && hit.activated);
                assert_eq!(hit.response.unwrap().interact_rect, rect);
                assert_eq!(ui.ctx().data(|d| d.get_temp::<bool>(inherited)), Some(true),
                           "never modify the shared Decky/FPS preference");
                focus.end(&[icon_id], icon_id);
            });
            out.textures_delta.clear();
            let shapes = flatten_clipped_shapes(&out.shapes);
            assert!(shapes.iter().any(|s| matches!(s, Shape::Rect(r)
                if r.rect == rect && r.fill == SpPalette::FOCUS_BG)));
            assert_eq!(shapes.iter().any(|s| matches!(s, Shape::Rect(r)
                if r.rect.width() > rect.width() && r.stroke.color == SpPalette::BLUE_8)), has_rim);
        }
    }

    #[test]
    fn w19_ready_detail_hero_keeps_scenery_at_the_edge_with_the_original_missing_art_fallback() {
        let hero = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 536.0));
        let (ready, shade) = detail_hero_edge_shade(hero, true);
        let (fallback, opaque) = detail_hero_edge_shade(hero, false);
        assert!(ready.top() > hero.height() * 0.8);
        assert!(shade.a() < 64);
        assert!((fallback.top() - hero.height() * 0.42).abs() < 0.001);
        assert_eq!(opaque, SpPalette::GREYNEUTRAL_2);
        assert_eq!(ready.bottom(), hero.bottom());
    }

    #[test]
    fn w19_detail_ambient_mesh_uses_the_real_hero_texture_inside_body_clip_only() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let hero = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 536.0));
        let body_clip = Rect::from_min_max(pos2(20.0, 76.0), pos2(1900.0, 840.0));
        let art = egui::load::SizedTexture::new(egui::TextureId::User(109), vec2(400.0, 200.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let painter = ui.painter().with_clip_rect(screen);
            let above_only = Rect::from_min_max(screen.min, pos2(screen.right(), hero.bottom() - 1.0));
            let style = DetailPaintStyle::for_frame(ui, 1.9, None);
            paint_detail_art_underlay(&painter, hero, above_only, art, style);
            paint_detail_art_underlay(&painter, hero, body_clip, art, style);
        });
        out.textures_delta.clear();
        let mut quads = out.shapes.iter().filter_map(|item| match &item.shape {
            Shape::Mesh(mesh) if mesh.texture_id == art.id => Some((item.clip_rect, mesh)),
            _ => None,
        });
        let (clip, mesh) = quads.next().expect("one real textured underlay");
        assert!(quads.next().is_none());
        assert_eq!(clip.min, pos2(body_clip.left(), hero.bottom()));
        assert_eq!(clip.max, body_clip.max);
        assert!(mesh.is_valid() && mesh.vertices.len() == 6 && mesh.indices.len() == 12);
        let uv = detail_hero_cover_uv(art, hero).unwrap();
        assert_eq!(mesh.vertices[0].uv, uv.left_bottom());
        assert_eq!(mesh.vertices[1].uv, uv.right_bottom());
        assert!(mesh.vertices.iter().all(|v| uv.expand(1e-5).contains(v.uv)));
        assert!(mesh.vertices[4].uv.y < mesh.vertices[0].uv.y);
        assert!(mesh.vertices[0].color.a() > mesh.vertices[2].color.a());
        assert_eq!(mesh.vertices[4].color.a(), 0);
    }

    fn collect_shapes<'a>(shape: &'a Shape, out: &mut Vec<&'a Shape>) {
        if let Shape::Vec(children) = shape {
            for child in children {
                collect_shapes(child, out);
            }
        } else {
            out.push(shape);
        }
    }

    fn flatten_clipped_shapes(shapes: &[egui::epaint::ClippedShape]) -> Vec<Shape> {
        let mut flat = Vec::new();
        for clipped in shapes {
            collect_shapes(&clipped.shape, &mut flat);
        }
        flat.into_iter().cloned().collect()
    }

    #[test]
    fn w36a_detail_model_hits_across_scroll_and_retires_on_visual_changes() {
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let view = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
            let mut model = sample_game_model(DetailTab::Activity);
            let style = DetailPaintStyle::for_frame(ui, 1.0, Some(false));
            let read = |m: &GameDetailModel, v: Rect, s, steam, focus|
                detail_paint_model(ui, m, v, s, steam, focus, false, Some(200));
            let a = read(&model, view, style, true, None);
            let b = read(&model, view.translate(vec2(0.0, -180.0)), style, true, None);
            assert!(std::sync::Arc::ptr_eq(&a, &b));
            let changed = |old: &std::sync::Arc<DetailPaintModel>, new: std::sync::Arc<DetailPaintModel>| {
                assert!(!std::sync::Arc::ptr_eq(old, &new)); new
            };
            model.app_id += 1;
            let b = changed(&a, read(&model, view, style, true, None));
            model.primary_cta = PrimaryCtaKind::Install;
            let b = changed(&b, read(&model, view, style, true, None));
            model.primary_cta = PrimaryCtaKind::Downloading { progress: 0.25, label: String::new() };
            let b = changed(&b, read(&model, view, style, true, None));
            assert_eq!(b.cta.3, Some(0.25));
            let focus = Some(detail_play_id(model.app_id));
            let b = changed(&b, read(&model, view, style, true, focus));
            let narrow = view.shrink(16.0);
            let b = changed(&b, read(&model, narrow, style, true, focus));
            model.name.push('!');
            model.play_time.push('!');
            let b = changed(&b, read(&model, narrow, style, true, focus));
            assert_eq!(b.title, model.name);
            assert!(b.facts.iter().any(|(_,v,_)| v == &model.play_time));
            changed(&b, read(&model, narrow, style, false, focus));
        });
        out.textures_delta.clear();
    }

    #[test]
    fn cached_detail_achievement_art_matches_game_lock_and_visibility() {
        let base = "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/apps/12/";
        let color = format!("{base}color.jpg");
        let gray = format!("{base}gray.jpg");
        let mut a = model::Achievement {
            icon: color.clone(), icon_gray: gray.clone(), name: "real unlock".into(),
            ..Default::default()
        };
        assert_eq!(DetailAchievementItem::from_cached(12, &a, true).icon, Some(gray.clone()));
        a.hidden = true;
        let item = DetailAchievementItem::from_cached(12, &a, true);
        assert!(item.icon.is_none());
        assert_ne!(item.name, a.name);
        a.unlocked = true;
        assert_eq!(DetailAchievementItem::from_cached(12, &a, true).icon, Some(color.clone()));
        assert_eq!(
            DetailAchievementItem::from_cached(12, &a, false).icon,
            Some(format!("{}{color}", crate::image_cache::CACHED_ART_PREFIX)),
        );
        assert!(DetailAchievementItem::from_cached(13, &a, true).icon.is_none());
        a.icon = format!("{base}color.jpg?credential=fixture");
        assert_eq!(DetailAchievementItem::from_cached(12, &a, true).icon, Some(gray));
        a.icon_gray = "https://example.invalid/gray.jpg".into();
        assert!(DetailAchievementItem::from_cached(12, &a, true).icon.is_none());
    }

    #[test]
    fn cached_detail_avatar_replaces_only_its_own_valid_hash() {
        let mut p = model::Persona {
            avatar_hash: Some("1234567890abcdef1234567890abcdef12345678".into()),
            ..Default::default()
        };
        let first = DetailFriendPlaying::from_cached(&p).avatar.unwrap();
        p.avatar_hash = Some("ffffffffffffffffffffffffffffffffffffffff".into());
        assert_ne!(DetailFriendPlaying::from_cached(&p).avatar.as_deref(), Some(first.as_str()));
        for bad in ["", "https://example.invalid/img", "0000000000000000000000000000000000000000"] {
            p.avatar_hash = Some(bad.into());
            assert!(DetailFriendPlaying::from_cached(&p).avatar.is_none());
        }
        p.avatar_hash = None;
        assert!(DetailFriendPlaying::from_cached(&p).avatar.is_none());
    }

    #[test]
    fn detail_category_badges_only_include_known_present_metadata() {
        assert!(detail_category_badges(&[0, 9999]).is_empty());
        assert_eq!(detail_category_badges(&[30, 2, 2, 9999]), vec![t!("Single-player"), t!("Workshop")]);
    }

    fn sample_game_model(active_tab: DetailTab) -> GameDetailModel {
        GameDetailModel {
            app_id: 1145360,
            name: "Hades".into(),
            full_game: None,
            is_soundtrack: false,
            favorite: false,
            active_tab,
            primary_cta: PrimaryCtaKind::Play,
            cloud_status: "Up to date".into(),
            cloud_requires_attention: false,
            last_played: "Today".into(),
            last_played_unix: None,
            play_time: "42.5 hours".into(),
            compat_badge: DetailCompatBadge::Verified,
            compat_summary: "Runs great on SteamOS".into(),
            achievements_unlocked: 24,
            achievements_total: 49,
            achievements: vec![
                DetailAchievementItem {
                    name: "Escaped Tartarus".into(),
                    unlocked: true,
                    icon: None,
                },
                DetailAchievementItem {
                    name: "Godlike".into(),
                    unlocked: false,
                    icon: None,
                },
            ],
            dlc_count: 1,
            collections: vec!["Favorites".into(), "Roguelikes".into()],
            category_badges: Vec::new(),
            friends_playing: vec![DetailFriendPlaying {
                name: "Alex".into(),
                in_game_now: true,
                avatar: None,
            }],
            activities: vec![DetailActivityItem {
                title: "Balance Update 1.38".into(),
                subtitle: "Update · Yesterday".into(),
                open_news_index: Some(0),
                image: None,
            }],
            has_media_page: true,
            has_workshop_page: true,
            has_community_news_page: true,
            controller_summary: "Full controller support".into(),
            developer_publisher: "Supergiant Games".into(),
        }
    }

    fn sample_soundtrack_model(active_tab: DetailTab, downloaded: bool) -> GameDetailModel {
        GameDetailModel {
            app_id: 1234560,
            name: "Hollow Knight Original Soundtrack".into(),
            full_game: None,
            is_soundtrack: true,
            favorite: true,
            active_tab,
            primary_cta: PrimaryCtaKind::SoundtrackBrowse { downloaded },
            cloud_status: String::new(),
            cloud_requires_attention: false,
            last_played: String::new(),
            last_played_unix: None,
            play_time: String::new(),
            compat_badge: DetailCompatBadge::Unknown,
            compat_summary: String::new(),
            achievements_unlocked: 0,
            achievements_total: 0,
            achievements: Vec::new(),
            dlc_count: 0,
            collections: vec!["Audio".into()],
            category_badges: Vec::new(),
            friends_playing: Vec::new(),
            activities: Vec::new(),
            has_media_page: false,
            has_workshop_page: false,
            has_community_news_page: false,
            controller_summary: String::new(),
            developer_publisher: "Team Cherry".into(),
        }
    }

    fn run_detail_frame(
        bp: &mut BigPicture,
        model: &GameDetailModel,
        lb: bool,
        rb: bool,
        start: bool,
        press: bool,
    ) -> (Vec<Shape>, Option<GameDetailAction>) {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let ctx = egui::Context::default();
        ctx.data_mut(|d| {
            d.insert_temp(
                Id::unique("aurora_active_skin"),
                crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
            );
        });
        paint::set_reduced_motion_ctx(&ctx, true);

        let mut action = None;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                bp.focus.begin(ui, None, press);
                let (_, act) = draw_inner(
                    bp,
                    ui,
                    DetailDrawInput {
                        view,
                        top: view.top(),
                        scale: 1.0,
                        lb,
                        rb,
                        start,
                        glyph_family: GlyphFamily::SteamDeck,
                        logo_anchor: None,
                        interface_high_contrast: None,
                        steam_launcher: false, store_shots: Vec::new(),
                    },
                    model,
                );
                action = act;
            },
        );
        out.textures_delta.clear();
        (flatten_clipped_shapes(&out.shapes), action)
    }

    #[test]
    fn wave21b_detail_gear_is_the_only_owner_and_keeps_the_underlying_opener() {
        let model = sample_game_model(DetailTab::Activity);
        let mut bp = BigPicture::default();
        let gear = detail_gear_id(model.app_id);
        bp.focus.current = Some(gear);
        bp.open_game_gear_menu(model.app_id, 1.0);
        let (shapes, action) = run_detail_frame(&mut bp, &model, false, false, true, true);
        assert!(action.is_none());
        assert_eq!(bp.focus.current, Some(gear));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let face = compute_detail_hero_layout(view, view.top(), 40.0, false, false, 1.0).icon_btn_rects[1].unwrap();
        assert!(!shapes.iter().any(|s| matches!(s, Shape::Rect(r)
            if r.rect == face && r.fill == SpPalette::FOCUS_BG)));
        bp.close_game_gear_menu();
        assert_eq!(bp.focus.current, Some(gear));
    }

    #[test]
    fn inline_metadata_paints_narrow_first_and_following_columns_within_clip() {
        let mut model = sample_game_model(DetailTab::Activity);
        // Force the first column to its 180-point cap when the strip is wide
        // enough, so after the 20-point gap the following budget is exact.
        model.cloud_status = "W".repeat(64);
        model.last_played = "Now".into();
        model.play_time.clear();
        model.achievements_total = 0;
        model.compat_badge = DetailCompatBadge::Unknown;

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 240.0));
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        for s in [1.0, 1.5] {
            for (width, first_width, second_width) in [
                (60.0_f32, 60.0_f32, None),
                (63.99, 63.99, None),
                (56.0 + 20.0 + 55.99, 131.99, None),
                (56.0 + 20.0 + 56.0, 56.0, Some(56.0)),
                (200.0 + 55.5, 179.5, Some(56.0)),
                (200.0 + 56.0, 180.0, Some(56.0)),
                (200.0 + 64.0, 180.0, Some(64.0)),
            ] {
                let stats = Rect::from_min_size(pos2(32.0, 48.0), vec2(width * s, 48.0 * s));
                let parent_clip = Rect::from_min_max(
                    pos2(8.0, stats.top() + 2.0 * s),
                    pos2(screen.right() - 8.0, stats.bottom() - 2.0 * s),
                );
                let expected_clip = stats.intersect(parent_clip);
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ui| {
                        let painter = ui.painter().with_clip_rect(parent_clip);
                        paint_inline_metadata(&painter, stats, &model, DetailPaintStyle::for_frame(ui, s, None), None);
                    },
                );
                out.textures_delta.clear();
                let mut texts = Vec::new();
                for clipped in &out.shapes {
                    let mut shapes = Vec::new();
                    collect_shapes(&clipped.shape, &mut shapes);
                    for shape in shapes {
                        if let Shape::Text(text) = shape {
                            texts.push((clipped.clip_rect, text));
                        }
                    }
                }
                assert_eq!(texts.len(), if second_width.is_some() { 4 } else { 2 }, "{width}px at {s}x");
                assert_eq!(texts[1].1.galley.job.text, model.cloud_status);
                assert!(texts[1].1.galley.elided, "wide value must elide, not overflow");
                if second_width.is_some() {
                    assert_eq!(texts[3].1.galley.job.text, model.last_played);
                }

                for (idx, (clip, text)) in texts.into_iter().enumerate() {
                    let (expected_x, expected_width) = if idx < 2 {
                        (stats.left(), first_width * s)
                    } else {
                        (stats.left() + (first_width + 20.0) * s, second_width.unwrap() * s)
                    };
                    let column = Rect::from_min_max(pos2(expected_x, stats.top()),
                        pos2(expected_x + expected_width, stats.bottom()));
                    assert_eq!(clip, expected_clip.intersect(column), "{width}px at {s}x, text {idx}");
                    assert!((text.pos.x - expected_x).abs() < 0.01, "{width}px at {s}x, text {idx}");
                    // The galley cache rounds the wrap budget to integer points.
                    // The clip and column positions still use the unrounded layout.
                    assert_eq!(
                        text.galley.job.wrap.max_width,
                        expected_width.round(),
                        "{width}px at {s}x, text {idx}: cached wrap width"
                    );
                    let bounds = Rect::from_min_size(text.pos, text.galley.size());
                    // Epaint allows up to half a point of wrapping slack and
                    // then rounds the galley size; the actual clip stays exact.
                    assert!(
                        bounds.is_positive() && clip.expand(1.0).contains_rect(bounds),
                        "{width}px at {s}x, text {idx}: text {bounds:?} outside clip {clip:?}"
                    );
                    assert!(
                        text.visual_bounding_rect().intersect(clip).is_positive(),
                        "{width}px at {s}x, text {idx}: no visible glyphs inside {clip:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn wave35a_loaded_cover_does_not_gain_a_duplicate_title_when_logo_is_missing() {
        assert!(!show_detail_title_fallback(true, "长中文标题"));
        assert!(show_detail_title_fallback(false, "长中文标题"));
        assert!(!show_detail_title_fallback(false, " "));
    }

    #[test]
    fn wave25_detail_long_title_and_playtime_budget_survive_fractional_scale() {
        for s in [0.8, 1.0, 1.25, 1.5, 2.0] {
            let gap = STATS_GAP_PX * s;
            for w in [56.0, 60.0, 130.0, 154.0, 208.0, 360.0, 900.0] {
                let remaining = w * s;
                let cap = inline_metadata_cap(remaining, 3, gap, s);
                assert!(cap > 0.0 && cap <= remaining);
                if remaining >= 112.0*s + gap {
                    assert!(remaining - cap - gap >= 56.0*s - 0.01);
                }
            }
            let ctx = egui::Context::default();
            let safe = Rect::from_min_size(pos2(8.0, 4.0), vec2(136.0*s, 35.0*s));
            let _out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let r = paint_hero_title(ui.painter(), safe, "Long Game Title 这是游戏名称 ".repeat(6).as_str(), s);
                assert!(r.is_positive() && safe.contains_rect(r));
                assert!((r.bottom() - safe.bottom()).abs() < 0.01);
            });
        }
    }

    #[test]
    fn multiline_fallback_title_stays_inside_the_hero_safe_area() {
        let ctx = egui::Context::default();
        let safe = Rect::from_min_size(pos2(18.0, 10.0), vec2(180.0, 180.0));
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let one = paint_hero_title(ui.painter(), safe, "Game", 1.0);
            let two = paint_hero_title(ui.painter(), safe, "First\nSecond", 1.0);
            assert!(two.height() > one.height());
            for r in [one, two] {
                assert!(safe.contains_rect(r));
                assert!((r.bottom() - safe.bottom()).abs() < 0.001);
                assert!((r.left() - safe.left()).abs() < 0.001);
            }
        });
        out.textures_delta.clear();
    }

    #[test]
    fn w11_publisher_logo_uses_its_declared_anchor_without_moving_fallback_or_actions() {
        use LibraryLogoAnchor::*;
        let nearly = |a: f32,b: f32| (a - b).abs() < 1e-3;
        for (w, h, s) in [(640.0, 360.0, 1.0), (1280.0, 720.0, 1.0), (1920.0, 1080.0, 1.5)] {
            let header = 40.0 * s;
            let vp = Rect::from_min_max(pos2(0.0, header), pos2(w, h - header));
            let layout = compute_detail_hero_layout(vp, header, header, false, false, s);
            assert_eq!(layout.hero_rect.top(), 0.0);
            assert_eq!(layout.hero_rect.bottom(), layout.action_row_rect.top());
            assert_eq!(detail_logo_slot(&layout, None, false), (layout.logo_rect, Align2::LEFT_BOTTOM));
            assert_eq!(detail_logo_slot(&layout, Some(BottomLeft), false), (layout.logo_rect, Align2::LEFT_BOTTOM));
            assert_eq!(detail_logo_slot(&layout, Some(CenterCenter), true), (layout.logo_rect, Align2::LEFT_BOTTOM));
            for (anchor, align) in [
                (CenterTop, Align2::CENTER_TOP), (CenterCenter, Align2::CENTER_CENTER),
                (CenterBottom, Align2::CENTER_BOTTOM),
            ] {
                let (rect, used) = detail_logo_slot(&layout, Some(anchor), false);
                assert_eq!(used, align);
                assert!(layout.logo_band.expand(1e-3).contains_rect(rect));
                assert!(nearly(rect.center().x, layout.hero_rect.center().x));
                assert!(nearly(rect.width(), layout.logo_rect.width()));
                assert!(nearly(rect.height(), layout.logo_rect.height()));
                match anchor {
                    CenterTop => assert!(nearly(rect.top(), layout.logo_band.top())),
                    CenterCenter => assert!(nearly(rect.center().y, layout.logo_band.center().y)),
                    CenterBottom => assert!(nearly(rect.bottom(), layout.logo_band.bottom())),
                    BottomLeft => unreachable!(),
                }
            }
        }
    }

    #[test]
    fn hero_is_406px_behind_header_and_scroll_fades_top_bar() {
        let vp_1280 = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let layout_1280 = compute_detail_hero_layout(vp_1280, 40.0, 40.0, false, false, 1.0);
        assert_eq!(layout_1280.hero_rect.top(), 0.0);
        assert!(layout_1280.hero_rect.height() >= 336.0);
        assert!(layout_1280.hero_rect.height() <= SpMetrics::DETAIL_HERO_HEIGHT);
        assert_eq!(layout_1280.top_gradient_rect.top(), layout_1280.hero_rect.top());
        assert!(
            (layout_1280.top_gradient_rect.height() - SpMetrics::DETAIL_TOP_GRADIENT_HEIGHT).abs()
                < 1e-4
        );

        let vp_1920 = Rect::from_min_max(pos2(0.0, 40.0), pos2(1920.0, 1040.0));
        let layout_1920 = compute_detail_hero_layout(vp_1920, 40.0, 40.0, false, false, 1.0);
        assert_eq!(layout_1920.hero_rect.top(), 0.0);
        assert!((layout_1920.hero_rect.height() - SpMetrics::DETAIL_HERO_HEIGHT).abs() < 1e-4);
        assert!(
            (layout_1920.top_gradient_rect.height() - SpMetrics::DETAIL_TOP_GRADIENT_HEIGHT).abs()
                < 1e-4
        );

        // Dynamic scroll-fading Top Bar opacity: 0.0 at top -> DEFAULT_HEADER_BG_OPACITY.
        assert_eq!(detail_header_bg_opacity(0.0, 1.0), 0.0);
        assert_eq!(detail_header_bg_opacity(-24.0, 1.0), 0.0);
        assert!((detail_header_bg_opacity(70.0, 1.0) - DEFAULT_HEADER_BG_OPACITY * 0.5).abs() < 1e-4);
        assert!((detail_header_bg_opacity(140.0, 1.0) - DEFAULT_HEADER_BG_OPACITY).abs() < 1e-5);
        assert!((detail_header_bg_opacity(320.0, 1.0) - DEFAULT_HEADER_BG_OPACITY).abs() < 1e-5);
        assert!(detail_header_bg_opacity(140.0, 1.5) < DEFAULT_HEADER_BG_OPACITY);
        assert!((detail_header_bg_opacity(210.0, 1.5) - DEFAULT_HEADER_BG_OPACITY).abs() < 1e-5);

        // Non-finite guards.
        assert_eq!(detail_header_bg_opacity(f32::NAN, 1.0), 0.0);
        assert_eq!(detail_header_bg_opacity(f32::NEG_INFINITY, 1.0), 0.0);
        assert_eq!(detail_header_bg_opacity(f32::INFINITY, 1.0), DEFAULT_HEADER_BG_OPACITY);

        let nan_layout = compute_detail_hero_layout(
            Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(f32::INFINITY, 720.0)),
            f32::NAN,
            f32::NAN,
            false,
            false,
            f32::NAN,
        );
        assert!(primitives::rect_is_finite(nan_layout.hero_rect));
        assert!(primitives::rect_is_finite(nan_layout.top_gradient_rect));
        assert!(primitives::rect_is_finite(nan_layout.play_btn_rect));
    }

    #[test]
    fn w17_detail_landscape_hero_matches_reference_and_keeps_native_two_squares() {
        let clip = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let layout = compute_detail_hero_layout(clip, 72.0, 72.0, false, false, 1.8);
        assert_eq!(layout.hero_rect.top(), 0.0);
        assert!((layout.hero_rect.bottom() - 536.0).abs() < 1e-3);
        assert!((layout.play_btn_rect.top() - 564.8).abs() < 1e-3);
        assert_eq!(layout.icon_btn_rects.iter().flatten().count(), 2);
        assert!(layout.stats_rect.right() < layout.icon_btn_rects[0].unwrap().left());
        assert!(layout.stop_btn_rect.is_none());
        let small = Rect::from_min_max(pos2(0.0, 45.0), pos2(640.0, 315.0));
        let compact = compute_detail_hero_layout(small, 45.0, 45.0, true, true, 1.8);
        assert!(compact.hero_rect.height() <= 180.0);
        assert!(compact.stop_btn_rect.is_none());
        assert_eq!(compact.icon_btn_rects.iter().flatten().count(), 2);
    }

    #[test]
    fn w17_detail_hero_ui_extends_only_to_the_reserved_header() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(20.0, 72.0), pos2(1900.0, 1008.0));
        let layout = compute_detail_hero_layout(view, 72.0, 72.0, false, false, 1.8);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let mut body = super::super::super::menu::clipped_child(ui, view, view);
            let hero = detail_hero_ui(&mut body, view, layout.hero_rect, 72.0);
            assert_eq!(body.clip_rect(), view);
            assert_eq!(hero.clip_rect().top(), 0.0);
            assert_eq!(hero.clip_rect().left(), view.left());
            assert!(hero.clip_rect().bottom() < view.bottom());
            hero.painter().rect_filled(layout.hero_rect, 0.0, Color32::GREEN);
        });
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
            if r.fill == Color32::GREEN && s.clip_rect.top() == 0.0 && s.clip_rect.left() == 20.0)));
    }

    #[test]
    fn action_row_has_one_primary_and_two_icons_with_game_info_on_its_tab() {
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let layout = compute_detail_hero_layout(view, view.top(), 40.0, false, false, 1.0);

        // (a) Strictly 3 focusable controls on ONE horizontal row: Play 218×48px + 2×48×48px icons.
        assert!((layout.play_btn_rect.width() - SpMetrics::DETAIL_PLAY_MIN_WIDTH).abs() < 1e-3);
        assert!((layout.play_btn_rect.height() - SpMetrics::DETAIL_PLAY_HEIGHT).abs() < 1e-3);
        assert!(layout.stop_btn_rect.is_none());
        let icon_rects: Vec<Rect> = layout.icon_btn_rects.into_iter().flatten().collect();
        assert_eq!(icon_rects.len(), 2, "idle game must have strictly two right icon squares");
        for r in &icon_rects {
            assert!((r.width() - SpMetrics::DETAIL_ICON_BTN_SIZE).abs() < 1e-3);
            assert!((r.height() - SpMetrics::DETAIL_ICON_BTN_SIZE).abs() < 1e-3);
            assert!(
                (r.center().y - layout.play_btn_rect.center().y).abs() < 1e-3,
                "all action-row controls must sit on strictly ONE horizontal row"
            );
        }

        let model = sample_game_model(DetailTab::Activity);
        let mut bp = BigPicture::default();
        let (shapes, _) = run_detail_frame(&mut bp, &model, false, false, false, false);

        // Verify all three canonical action-row focus IDs exist and zero Stop/Favorite IDs exist.
        assert!(bp.focus.exists(detail_play_id(model.app_id)));
        assert!(bp.focus.exists(detail_controller_id(model.app_id)));
        assert!(!bp.focus.exists(detail_info_id(model.app_id)));
        assert!(bp.focus.exists(DetailTab::GameInfo.id()));
        assert!(bp.focus.exists(detail_gear_id(model.app_id)));
        assert!(!bp.focus.exists(detail_stop_id(model.app_id)));
        assert!(!bp.focus.exists(detail_favorite_id(model.app_id)));

        // Verify each of the three action-row controls + Start button emit the right intent.
        for (target_id, expected) in [
            (detail_play_id(model.app_id), GameDetailAction::PrimaryCta),
            (detail_controller_id(model.app_id), GameDetailAction::OpenController),
            (DetailTab::GameInfo.id(), GameDetailAction::SelectTab(DetailTab::GameInfo)),
            (detail_gear_id(model.app_id), GameDetailAction::OpenGearMenu),
        ] {
            let mut bp_act = BigPicture::default();
            bp_act.focus.current = Some(target_id);
            let (_, act) = run_detail_frame(&mut bp_act, &model, false, false, false, true);
            assert_eq!(act, Some(expected));
        }
        let mut bp_start = BigPicture::default();
        let (_, start_act) = run_detail_frame(&mut bp_start, &model, false, false, true, false);
        assert_eq!(start_act, Some(GameDetailAction::OpenGearMenu));

        // (c) ZERO Aurora 9-button text pills inside the action row.
        for shape in &shapes {
            let Shape::Text(ts) = shape else {
                continue;
            };
            let text_rect = Rect::from_min_size(ts.pos, ts.galley.size());
            if text_rect.intersect(layout.action_row_rect).is_positive() {
                let lower = ts.galley.job.text.to_lowercase();
                for forbidden in [
                    "manage",
                    "favorite",
                    "store",
                    "compatibility",
                    "controller",
                    "support",
                    "screenshots",
                    "news",
                ] {
                    assert!(
                        !lower.contains(forbidden),
                        "forbidden Aurora button pill {forbidden:?} found in action row: {:?}",
                        ts.galley.job.text
                    );
                }
            }
        }

        // (b) ZERO "Launch preview" / "Refresh launch preview" text shapes across ALL 4 tabs.
        for tab in DetailTab::ALL {
            let tab_model = sample_game_model(tab);
            let mut bp_tab = BigPicture::default();
            let (tab_shapes, _) = run_detail_frame(&mut bp_tab, &tab_model, false, false, false, false);
            for shape in &tab_shapes {
                let Shape::Text(ts) = shape else {
                    continue;
                };
                let lower = ts.galley.job.text.to_lowercase();
                assert!(
                    !lower.contains("launch preview") && !lower.contains("refresh launch"),
                    "forbidden Launch Preview text found on tab {tab:?}: {:?}",
                    ts.galley.job.text
                );
            }
        }
    }

    #[test]
    fn w10_detail_installed_play_uses_live_focus_and_preserves_real_activation() {
        use super::super::super::focus::{Dir, Focus, Place};
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let model = sample_game_model(DetailTab::Activity);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(720.0, 210.0));
        let button = Rect::from_min_size(pos2(30.0, 62.0), vec2(218.0, 48.0));
        let gear = Rect::from_min_size(pos2(602.0, 62.0), vec2(48.0, 48.0));
        let play_id = detail_play_id(model.app_id);
        let gear_id = detail_gear_id(model.app_id);
        let mut focus = Focus::default();
        focus.current = Some(gear_id);
        let mut frame = |time, dir, accept, events| {
            let mut hit = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(time), events, ..Default::default()
            }, |ui| {
                focus.begin(ui, dir, accept);
                hit = Some(detail_primary_cta_button(ui, &mut focus, play_id, button, screen, &model, DetailPaintStyle::for_frame(ui, 1.0, None)));
                let _ = focus.item(ui, gear_id, gear, screen, Place::Page);
                focus.end(&[play_id], play_id);
            });
            out.textures_delta.clear();
            let hit = hit.unwrap();
            let fill = flatten_clipped_shapes(&out.shapes).iter().find_map(|shape| match shape {
                Shape::Rect(r) if r.rect == button && r.fill != Color32::TRANSPARENT => Some(r.fill),
                _ => None,
            });
            let mouse_clicked = hit.response.is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
            (fill, hit.focused, hit.activated, mouse_clicked, focus.current)
        };
        let neutral = (Some(DETAIL_PLAY_IDLE_FACE), false, false, false, Some(gear_id));
        let focused = (Some(SpPalette::PLAY_GREEN), true, false, false, Some(play_id));
        assert_eq!(frame(1.0, None, false, vec![egui::Event::PointerMoved(gear.center())]), neutral);
        assert_eq!(frame(1.02, Some(Dir::Left), false, vec![]), focused);
        assert_eq!(frame(1.04, None, true, vec![]), (Some(SpPalette::PLAY_GREEN), true, true, false, Some(play_id)));
        assert_eq!(frame(1.06, Some(Dir::Right), false, vec![]), neutral);
        assert_eq!(frame(1.70, None, false, vec![egui::Event::PointerMoved(button.center())]), focused);
        let pointer = |pressed| egui::Event::PointerButton {
            pos: button.center(), button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(frame(1.72, None, false, vec![pointer(true)]), focused);
        assert_eq!(frame(1.76, None, false, vec![pointer(false)]), (Some(SpPalette::PLAY_GREEN), true, true, true, Some(play_id)));
    }

    #[test]
    fn w10_detail_play_face_does_not_recolor_downloads_resume_or_soundtracks() {
        use super::super::super::focus::Focus;
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 210.0));
        let button = Rect::from_min_size(pos2(30.0, 62.0), vec2(218.0, 48.0));
        for (mode, soundtrack, expected) in [
            (PrimaryCtaKind::Install, false, SpPalette::INSTALL_GRADIENT_START),
            (PrimaryCtaKind::Update, false, SpPalette::INSTALL_GRADIENT_START),
            (PrimaryCtaKind::Downloading { progress: 0.5, label: String::new() }, false, SpPalette::BLUE_8),
            (PrimaryCtaKind::Running { can_resume: true }, false, SpPalette::PLAY_GRADIENT_START),
            (PrimaryCtaKind::Play, true, SpPalette::GREYNEUTRAL_7),
        ] {
            let mut model = sample_game_model(DetailTab::Activity);
            model.is_soundtrack = soundtrack;
            model.primary_cta = mode;
            let mut focus = Focus::default();
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                focus.begin(ui, None, false);
                let hit = detail_primary_cta_button(ui, &mut focus, Id::new("test-cta"), button, screen, &model, DetailPaintStyle::for_frame(ui, 1.0, None));
                assert!(!hit.focused && !hit.activated);
            });
            out.textures_delta.clear();
            let flat = flatten_clipped_shapes(&out.shapes);
            assert!(flat.iter().any(|shape| match shape {
                Shape::Rect(r) => r.rect == button && r.fill == expected,
                Shape::Mesh(m) => m.vertices.iter().any(|v| button.contains(v.pos) && v.color == expected),
                _ => false,
            }), "visual style changed for {:?}, soundtrack={soundtrack}", model.primary_cta);
            assert!(!flat.iter().any(|shape| matches!(shape,
                Shape::Rect(r) if r.rect == button && r.fill == DETAIL_PLAY_IDLE_FACE
            )));
        }
    }

    #[test]
    fn w07_inline_achievement_counts_never_invent_progress() {
        assert_eq!(inline_achievement_progress(2, 0), None);
        assert_eq!(inline_achievement_progress(0, 2), Some((0, 0.0)));
        assert_eq!(inline_achievement_progress(1, 2), Some((1, 0.5)));
        assert_eq!(inline_achievement_progress(10, 2), Some((2, 1.0)));
    }

    #[test]
    fn w07_inline_progress_keeps_the_count_readable_at_compact_width() {
        assert_eq!(inline_progress_columns(24.1, 65.99, 1.0), None);
        assert_eq!(inline_progress_columns(24.1, 66.0, 1.0), Some((26.0, 32.0)));
        assert_eq!(inline_progress_columns(24.1, 160.0, 1.0), Some((26.0, 64.0)));
        assert_eq!(inline_progress_columns(35.5, 96.99, 1.5), None);
        assert_eq!(inline_progress_columns(35.5, 97.0, 1.5), Some((37.0, 48.0)));
        assert_eq!(inline_progress_columns(f32::NAN, 100.0, 1.0), None);
        assert_eq!(inline_progress_columns(25.0, 100.0, 0.0), None);
    }

    #[test]
    fn w07_detail_actions_paint_achievement_fill_only_when_it_fits() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 180.0));
        for (unlocked, total, width, is_soundtrack, expected) in [
            (1, 2, 120.0, false, Some(0.5)),
            (0, 2, 120.0, false, Some(0.0)),
            (8, 2, 120.0, false, Some(1.0)),
            (150, 200, 60.0, false, None),
            (5, 0, 120.0, false, None),
            (1, 2, 120.0, true, None),
        ] {
            let stats = Rect::from_min_size(pos2(32.0, 48.0), vec2(width, 48.0));
            let mut model = sample_game_model(DetailTab::Activity);
            model.cloud_status.clear();
            model.last_played.clear();
            model.play_time.clear();
            model.is_soundtrack = is_soundtrack;
            model.achievements_unlocked = unlocked;
            model.achievements_total = total;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_inline_metadata(ui.painter(), stats, &model, DetailPaintStyle::for_frame(ui, 1.0, None), None);
            });
            out.textures_delta.clear();
            let shapes = flatten_clipped_shapes(&out.shapes);
            let rectangles = |color| shapes.iter().filter_map(move |shape| match shape {
                Shape::Rect(r) if r.fill == color => Some(r.rect),
                _ => None,
            }).collect::<Vec<_>>();
            let tracks = rectangles(SpPalette::GREYNEUTRAL_8);
            let blue = rectangles(SpPalette::BLUE_8);
            let green = rectangles(SpPalette::PLAY_GREEN);
            assert_eq!(tracks.len(), expected.is_some() as usize);
            if total > 0 && !is_soundtrack {
                let count = format!("{}/{}", unlocked.min(total), total);
                assert!(shapes.iter().any(|shape| matches!(shape,
                    Shape::Text(text) if text.galley.text() == count.as_str())));
            }
            if let Some(frac) = expected {
                let track = tracks[0];
                assert!(stats.contains_rect(track));
                let fills = if frac == 1.0 { &green } else { &blue };
                assert_eq!(fills.len(), (frac > 0.0) as usize);
                if let [fill] = fills.as_slice() {
                    assert_eq!(fill.min, track.min);
                    assert!((fill.width() - track.width() * frac).abs() < 0.001);
                }
            } else {
                assert!(blue.is_empty() && green.is_empty());
            }
        }
    }

    #[test]
    fn compatibility_badge_is_drawn_inside_clickable_game_info_pill() {
        let mut model = sample_game_model(DetailTab::Activity);
        model.app_id = u32::MAX - 9;
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let mut frame = |time, events| {
            let mut intent = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(time), events, ..Default::default()
            }, |ui| {
                bp.focus.begin(ui, None, false);
                intent = draw_inner(&mut bp, ui, DetailDrawInput {
                    view, top: view.top(), scale: 1.0, lb: false, rb: false, start: false,
                    glyph_family: GlyphFamily::SteamDeck,
                    logo_anchor: None,
                    interface_high_contrast: None,
                    steam_launcher: false, store_shots: Vec::new(),
                }, &model).1;
            });
            out.textures_delta.clear();
            (flatten_clipped_shapes(&out.shapes), intent)
        };
        let (shapes, _) = frame(1.0, vec![]);
        let texts: Vec<_> = shapes.iter().filter_map(|shape| match shape {
            Shape::Text(text) => Some(text),
            _ => None,
        }).collect();
        let tab = texts.iter().find(|text| {
            text.galley.text() == DetailTab::GameInfo.label().to_uppercase()
        }).expect("Game Info tab label");
        let marks: Vec<_> = texts.iter().filter(|text| {
            text.galley.text() == icons::CHECK && (text.pos.y - tab.pos.y).abs() < 6.0
        }).collect();
        assert_eq!(marks.len(), 1, "exactly one compatibility mark on the tab strip");
        let mark = marks[0];
        assert!(mark.pos.x >= tab.pos.x + tab.galley.size().x);
        assert!(texts.iter().all(|text| !text.galley.text().contains(t!("Deck Verified"))));
        let click = mark.pos + mark.galley.size() * 0.5;
        let button = |pressed| egui::Event::PointerButton {
            pos: click, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(frame(1.04, vec![egui::Event::PointerMoved(click), button(true)]).1, None);
        assert_eq!(frame(1.09, vec![button(false)]).1, Some(GameDetailAction::SelectTab(DetailTab::GameInfo)));

        let mut unknown = sample_game_model(DetailTab::Activity);
        unknown.compat_badge = DetailCompatBadge::Unknown;
        let (shapes, _) = run_detail_frame(&mut BigPicture::default(), &unknown, false, false, false, false);
        assert!(shapes.iter().all(|shape| !matches!(shape,
            Shape::Text(text) if text.galley.text() == icons::CHECK && (text.pos.y - tab.pos.y).abs() < 6.0
        )));
    }

    #[test]
    fn lb_rb_cycles_official_four_detail_tabs() {
        assert_eq!(
            DetailTab::ALL,
            [
                DetailTab::Activity,
                DetailTab::YourStuff,
                DetailTab::Community,
                DetailTab::GameInfo,
            ]
        );
        assert_eq!(DetailTab::Activity.step(1), DetailTab::YourStuff);
        assert_eq!(DetailTab::YourStuff.step(1), DetailTab::Community);
        assert_eq!(DetailTab::Community.step(1), DetailTab::GameInfo);
        assert_eq!(DetailTab::GameInfo.step(1), DetailTab::Activity);
        assert_eq!(DetailTab::Activity.step(-1), DetailTab::GameInfo);
        assert_eq!(DetailTab::GameInfo.step(-1), DetailTab::Community);

        for (i, tab) in DetailTab::ALL.iter().enumerate() {
            assert_eq!(tab.index(), i);
            assert_eq!(DetailTab::from_index(i), *tab);
            assert!(!tab.label().is_empty());
        }

        let model = sample_game_model(DetailTab::Activity);
        let mut bp_rb = BigPicture::default();
        let (_, rb_act) = run_detail_frame(&mut bp_rb, &model, false, true, false, false);
        assert_eq!(rb_act, Some(GameDetailAction::SelectTab(DetailTab::YourStuff)));

        let mut bp_lb = BigPicture::default();
        let (_, lb_act) = run_detail_frame(&mut bp_lb, &model, true, false, false, false);
        assert_eq!(lb_act, Some(GameDetailAction::SelectTab(DetailTab::GameInfo)));
    }

    #[test]
    fn soundtrack_detail_never_exposes_play_uninstall_compat_or_controller() {
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let layout = compute_detail_hero_layout(view, view.top(), 40.0, true, true, 1.0);
        assert!(layout.stop_btn_rect.is_none(), "soundtrack must never show Stop button");
        assert!(layout.icon_btn_rects[0].is_some(), "soundtrack must have Favorite icon square");
        assert!(layout.icon_btn_rects[1].is_some(), "soundtrack must have Gear icon square");
        assert!(layout.icon_btn_rects[2].is_none(), "soundtrack must never expose 3rd icon square");

        for downloaded in [true, false] {
            for tab in DetailTab::ALL {
                let mut model = sample_soundtrack_model(tab, downloaded);
                // Even if an upstream caller passes a non-soundtrack CTA, the soundtrack guard must override it.
                if !downloaded && tab == DetailTab::GameInfo {
                    model.primary_cta = PrimaryCtaKind::Play;
                }
                let mut bp = BigPicture::default();
                let (shapes, _) = run_detail_frame(&mut bp, &model, false, false, false, false);

                assert!(bp.focus.exists(detail_play_id(model.app_id)));
                assert!(bp.focus.exists(detail_favorite_id(model.app_id)));
                assert!(bp.focus.exists(detail_gear_id(model.app_id)));
                assert!(!bp.focus.exists(detail_controller_id(model.app_id)));
                assert!(!bp.focus.exists(detail_info_id(model.app_id)));
                assert!(!bp.focus.exists(detail_stop_id(model.app_id)));

                let mut saw_expected_cta = false;
                let expected_cta = if downloaded {
                    t!("Browse files").to_lowercase()
                } else {
                    t!("Store Page").to_lowercase()
                };
                for shape in &shapes {
                    let Shape::Text(ts) = shape else {
                        continue;
                    };
                    let lower = ts.galley.job.text.to_lowercase();
                    if lower.contains(&expected_cta) {
                        saw_expected_cta = true;
                    }
                    for forbidden in [
                        "play",
                        "install",
                        "uninstall",
                        "controller",
                        "compatibility",
                        "properties",
                        "launch preview",
                    ] {
                        assert!(
                            !lower.contains(forbidden),
                            "soundtrack tab {tab:?} (downloaded={downloaded}) must NEVER expose {forbidden:?}, found {:?}",
                            ts.galley.job.text
                        );
                    }
                }
                assert!(
                    saw_expected_cta,
                    "soundtrack tab {tab:?} (downloaded={downloaded}) must render {expected_cta:?}"
                );
            }
        }
    }
}
