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
use super::primitives::{self, SpButtonKind, SpTabItem};

const HEADER_FADE_SCROLL_PX: f32 = 140.0;
const HERO_MIN_HEIGHT_PX: f32 = 336.0;
// The official landscape reference places the action row after a 536px hero
// on a 1920px canvas. Cap the old zoom-scaled preference, not the UI scale.
const HERO_MAX_LANDSCAPE_WIDTH_RATIO: f32 = 67.0 / 240.0;
const ACTION_ROW_PAD_Y_PX: f32 = 16.0;
const ACTION_ICON_GAP_PX: f32 = 10.0;
const STATS_GAP_PX: f32 = 20.0;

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
}

/// Compact friend-playing entry rendered inside `DetailTab::Activity`.
#[derive(Clone, Debug)]
pub(crate) struct DetailFriendPlaying {
    pub name: String,
    pub in_game_now: bool,
}

/// Compact achievement entry rendered inside `DetailTab::YourStuff`.
#[derive(Clone, Debug)]
pub(crate) struct DetailAchievementItem {
    pub name: String,
    pub unlocked: bool,
}

/// Complete read-only presentation model built by `screens::build_game_detail_model`.
/// **CRITICAL**: Contains NO `"Launch preview"` or `"Refresh launch preview"` fields —
/// those diagnostics live exclusively in `steam_ui::game_menus` (`Properties -> Compatibility`).
#[derive(Clone, Debug)]
pub(crate) struct GameDetailModel {
    pub app_id: AppId,
    pub name: String,
    pub is_soundtrack: bool,
    pub favorite: bool,
    pub active_tab: DetailTab,
    pub primary_cta: PrimaryCtaKind,
    pub cloud_status: String,
    pub last_played: String,
    pub play_time: String,
    pub compat_badge: DetailCompatBadge,
    pub compat_summary: String,
    pub achievements_unlocked: usize,
    pub achievements_total: usize,
    pub achievements: Vec<DetailAchievementItem>,
    pub dlc_count: usize,
    pub collections: Vec<String>,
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
    OpenSupport,
    OpenMedia,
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
    /// Strictly right-aligned `48×48px` icon-only squares (`[Controller, Gear]` for games;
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

    // Strictly ONE sleek horizontal Action Row (`padding: 16px 2.8vw`).
    let play_h = (SpMetrics::DETAIL_PLAY_HEIGHT * s).max(paint::MIN_HIT_TARGET_PX);
    let icon_side = (SpMetrics::DETAIL_ICON_BTN_SIZE * s).max(paint::MIN_HIT_TARGET_PX);
    let pad_y = ACTION_ROW_PAD_Y_PX * s;
    let row_h = play_h.max(icon_side) + pad_y * 2.0;
    let action_row_rect = Rect::from_min_size(
        pos2(safe_vp.left(), hero_rect.bottom()),
        vec2(safe_vp.width(), row_h),
    );
    let row_cy = action_row_rect.center().y;

    let play_w = (SpMetrics::DETAIL_PLAY_MIN_WIDTH * s)
        .min((inner_w * 0.45).max(paint::MIN_HIT_TARGET_PX))
        .max(paint::MIN_HIT_TARGET_PX);
    let play_btn_rect = Rect::from_min_size(
        pos2(inner_left, row_cy - play_h * 0.5),
        vec2(play_w, play_h),
    );

    let icon_gap = ACTION_ICON_GAP_PX * s;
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
    let stats_left = (left_after_cta + STATS_GAP_PX * s).min(right_before_icons);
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
    let s = primitives::sanitize_scale(input.scale);
    let view = input.view;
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
    let layout = compute_detail_hero_layout(
        view,
        top,
        header_h,
        model.is_soundtrack,
        show_stop_square,
        s,
    );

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
    paint_hero_banner(&hero_ui, &layout, model, input.logo_anchor, s);

    // 3. Strictly ONE horizontal Action Row: `[218×48px CTA] [Stop*] [Inline Metadata] [Icon Squares]`.
    let play_id = detail_play_id(model.app_id);
    bp.preferred = Some(play_id);
    let play_hit =
        detail_primary_cta_button(ui, &mut bp.focus, play_id, layout.play_btn_rect, clip, model, s);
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
    paint_inline_metadata(ui.painter(), layout.stats_rect, model, s);

    // Right-aligned `48×48px` icon-only squares (strictly ZERO text pills).
    if model.is_soundtrack {
        if let Some(fav_rect) = layout.icon_btn_rects[0] {
            let fav_hit = detail_icon_button(
                ui, &mut bp.focus, detail_favorite_id(model.app_id), fav_rect, clip, icons::STAR,
                if model.favorite { t!("Remove from Favorites") } else { t!("Add to Favorites") }, if model.favorite { SpPalette::AMBER } else { SpPalette::HIGH_EMPHASIS }, s,
            );
            if fav_hit.activated && action.is_none() {
                action = Some(GameDetailAction::ToggleFavorite);
            }
        }
        if let Some(gear_rect) = layout.icon_btn_rects[1] {
            let gear_hit = detail_icon_button(
                ui, &mut bp.focus, detail_gear_id(model.app_id), gear_rect, clip, icons::GEAR,
                t!("Manage"), SpPalette::HIGH_EMPHASIS, s,
            );
            if gear_hit.activated && action.is_none() {
                action = Some(GameDetailAction::OpenGearMenu);
            }
        }
    } else {
        if let Some(ctrl_rect) = layout.icon_btn_rects[0] {
            let ctrl_hit = detail_icon_button(
                ui, &mut bp.focus, detail_controller_id(model.app_id), ctrl_rect, clip, icons::CONTROLLER,
                t!("Controller layout"), SpPalette::HIGH_EMPHASIS, s,
            );
            if ctrl_hit.activated && action.is_none() {
                action = Some(GameDetailAction::OpenController);
            }
        }
        if let Some(gear_rect) = layout.icon_btn_rects[1] {
            let gear_hit = detail_icon_button(
                ui, &mut bp.focus, detail_gear_id(model.app_id), gear_rect, clip, icons::GEAR,
                t!("Manage"), SpPalette::HIGH_EMPHASIS, s,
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

    let top_rule = Rect::from_min_size(
        pos2(content_left, layout.action_row_rect.bottom()),
        vec2(content_w, (1.0 * s).max(1.0)),
    );
    primitives::sp_gradient_divider(
        ui.painter(),
        top_rule,
        SpPalette::GREYNEUTRAL_8.gamma_multiply(0.55),
    );

    let tab_bar_top = top_rule.bottom() + 8.0 * s;
    let tab_bar_h = (44.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let tab_bar_rect = Rect::from_min_size(
        pos2(content_left, tab_bar_top),
        vec2(content_w, tab_bar_h),
    );

    let tab_items: [SpTabItem<'_>; 4] = DetailTab::ALL.map(|tab| SpTabItem {
        id: tab.id(),
        label: tab.label(),
        count: match tab {
            DetailTab::Activity if !model.is_soundtrack && !model.friends_playing.is_empty() => {
                Some(model.friends_playing.len())
            }
            DetailTab::YourStuff if !model.is_soundtrack && model.achievements_total > 0 => {
                Some(model.achievements_unlocked)
            }
            _ => None,
        },
        unread_dot: matches!(tab, DetailTab::Activity)
            && !model.is_soundtrack
            && !model.activities.is_empty(),
    });

    let compat_addon = (!model.is_soundtrack && model.compat_badge != DetailCompatBadge::Unknown)
        .then(|| {
            let (icon, _, color) = model.compat_badge.meta();
            primitives::SpTabAddon { index: DetailTab::GameInfo.index(), icon, color }
        });
    if let Some(idx) = primitives::sp_tab_bar_with_addon(
        ui,
        &mut bp.focus,
        tab_bar_rect,
        clip,
        &tab_items,
        model.active_tab.index(),
        input.glyph_family,
        s,
        compat_addon,
    ) && action.is_none()
    {
        action = Some(GameDetailAction::SelectTab(DetailTab::from_index(idx)));
    }

    let tab_rule = Rect::from_min_size(
        pos2(content_left, tab_bar_rect.bottom() + 4.0 * s),
        vec2(content_w, (1.0 * s).max(1.0)),
    );
    primitives::sp_gradient_divider(
        ui.painter(),
        tab_rule,
        SpPalette::GREYNEUTRAL_8.gamma_multiply(0.65),
    );

    // 5. Active Lower Tab Content.
    let panel_area = Rect::from_min_size(
        pos2(content_left, tab_rule.bottom() + 14.0 * s),
        vec2(content_w, 1.0),
    );
    let (panel_h, panel_action) = match model.active_tab {
        DetailTab::Activity => draw_activity_tab(bp, ui, panel_area, clip, model, s),
        DetailTab::YourStuff => draw_your_stuff_tab(bp, ui, panel_area, clip, model, s),
        DetailTab::Community => draw_community_tab(bp, ui, panel_area, clip, model, s),
        DetailTab::GameInfo => draw_game_info_tab(bp, ui, panel_area, clip, model, s),
    };
    if action.is_none() {
        action = panel_action;
    }

    let total_height = (panel_area.top() + panel_h - top + 36.0 * s).max(view.height());
    (total_height, action)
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
            t!("Play").to_uppercase(),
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

fn detail_primary_cta_button(
    ui: &Ui, focus: &mut super::super::focus::Focus, id: Id, rect: Rect, clip: Rect,
    model: &GameDetailModel, s: f32,
) -> super::super::focus::Hit {
    let (icon, label, kind, progress) = resolve_primary_cta(model);
    if !model.is_soundtrack && matches!(model.primary_cta, PrimaryCtaKind::Play) {
        detail_installed_play_button(ui, focus, id, rect, clip, &label, s)
    } else {
        primitives::sp_button(ui, focus, id, rect, clip, icon, &label, kind, progress, s)
    }
}

const DETAIL_PLAY_IDLE_FACE: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 32);

/// The installed, non-running Play CTA uses the face of the actual focused state.
/// Keep this treatment local: downloads, Resume, soundtracks and all other
/// Steam-skin buttons still render through the shared primitive unchanged.
fn detail_installed_play_button(
    ui: &Ui, focus: &mut super::super::focus::Focus, id: Id, rect: Rect, clip: Rect,
    label: &str, s: f32,
) -> super::super::focus::Hit {
    use super::super::focus::{Hit, Place};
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
    if hit.focused {
        // Keep the existing crisp keyboard/controller focus outline.
        p.rect_stroke(
            rect.expand(1.5 * s), cr,
            Stroke::new((2.0 * s).max(1.5), SpPalette::FOCUS_BG), StrokeKind::Outside,
        );
    }

    let ink = SpPalette::HIGH_EMPHASIS;
    let icon = p.layout_no_wrap(icons::PLAY.to_owned(), w::font(18.0 * s), ink);
    let mut job = egui::text::LayoutJob::default();
    job.append(label, 0.0, egui::TextFormat {
        font_id: w::font_bold(SpTypography::PLAY_BUTTON * s),
        extra_letter_spacing: s,
        color: ink,
        ..Default::default()
    });
    let pad = 14.0 * s;
    let gap = 8.0 * s;
    job.wrap.max_width = (rect.width() - pad * 2.0 - icon.size().x - gap).max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    let title = p.layout_job(job);
    let total = icon.size().x + gap + title.size().x;
    let x = (rect.center().x - total * 0.5).max(rect.left() + pad);
    let y = rect.center().y;
    let clipped = p.with_clip_rect(rect.intersect(p.clip_rect()));
    let label_x = x + icon.size().x + gap;
    let icon_pos = Align2::LEFT_CENTER.anchor_size(pos2(x, y), icon.size()).min;
    let title_pos = Align2::LEFT_CENTER.anchor_size(pos2(label_x, y), title.size()).min;
    clipped.galley(icon_pos, icon, ink);
    clipped.galley(title_pos, title, ink);
    hit
}

/// Keep these exact glyph metrics local to the game action strip; the
/// 40px controller toolbar and the AuroraDefault button renderer are separate.
fn detail_icon_button(
    ui: &Ui, focus: &mut super::super::focus::Focus, id: Id, rect: Rect, clip: Rect,
    icon: &str, hint: &str, normal_ink: Color32, s: f32,
) -> super::super::focus::Hit {
    let mut hit = primitives::sp_button(ui, focus, id, rect, clip, None, "", SpButtonKind::IconSquare, None, s);
    let size = if icon == icons::CONTROLLER { 30.0 } else { 24.0 };
    let ink = if hit.focused { SpPalette::FOCUS_INK } else { normal_ink };
    ui.painter().with_clip_rect(ui.clip_rect().intersect(clip).intersect(rect)).text(
        rect.center(), Align2::CENTER_CENTER, icon, w::font(size * s), ink,
    );
    if let Some(response) = hit.response.take() {
        hit.response = Some(response.on_hover_text(hint));
    }
    hit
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

fn paint_hero_banner(
    ui: &Ui, layout: &GameDetailHeroLayout, model: &GameDetailModel,
    logo_anchor: Option<LibraryLogoAnchor>, s: f32,
) {
    let hero_rect = layout.hero_rect;
    if !primitives::rect_is_finite(hero_rect) {
        return;
    }

    let hero_url = crate::builtin::library::game_art_hero(model.app_id);
    let header_url = art::header(model.app_id);
    let loaded_hero = w::paint_cover_first(
        ui,
        hero_rect,
        &[hero_url.as_str(), header_url.as_str()],
        CornerRadius::ZERO,
    );
    let backdrop = loaded_hero.then(|| {
        if w::image_state(ui, &hero_url) == w::ImageState::Ready {
            hero_url.clone()
        } else {
            header_url.clone()
        }
    });
    super::chrome::remember_detail_backdrop(ui, model.app_id, hero_rect, backdrop);
    if !loaded_hero {
        primitives::sp_vertical_gradient(
            ui.painter(),
            hero_rect,
            SpPalette::GREYNEUTRAL_6,
            SpPalette::GREYNEUTRAL_2,
        );
    }

    // Layer 1: `.TopGradient` (`75px`, `rgba(0,0,0,0.5) -> transparent`) behind transparent Top Bar.
    primitives::sp_vertical_gradient(
        ui.painter(),
        layout.top_gradient_rect,
        SpPalette::BAR_TRANSLUCENT_BG,
        Color32::TRANSPARENT,
    );

    // Layer 2: Smooth bottom blend into `#0e141b` (`SpPalette::GREYNEUTRAL_2`).
    let fade_top = hero_rect.top() + hero_rect.height() * 0.42;
    let bottom_fade = Rect::from_min_max(pos2(hero_rect.left(), fade_top), hero_rect.max);
    primitives::sp_vertical_gradient(
        ui.painter(),
        bottom_fade,
        Color32::TRANSPARENT,
        SpPalette::GREYNEUTRAL_2,
    );

    // Existing user artwork and a missing product logo retain the local left-bottom preference.
    let logo_url = crate::builtin::library::game_art_logo(model.app_id);
    let local_override = logo_url.starts_with("file://") || hero_url.starts_with("file://");
    let (slot, align) = detail_logo_slot(layout, logo_anchor, local_override);
    if !w::paint_contain(ui, slot, &logo_url, align)
        && !model.name.is_empty()
    {
        paint_hero_title(ui.painter(), layout.logo_rect, &model.name, s);
    }
}

/// Anchor the measured galley, not a one-line font estimate: a wrapped
/// title must remain in the same bottom-left safe area as transparent artwork.
fn paint_hero_title(p: &Painter, safe: Rect, title: &str, s: f32) -> Rect {
    let size = (SpTypography::PAGE_TITLE * 1.85 * s).clamp(24.0 * s, 44.0 * s);
    let ink = SpPalette::HIGH_EMPHASIS;
    let mut job = egui::text::LayoutJob::simple(title.to_owned(), w::font_bold(size), ink, safe.width().max(1.0));
    job.wrap.max_rows = 2;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    let galley = p.layout_job(job);
    let bounds = Align2::LEFT_BOTTOM.anchor_size(safe.left_bottom(), galley.size());
    p.with_clip_rect(safe.intersect(p.clip_rect())).galley(bounds.min, galley, ink);
    bounds
}

fn paint_inline_metadata(p: &Painter, stats_rect: Rect, model: &GameDetailModel, s: f32) {
    if !primitives::rect_is_finite(stats_rect) || stats_rect.width() < 60.0 * s {
        return;
    }

    let mut entries: Vec<(String, String, Option<f32>)> = Vec::with_capacity(5);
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
        if !model.cloud_status.is_empty() {
            entries.push((
                t!("Steam Cloud").to_uppercase(),
                model.cloud_status.clone(),
                None,
            ));
        }
        if !model.last_played.is_empty() {
            entries.push((
                t!("Last played").to_uppercase(),
                model.last_played.clone(),
                None,
            ));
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

    if entries.is_empty() {
        return;
    }

    let label_font = w::font_bold(SpTypography::FIELD_DESC * s);
    let value_font = w::font_semibold(SpTypography::ACTIVITY_META * s);
    let col_gap = STATS_GAP_PX * s;
    let label_y = stats_rect.center().y - 9.0 * s;
    let value_y = stats_rect.center().y + 10.0 * s;
    let clipped = p.with_clip_rect(stats_rect.intersect(p.clip_rect()));

    let mut x = stats_rect.left();
    for (label, value, progress) in &entries {
        let remaining = stats_rect.right() - x;
        if remaining < 56.0 * s {
            break;
        }
        let lw = paint::text_width(p, label, label_font.clone());
        let vw = paint::text_width(p, value, value_font.clone());
        let hi = (180.0 * s).min(remaining);
        let lo = (64.0 * s).min(hi);
        let desired = if progress.is_some() { vw.ceil() + 72.0 * s + 1.0 } else { vw };
        let col_w = lw.max(desired).clamp(lo, hi);
        let meter = progress.and_then(|frac| inline_progress_columns(vw, col_w, s)
            .map(|(value_w, track_w)| (frac, value_w, track_w)));

        let _ = paint::line(
            &clipped,
            pos2(x, label_y),
            Align2::LEFT_CENTER,
            label,
            label_font.clone(),
            SpPalette::GREYNEUTRAL_11,
            col_w,
        );
        let _ = paint::line(
            &clipped,
            pos2(x, value_y),
            Align2::LEFT_CENTER,
            value,
            value_font.clone(),
            SpPalette::FIELD_LABEL,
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

fn draw_activity_tab(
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

    // Friends playing section.
    if !model.friends_playing.is_empty() {
        primitives::sp_section_header(
            ui.painter(),
            Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
            t!("Friends"),
            s,
        );
        y += header_h + 4.0 * s;
        for friend in model.friends_playing.iter().take(6) {
            let status = if friend.in_game_now {
                t!("In-Game")
            } else {
                t!("Playing now")
            };
            primitives::sp_row_info(
                ui.painter(),
                Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                &friend.name,
                status,
                s,
            );
            y += row_h;
        }
        y += 14.0 * s;
    }

    // Updates & News section.
    primitives::sp_section_header(
        ui.painter(),
        Rect::from_min_size(pos2(left, y), vec2(width, header_h)),
        t!("Updates"),
        s,
    );
    y += header_h + 4.0 * s;

    if model.has_community_news_page {
        let hit = primitives::sp_row_action(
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
        );
        if hit.activated && action.is_none() {
            action = Some(GameDetailAction::OpenCommunityNews);
        }
        y += row_h;
    }

    for (idx, item) in model.activities.iter().take(8).enumerate() {
        let sub = (!item.subtitle.is_empty()).then_some(item.subtitle.as_str());
        if let Some(news_idx) = item.open_news_index {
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
            primitives::sp_row_info(
                ui.painter(),
                Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                &item.name,
                state,
                s,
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

fn draw_community_tab(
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
    use super::*;
    use egui::Shape;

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

    fn sample_game_model(active_tab: DetailTab) -> GameDetailModel {
        GameDetailModel {
            app_id: 1145360,
            name: "Hades".into(),
            is_soundtrack: false,
            favorite: false,
            active_tab,
            primary_cta: PrimaryCtaKind::Play,
            cloud_status: "Up to date".into(),
            last_played: "Today".into(),
            play_time: "42.5 hours".into(),
            compat_badge: DetailCompatBadge::Verified,
            compat_summary: "Runs great on SteamOS".into(),
            achievements_unlocked: 24,
            achievements_total: 49,
            achievements: vec![
                DetailAchievementItem {
                    name: "Escaped Tartarus".into(),
                    unlocked: true,
                },
                DetailAchievementItem {
                    name: "Godlike".into(),
                    unlocked: false,
                },
            ],
            dlc_count: 1,
            collections: vec!["Favorites".into(), "Roguelikes".into()],
            friends_playing: vec![DetailFriendPlaying {
                name: "Alex".into(),
                in_game_now: true,
            }],
            activities: vec![DetailActivityItem {
                title: "Balance Update 1.38".into(),
                subtitle: "Update · Yesterday".into(),
                open_news_index: Some(0),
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
            is_soundtrack: true,
            favorite: true,
            active_tab,
            primary_cta: PrimaryCtaKind::SoundtrackBrowse { downloaded },
            cloud_status: String::new(),
            last_played: String::new(),
            play_time: String::new(),
            compat_badge: DetailCompatBadge::Unknown,
            compat_summary: String::new(),
            achievements_unlocked: 0,
            achievements_total: 0,
            achievements: Vec::new(),
            dlc_count: 0,
            collections: vec!["Audio".into()],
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
            for (width, second_width) in [
                (60.0_f32, None),
                (63.99, None),
                (200.0 + 55.99, None),
                (200.0 + 56.0, Some(56.0)),
                (200.0 + 64.0, Some(64.0)),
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
                        paint_inline_metadata(&painter, stats, &model, s);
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
                        (stats.left(), width.min(180.0) * s)
                    } else {
                        (stats.left() + 200.0 * s, second_width.unwrap() * s)
                    };
                    assert_eq!(clip, expected_clip, "{width}px at {s}x, text {idx}");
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
                hit = Some(detail_primary_cta_button(ui, &mut focus, play_id, button, screen, &model, 1.0));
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
                let hit = detail_primary_cta_button(ui, &mut focus, Id::new("test-cta"), button, screen, &model, 1.0);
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
                paint_inline_metadata(ui.painter(), stats, &model, 1.0);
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
