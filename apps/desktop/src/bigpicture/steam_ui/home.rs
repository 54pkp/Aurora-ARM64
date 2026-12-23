//! SteamOS Game Mode 1:1 Home Screen (`sp.js` `mod 20566` / `mod 39287` / `mod 62645`).
//!
//! Empirical Odin 3 / Steam Deck specifications enforced here:
//! - Full-bleed ambient blurred hero backdrop extending behind the transparent `40px`
//!   Top Bar with `.TopGradient` (`75px`), smooth bottom fade to `#0e141b`, dynamic
//!   scroll-fade (`0.0 -> 0.90` by `140px * s`), and VRAM cleanup via `bp.home_backdrop`.
//! - Recent Games carousel: first card strictly `460:215` (`1.5 * 460/215 * portrait_w`),
//!   subsequent cards strictly `2:3` (`172 × 258px` at `1280px` logical width), uniform
//!   `12px` card gap, subtle `2px` vertical `.FeaturedSeparator` between card `0` and `1`,
//!   and tail `GoToLibrary` (`2:3`) tile.
//! - Keep artwork free of UI text; an unloaded capsule shows a clipped, single-line game name
//!   instead. Unfocused cards have no label beneath. Two-pass paint draws the focused card last above neighbors
//!   with `.CarouselCapsuleBackgroundGlow`, up to 1.04x zoom (1.025x on the Odin featured card), sheen, `.FocusRing`, and a
//!   `52px` `.CarouselGameLabelWrapper` strictly beneath the focused game card only.
//! - Centered lower 3-tab strip (`What's New` / `Friends` / `Recommended`) flanked by
//!   vector `[LB]` / `[RB]` badges switching natively via `Frame::{lb, rb}` or activation.

use std::collections::VecDeque;

use egui::{
    Align2, Color32, CornerRadius, Id, Mesh, Painter, Pos2, Rect, Stroke, StrokeKind, Ui, pos2,
    vec2,
};
use i18n::t;
use model::{AppId, SteamId, art};
use ui::{icons, widgets as w};

use super::super::focus::{Focus, Hit, Place};
use super::super::paint::{self, GlyphFamily};
use super::super::steam_skin::{SpMetrics, SpMotion, SpPalette, SpTypography};
use super::super::{BigPicture, DEFAULT_HEADER_BG_OPACITY, Frame};
use super::library::gap15;
use super::primitives::{self, SpCapsuleStyle, SpTabItem};
#[path = "gap16_home.rs"]
pub(super) mod gap16;

const MAX_BACKDROP_LRU: usize = 6;

/// URI order only: the image loader still owns textures and can trim all of them on launch.
#[derive(Clone, Default)]
struct HomeBackdropLru(VecDeque<String>);

impl HomeBackdropLru {
    fn touch(&mut self, uri: &str) -> Option<String> {
        if self.0.back().is_some_and(|last| last == uri) {
            return None;
        }
        if let Some(index) = self.0.iter().position(|entry| entry == uri) {
            let entry = self.0.remove(index)?;
            self.0.push_back(entry);
            return None;
        }
        let evicted = if self.0.len() == MAX_BACKDROP_LRU { self.0.pop_front() } else { None };
        self.0.push_back(uri.to_owned());
        evicted
    }
}

fn sync_home_backdrop(ctx: &egui::Context, active: &mut Option<String>, next: Option<String>) {
    let id = Id::unique("steam-home-backdrop-lru");
    if next.is_some() && active.as_deref() == next.as_deref() {
        return;
    }
    if active.is_none() || next.is_none() {
        // Leaving Home can clear the active URI outside this module. Drop that session's
        // bookkeeping on return; never forget a URI which was just drawn in this frame.
        let old = ctx.data_mut(|d| d.remove_temp::<HomeBackdropLru>(id));
        if let Some(old) = old {
            for uri in old.0 {
                if Some(uri.as_str()) != next.as_deref() {
                    ctx.forget_image(&uri);
                }
            }
        } else if let Some(old) = active.as_deref() {
            ctx.forget_image(old);
        }
    }
    if let Some(uri) = next.as_deref() {
        let evicted = ctx.data_mut(|d| d.get_temp_mut_or_default::<HomeBackdropLru>(id).touch(uri));
        if let Some(uri) = evicted {
            ctx.forget_image(&uri);
        }
    }
    *active = next;
}

const HEADER_FADE_SCROLL_PX: f32 = 140.0;
// Home shows ambient color, not a second legible copy of the hero art.
const AMBIENT_MAX_EDGE_PX: f32 = 384.0;
const AMBIENT_ART_OPACITY: u8 = 31;
// The uncovered Odin resting reference is largely a blue-grey field.
// Preserve a little live art in that field, without letting a different
// game's thumbnail change the whole screen's apparent illumination.
const ODIN_RESTING_ART_OPACITY: f32 = 12.0;
// A single tiny repeating wallpaper layer, generated locally without assets.
const ODIN_RESTING_MOTIF_TILE: [usize; 2] = [240, 136];
const ODIN_RESTING_MOTIF_ALPHA: u8 = 22;
const FOCUS_WASH_MAX_ALPHA: f32 = 118.0;
const FEATURED_SEPARATOR_WIDTH_PX: f32 = 2.0;
const FEATURED_SEPARATOR_HEIGHT_RATIO: f32 = 230.0 / 258.0;
// Same-handheld Steam's Home strip uses the mid-size portrait preset, not
// the 172-point upper preset. Other pages and the user's zoom do not change.
const RECENTS_PORTRAIT_WIDTH: f32 = 144.0;
const RECENTS_GUTTER_VW: f32 = 0.024;
const LOWER_TABS_GAP: f32 = 8.0;
const POPULATED_TAB_BOTTOM_PAD: f32 = 24.0;
// At 1920x1080 the active wide capsule expands from about 695 x 325
// to 711 x 333 in the Odin reference, versus 4% in the shared painter.
const ODIN_FEATURED_ZOOM_BLEND: f32 = 0.625;

// ---------- Lower 3-Tab Strip Model ----------

/// Official SteamOS Home Screen lower 3-tab strip (`sp.js @ 10825460`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum HomeTab {
    #[default]
    WhatsNew,
    Friends,
    Recommended,
}

impl HomeTab {
    pub(crate) const ALL: [Self; 3] = [Self::WhatsNew, Self::Friends, Self::Recommended];

    pub(crate) const fn index(self) -> usize {
        match self {
            Self::WhatsNew => 0,
            Self::Friends => 1,
            Self::Recommended => 2,
        }
    }

    pub(crate) const fn from_index(idx: usize) -> Self {
        match idx % 3 {
            0 => Self::WhatsNew,
            1 => Self::Friends,
            _ => Self::Recommended,
        }
    }

    /// Cyclically step tab via `LB` (`-1`) or `RB` (`+1`).
    pub(crate) const fn step(self, delta: isize) -> Self {
        let len = Self::ALL.len() as isize;
        let next = (self.index() as isize + delta).rem_euclid(len) as usize;
        Self::from_index(next)
    }

    /// Official localized tab title (`t!("What's New|home")`, `t!("Friends")`, `t!("Recommended|home")`).
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::WhatsNew => t!("What's New|home"),
            Self::Friends => t!("Friends"),
            Self::Recommended => t!("Recommended|home"),
        }
    }

    pub(crate) fn id(self) -> Id {
        match self {
            Self::WhatsNew => Id::unique("bp-steam-home-tab-whats-new"),
            Self::Friends => Id::unique("bp-steam-home-tab-friends"),
            Self::Recommended => Id::unique("bp-steam-home-tab-recommended"),
        }
    }
}

// ---------- Read-Only Presentation View-Models ----------

/// View-model for a single game capsule in the Home "Recent Games" carousel.
#[derive(Clone, Debug)]
pub(crate) struct HomeCarouselCard {
    pub app_id: AppId,
    pub focus_id: Id,
    pub title: String,
    /// Rendered strictly underneath ONLY when focused (`.CarouselGameLabelWrapper`); NEVER overlaid on art!
    pub status_label: String,
    pub installed: bool,
    pub running: bool,
    pub soundtrack: bool,
    pub options_available: bool,
    pub friends_playing: usize,
}

/// View-model for a "What's New" event card (opens inline `Page::News`).
#[derive(Clone, Debug)]
pub(crate) struct HomeNewsCard {
    pub app_id: AppId,
    pub post_index: usize,
    pub title: String,
    pub summary: String,
    pub source_meta: String,
    pub image_urls: Vec<String>,
}

/// View-model for a friend activity card in the Home "Friends" tab.
#[derive(Clone, Debug)]
pub(crate) struct HomeFriendCard {
    pub steam_id: SteamId,
    pub name: String,
    pub status_text: String,
    pub game_app_id: Option<AppId>,
    pub owns_game: bool,
    pub avatar_hash: Option<String>,
    pub in_game: bool,
}

/// View-model for a Play Next (`owned_play_next = true`) or Store recommendation (`owned_play_next = false`) card.
#[derive(Clone, Debug)]
pub(crate) struct HomeRecommendedCard {
    pub app_id: AppId,
    pub title: String,
    pub subtitle: String,
    pub owned_play_next: bool,
}

/// Complete read-only Home Screen presentation model built by `screens::build_home_model`.
#[derive(Clone, Debug)]
pub(crate) struct HomeModel {
    pub installed_ready: bool,
    pub carousel: Vec<HomeCarouselCard>,
    pub active_tab: HomeTab,
    pub show_whats_new: bool,
    pub news_loading: bool,
    pub news: Vec<HomeNewsCard>,
    pub updates: Vec<HomeRecommendedCard>,
    pub popular: Vec<HomeRecommendedCard>,
    pub online_friends_count: usize,
    pub friends: Vec<HomeFriendCard>,
    pub recommended: Vec<HomeRecommendedCard>,
}

const NEWS_UPDATES: &str = "home-news-updates";
const NEWS_POPULAR: &str = "home-news-popular";

impl HomeModel {
    fn news_feed_focus(&self, id: Id) -> bool {
        id == HomeTab::WhatsNew.id() || id == news_store_id()
            || self.news.iter().any(|n| id == Id::unique(("bp-news", n.app_id, n.post_index)))
            || self.updates.iter().any(|c| id == Id::unique((NEWS_UPDATES, c.app_id)))
            || self.popular.iter().any(|c| id == Id::unique((NEWS_POPULAR, c.app_id)))
    }
    /// Options are for a live library game, not a soundtrack or a store-only card.
    fn focused_options_target(&self, focused: Option<Id>) -> Option<(Id, AppId)> {
        let id = focused?;
        self.carousel
            .iter()
            .find(|c| c.focus_id == id && c.options_available && !c.soundtrack && c.app_id != 0)
            .map(|c| (c.focus_id, c.app_id))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HomeFooter {
    Carousel { options: bool },
    LowerTabs,
}

/// Per-frame link between the real Home focus items and the single chrome footer.
#[derive(Default)]
pub(crate) struct HomeNavigation {
    pub(crate) first_focus: Option<Id>,
    lower_top: Option<f32>,
    news_anchor: Option<f32>,
    options: Option<(Id, AppId)>,
}

impl HomeNavigation {
    /// Keep the tab and the real store entry together during keyboard/pad navigation.
    /// Pointer or wheel navigation still uses the ordinary page scroller.
    pub(crate) fn news_reveal(&self, focus: &Focus) -> Option<f32> {
        self.news_anchor.filter(|_| !focus.by_pointer && focus.current.is_some_and(|id|
            id == HomeTab::WhatsNew.id() || id == news_store_id()))
    }
    pub(crate) fn footer(&self, focus: &Focus) -> HomeFooter {
        if self.lower_top.is_some_and(|top| {
            focus.focused().is_some_and(|(rect, place)| place == Place::Page && rect.center().y >= top)
        }) {
            HomeFooter::LowerTabs
        } else {
            HomeFooter::Carousel {
                options: self.options.is_some_and(|(id, _)| focus.current == Some(id)),
            }
        }
    }
}

/// Pure user intent returned by [`draw`] and executed by `screens::apply_home_action`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HomeAction {
    OpenGame(AppId),
    OpenOptions(AppId),
    OpenLibrary,
    OpenStore,
    SelectTab(HomeTab),
    OpenNews(AppId, usize),
    OpenFriend(SteamId),
    OpenStoreApp(AppId),
}

// ---------- Pure Carousel Layout Calculator (headlessly unit-testable) ----------

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct HomeCarouselCardLayout {
    pub index: usize,
    pub rect: Rect,
    /// `true` strictly for card `0` (`460:215` wide capsule).
    pub is_featured_wide: bool,
    /// `true` strictly for the tail `GoToLibrary` tile (`index == game_count`).
    pub is_go_to_library: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HomeCarouselLayout {
    pub gutter: f32,
    card_gap: f32,
    pub header_rect: Rect,
    pub strip_rect: Rect,
    /// Optional `2px` vertical `.FeaturedSeparator` between card `0` and card `1`.
    pub featured_separator: Option<Rect>,
    /// Reserved `52px * s` `.CarouselGameLabelWrapper` band immediately beneath `strip_rect`.
    pub label_band_rect: Rect,
    /// Total horizontal scrollable width (for `Scroller::clamp`).
    pub content_width: f32,
    /// All game cards (`0..game_count`) plus tail `GoToLibrary` card at index `game_count` (empty when `game_count == 0`).
    pub cards: Vec<HomeCarouselCardLayout>,
}

/// Compute exact SteamOS Home "Recent Games" carousel geometry (`sp.js @ 10435123`):
/// - Card `0`: strictly `460:215` (`featured_w = card_h * (460.0 / 215.0)`).
/// - Cards `1..game_count`: strictly `2:3` (`portrait_w × card_h`).
/// - Tail `GoToLibrary` card (`index == game_count`): strictly `2:3` (`portrait_w × card_h`).
/// - Uniform `12px * s` (`SpMetrics::CAROUSEL_CARD_GAP`) gap between cards.
pub(crate) fn compute_home_carousel_layout(
    viewport: Rect,
    top_y: f32,
    game_count: usize,
    scroll_x: f32,
    scale: f32,
) -> HomeCarouselLayout {
    compute_home_carousel_layout_with_gap(
        viewport, top_y, game_count, scroll_x, scale, SpMetrics::CAROUSEL_CARD_GAP,
    )
}

fn compute_home_carousel_layout_with_gap(
    viewport: Rect,
    top_y: f32,
    game_count: usize,
    scroll_x: f32,
    scale: f32,
    gap_points: f32,
) -> HomeCarouselLayout {
    let s = primitives::sanitize_scale(scale);
    let gap = gap_points * s;
    let safe_vp = if primitives::rect_is_finite(viewport) {
        viewport
    } else {
        Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))
    };
    let safe_top = if top_y.is_finite() { top_y } else { safe_vp.top() };
    let safe_scroll = if scroll_x.is_finite() {
        scroll_x.max(0.0)
    } else {
        0.0
    };

    let gutter = (safe_vp.width() * RECENTS_GUTTER_VW)
        .clamp(12.0 * s, (safe_vp.width() * 0.08).max(12.0 * s));
    let avail_w = (safe_vp.width() - 2.0 * gutter).max(1.0);
    let left_edge = safe_vp.left() + gutter;

    let header_h = 28.0 * s;
    let header_gap = 12.0 * s;

    // SteamOS portrait & featured-wide aspect formulas (`sp.js @ 10435123`),
    // scaling down proportionally only on ultra-narrow/ultra-short viewports while
    // preserving the exact `460:215` and `2:3` aspect ratios.
    let base_portrait_w = RECENTS_PORTRAIT_WIDTH * s;
    let max_featured_w = (avail_w * 0.92).max(120.0 * s);
    let max_portrait_by_w =
        max_featured_w / ((1.0 / SpMetrics::CAPSULE_PORTRAIT_ASPECT) * SpMetrics::HOME_FEATURED_ASPECT);
    let max_portrait_by_h =
        ((safe_vp.height() * 0.55).max(120.0 * s)) * SpMetrics::CAPSULE_PORTRAIT_ASPECT;
    let portrait_w = base_portrait_w
        .min(max_portrait_by_w)
        .min(max_portrait_by_h)
        .max(64.0 * s);
    let card_h = portrait_w / SpMetrics::CAPSULE_PORTRAIT_ASPECT;
    let featured_w = card_h * SpMetrics::HOME_FEATURED_ASPECT;

    let label_h = SpMetrics::CAROUSEL_LABEL_HEIGHT * s;
    let min_offset = 12.0 * s + header_h + header_gap;
    // Keep the hero open above the populated strip. Reserve the label and
    // lower tabs at the foot of the first viewport; the active tab's content
    // is the continuation of the same scroll page, not another first-screen
    // row. Anchor to the body height and subtract scrolling only via top_y.
    let tail = label_h + LOWER_TABS_GAP * s + home_tab_bar_height(s) + POPULATED_TAB_BOTTOM_PAD * s;
    let strip_offset = if game_count == 0 {
        min_offset
    } else {
        (safe_vp.height() - card_h - tail).max(min_offset)
    };
    let strip_top = safe_top + strip_offset;
    let header_rect = Rect::from_min_size(
        pos2(left_edge, strip_top - header_gap - header_h), vec2(avail_w, header_h),
    );
    let strip_rect = Rect::from_min_size(pos2(left_edge, strip_top), vec2(avail_w, card_h));
    let label_band_rect = Rect::from_min_size(
        pos2(left_edge, strip_rect.bottom()), vec2(avail_w, label_h),
    );

    if game_count == 0 {
        return HomeCarouselLayout {
            gutter,
            card_gap: gap,
            header_rect,
            strip_rect,
            featured_separator: None,
            label_band_rect,
            content_width: 0.0,
            cards: Vec::new(),
        };
    }

    let total_cards = game_count + 1; // 0..game_count games + GoToLibrary tail card
    let mut cards = Vec::with_capacity(total_cards);
    let mut cursor_x = left_edge - safe_scroll;

    for idx in 0..total_cards {
        let is_featured_wide = idx == 0;
        let is_go_to_library = idx == game_count;
        let w = if is_featured_wide { featured_w } else { portrait_w };
        let rect = Rect::from_min_size(pos2(cursor_x, strip_top), vec2(w, card_h));
        cards.push(HomeCarouselCardLayout {
            index: idx,
            rect,
            is_featured_wide,
            is_go_to_library,
        });
        cursor_x += w + gap;
    }

    let featured_separator = if cards.len() >= 2 {
        let sep_w = (FEATURED_SEPARATOR_WIDTH_PX * s).min(gap);
        let sep_h = (card_h * FEATURED_SEPARATOR_HEIGHT_RATIO).min(card_h);
        let mid_x = (cards[0].rect.right() + cards[1].rect.left()) * 0.5;
        let mid_y = strip_rect.center().y;
        Some(Rect::from_center_size(pos2(mid_x, mid_y), vec2(sep_w, sep_h)))
    } else {
        None
    };

    let content_width = featured_w + (game_count as f32) * (gap + portrait_w);

    HomeCarouselLayout {
        gutter,
        card_gap: gap,
        header_rect,
        strip_rect,
        featured_separator,
        label_band_rect,
        content_width,
        cards,
    }
}

fn home_tab_bar_height(s: f32) -> f32 {
    (44.0 * s).max(paint::MIN_HIT_TARGET_PX)
}

fn home_lower_panel_top(tab_bottom: f32, s: f32, has_recents: bool) -> f32 {
    let panel_gap = if has_recents { 20.0 } else { 14.0 };
    tab_bottom + 4.0 * s + (1.0 * s).max(1.0) + panel_gap * s
}

/// Dynamic Home Top Bar opacity (`0.0` at scroll top -> `DEFAULT_HEADER_BG_OPACITY` at `>= 140px * s`).
pub(crate) fn home_header_bg_opacity(scroll_y: f32, scale: f32) -> f32 {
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

/// Canonical focus ID for the tail `GoToLibrary` tile.
pub(crate) fn go_to_library_id() -> Id {
    Id::unique("bp-steam-home-go-to-library")
}

// ---------- Authoritative SteamOS Home Renderer ----------

struct HomeDrawInput {
    view: Rect,
    top: f32,
    scale: f32,
    now: f64,
    lb: bool,
    rb: bool,
    start: bool,
    glyph_family: GlyphFamily,
    reduced_motion: bool,
    odin_recents: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HomeAmbientTone {
    Legacy,
    OdinResting,
}

#[derive(Clone, Copy)]
enum HomeCaptionStyle {
    Legacy,
    Odin,
    OdinFeatured(Rect),
    OdinPortrait(Rect),
}

#[derive(Clone, Copy)]
enum HomeCapsuleArt {
    Featured,
    Portrait,
    OdinPortrait,
}

fn home_capsule_art(featured: bool, tone: HomeAmbientTone) -> HomeCapsuleArt {
    if featured {
        HomeCapsuleArt::Featured
    } else if tone == HomeAmbientTone::OdinResting {
        HomeCapsuleArt::OdinPortrait
    } else {
        HomeCapsuleArt::Portrait
    }
}

fn gamepad_recents_enabled(
    view: Rect, pixels_per_point: f32, odin_session: bool, pad_mode: bool, covered: bool,
    interface_high_contrast: impl FnOnce() -> bool,
) -> bool {
    // The carousel fits its cards to the logical viewport. Device identity
    // and framebuffer pixels do not change spacing or keyboard hit geometry.
    odin_session && pad_mode && !covered && primitives::rect_is_finite(view)
        && pixels_per_point.is_finite() && pixels_per_point > 0.0
        && !interface_high_contrast()
}

fn show_recents_heading(odin_recents: bool, ready: bool, scroll: f32) -> bool {
    // Use the ordinary populated gamepad reference at the top of Home.
    // Keep the heading during startup and when the user scrolls into the
    // section; the official restart capture also has a heading.
    !odin_recents || !ready || !scroll.is_finite() || scroll > 1.0
}

/// Authoritative SteamOS Game Mode Home Screen renderer invoked from `screens::home()`
/// when `bp.is_steam_skin()`. Returns `(total_content_height, Option<HomeAction>)`.
pub(crate) fn draw(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame<'_>,
    top: f32,
    model: &HomeModel,
) -> (f32, Option<HomeAction>) {
    let pad_mode = bp.effective_pad_mode(f.app.prefs.bigpicture_hints);
    let glyph_family = bp.active_glyph_family(pad_mode);
    let reduced_motion =
        f.app.prefs.bigpicture_instant_menus || paint::is_reduced_motion_ctx(ui.ctx());
    let covered = bp.in_game() || bp.osk_open() || bp.menu.is_some()
        || bp.quick_access.is_some() || bp.library_filter_drawer.is_some()
        || bp.cloud_conflict.is_open() || bp.activate_product.is_open() || bp.pin_modal_open()
        || bp.game_gear_menu.is_some();
    let odin_recents = gamepad_recents_enabled(
        f.view,
        ui.ctx().pixels_per_point(),
        bp.is_steam_skin(),
        pad_mode,
        covered,
        // The merged Decky setting also includes bright FPS-counter ink.
        // Home's rich layout, like the W20 chrome, follows actual UI contrast.
        || bp.settings.ensure_accessibility_loaded().high_contrast,
    );
    let captured_focus = bp.focus.current.is_none_or(|id| model.carousel.first().is_some_and(|c| c.focus_id == id)
        || model.news_feed_focus(id));
    let news_unit = if captured_focus && !covered && !bp.launch_dialog && bp.shortcut_picker.is_none()
        && ui.is_enabled() && ui.opacity() >= 0.99 && !f.app.demo && model.installed_ready
        && model.active_tab == HomeTab::WhatsNew && model.show_whats_new && !model.carousel.is_empty() {
        gap16::NewsBands::picture_unit(f.view.width(), f.view.height(), f.s).filter(|&u|
            bp.is_steam_skin() && primitives::rect_is_finite(f.view)
                && !bp.settings.ensure_accessibility_loaded().high_contrast
                && 75.0 * u >= paint::MIN_HIT_TARGET_PX)
    } else { None };
    let (mut lb, mut rb) = (f.lb, f.rb);
    if news_unit.is_some() && !model.news.is_empty() && super::super::handoff::focused(ui.ctx()) {
        let left = super::super::input::take_footer_key(ui.ctx(), egui::Key::F6);
        let right = super::super::input::take_footer_key(ui.ctx(), egui::Key::F7);
        if left || right { bp.gap6_keyboard_edge(); }
        lb |= left;
        rb |= right;
    }
    let show_large_art = f.app.prefs.bp_home_large_art || bp.in_game();
    draw_inner_with_art(
        bp,
        ui,
        HomeDrawInput {
            view: f.view,
            top,
            scale: f.s,
            now: f.now,
            lb,
            rb,
            start: f.start,
            glyph_family: if news_unit.is_some() && bp.gap6_keyboard_hints(f.app.prefs.bigpicture_hints) {
                GlyphFamily::Keyboard
            } else { glyph_family },
            reduced_motion,
            odin_recents: odin_recents || news_unit.is_some(),
        },
        model,
        show_large_art,
        news_unit,
        (!f.app.demo).then_some((
            &f.app.local.steam_root, f.app._rt.handle(), model::steam_id_to_account(f.app.state.steam_id),
        )),
    )
}

#[cfg(test)]
fn draw_inner(bp: &mut BigPicture, ui: &mut Ui, input: HomeDrawInput, model: &HomeModel) -> (f32, Option<HomeAction>) {
    draw_inner_with_art(bp, ui, input, model, true, None, None)
}

fn draw_inner_with_art(
    bp: &mut BigPicture,
    ui: &mut Ui,
    input: HomeDrawInput,
    model: &HomeModel,
    show_large_art: bool,
    news_unit: Option<f32>,
    portrait_art: Option<gap15::PortraitArt<'_>>,
) -> (f32, Option<HomeAction>) {
    let s = primitives::sanitize_scale(input.scale);
    let view = input.view;
    let top = input.top;
    bp.steam_home_navigation = HomeNavigation {
        first_focus: model.carousel.first().map(|c| c.focus_id)
            .or_else(|| model.installed_ready.then(empty_go_to_library_id)),
        ..Default::default()
    };

    // 1. Dynamic scroll-fading transparent Top Bar (`0.0` at top -> `0.90` at `>= 140px * s`).
    bp.set_header_bg_opacity(home_header_bg_opacity(view.top() - top, s));

    // Native `LB` / `RB` lower-tab switching.
    let mut action = if input.lb && !input.rb {
        Some(HomeAction::SelectTab(model.active_tab.step(-1)))
    } else if input.rb && !input.lb {
        Some(HomeAction::SelectTab(model.active_tab.step(1)))
    } else {
        None
    };

    // Base SteamOS `#0e141b` canvas extending behind the `40px` Top Bar.
    let header_h = super::chrome::header_height(view, s);
    let full_top = top - header_h;
    let min_canvas_h = (view.height() + header_h).max(760.0 * s);
    let canvas_rect = Rect::from_min_size(pos2(view.left(), full_top), vec2(view.width(), min_canvas_h));
    ui.painter()
        .rect_filled(canvas_rect, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2);

    let carousel_pos = bp.scroller("steam-home-carousel").pos;
    let layout = compute_home_carousel_layout(view, top, model.carousel.len(), carousel_pos, s);
    let strip_avail_w = (view.width() - 2.0 * layout.gutter).max(1.0);

    // 2. An empty recent-games strip must not hide independent news/friends/recommendations.
    if model.carousel.is_empty() {
        sync_home_backdrop(ui.ctx(), &mut bp.home_backdrop, None);
        if let Some(empty_action) = paint_empty_state(bp, ui, view, top, s, model.installed_ready)
            && action.is_none()
        {
            action = Some(empty_action);
        }
        let tab_top = top + 288.0 * s + (44.0 * s).max(paint::MIN_HIT_TARGET_PX) * 0.5;
        return draw_lower_tabs(bp, ui, &input, model, tab_top, strip_avail_w, action, None);
    }

    // 3. Ambient blurred hero backdrop tracking the focused carousel card, extending behind the Top Bar.
    let focused_game_idx = model.carousel.iter().position(|c| bp.focus.current == Some(c.focus_id));
    let focused_app_id = model.carousel[focused_game_idx.unwrap_or(0)].app_id;
    bp.bg_want = Some(focused_app_id);

    let hero_h = (view.height() * 0.62).max(340.0 * s);
    let hero_rect = Rect::from_min_size(pos2(view.left(), full_top), vec2(view.width(), hero_h));
    let hero_url = art::hero(focused_app_id);
    let header_url = art::header(focused_app_id);
    // The broad hero is still allowed to use game zero as its idle art.
    // The card wash is different: it follows only real focus on a visible
    // game, never the idle fallback, the page header or the library tail.
    let focus_wash = if input.odin_recents && ui.is_enabled() {
        home_focus_wash_rect(&layout, view, focused_game_idx, s)
    } else {
        None
    };
    let show_heading = show_recents_heading(input.odin_recents, model.installed_ready, view.top() - top);
    let ambient_tone = if ui.is_enabled() && !show_heading {
        HomeAmbientTone::OdinResting
    } else {
        HomeAmbientTone::Legacy
    };
    let backdrop_uri = if show_large_art {
        paint_home_ambient(ui, hero_rect, &[&hero_url, &header_url], focus_wash, ambient_tone)
    } else { None };
    // The first focused wide title owns this Hero; an empty, idle, lower-tab or
    // high-contrast view must retain the existing ambient layer.
    if show_large_art && input.odin_recents && focused_game_idx == Some(0) && ui.is_enabled()
        && let Some(unit) = super::gap5_picker::unit(bp,ui,view,s) {
        paint_gap5_featured_hero(ui,hero_rect,&hero_url,unit);
    }
    sync_home_backdrop(ui.ctx(), &mut bp.home_backdrop, backdrop_uri);
    // 4. Recent Games Carousel: wide first, portraits, then GoToLibrary.
    let carousel_scroll_x = bp.scroller("steam-home-carousel").pos;

    // The heading's space stays reserved. Not painting this label on the
    // normal first screen cannot move the games or their hit areas.
    let gap16_featured = news_unit.filter(|_| focused_game_idx == Some(0) && view.top() - top <= 1.0);
    if show_heading || gap16_featured.is_some() {
        paint::line(
            ui.painter(),
            layout.header_rect.left_center(),
            Align2::LEFT_CENTER,
            t!("Recent Games|home"),
            gap16_featured.map_or_else(|| w::font_bold(20.0 * s), |u| w::font_semibold(34.0*u)),
            if gap16_featured.is_some() { Color32::from_rgb(181,183,186) } else { SpPalette::HIGH_EMPHASIS },
            layout.header_rect.width(),
        );
    }

    let clip = ui.clip_rect();
    let extent = (layout.strip_rect.size(), layout.content_width);
    let extent_changed = ui.ctx().data_mut(|data| {
        let key = Id::unique("steam-home-carousel-extent");
        let before = data.get_temp::<(egui::Vec2, f32)>(key);
        data.insert_temp(key, extent);
        before.is_some_and(|before| before != extent)
    });
    let wheel_x = if ui.rect_contains_pointer(layout.strip_rect) {
        ui.input(|i| i.smooth_scroll_delta.x)
    } else {
        0.0
    };

    // Registration pass in reading order (`0..=game_count`).
    let mut registered: Vec<(HomeCarouselCardLayout, Id, Hit)> =
        Vec::with_capacity(layout.cards.len());
    for card_layout in &layout.cards {
        let focus_id = if card_layout.is_go_to_library {
            go_to_library_id()
        } else {
            model.carousel[card_layout.index].focus_id
        };
        if card_layout.index == 0 {
            bp.preferred = Some(focus_id);
        }
        let hit = bp.focus.item(ui, focus_id, card_layout.rect, clip, Place::Page);
        if !card_layout.is_go_to_library && let Some(response)=hit.response.as_ref() {
            let title=model.carousel[card_layout.index].title.trim();
            if !title.is_empty() { response.clone().on_hover_text(title); }
        }
        // A viewport or UI-scale change can hide a still-selected card
        // without producing a D-pad move. Follow only the non-pointer focus
        // and leave a manual wheel scroll on this frame alone.
        if hit.focused && (bp.focus.moved || (extent_changed && !bp.focus.by_pointer && wheel_x == 0.0)) {
            let start_x =
                card_layout.rect.left() - (view.left() + layout.gutter) + carousel_scroll_x;
            let end_x = start_x + card_layout.rect.width();
            bp.scroller("steam-home-carousel").reveal(
                start_x,
                end_x,
                strip_avail_w,
                card_layout.rect.width() * 0.35 + layout.card_gap,
            );
        }
        if hit.activated && action.is_none() {
            action = Some(if card_layout.is_go_to_library {
                HomeAction::OpenLibrary
            } else {
                HomeAction::OpenGame(model.carousel[card_layout.index].app_id)
            });
        }
        registered.push((*card_layout, focus_id, hit));
    }

    // Horizontal pointer wheel scrolling over the carousel strip.
    {
        let sc = bp.scroller("steam-home-carousel");
        if wheel_x != 0.0 {
            sc.target -= wheel_x;
        }
        sc.clamp(layout.content_width, strip_avail_w);
        sc.step(ui);
        // Geometry for this paint pass used the previous position. Ensure a
        // snapped position (including reduced motion) paints on the next pass.
        if sc.pos != carousel_scroll_x {
            ui.ctx().request_repaint();
        }
    }

    // Subtle `2px` vertical `.FeaturedSeparator` between card `0` and card `1`.
    if let Some(sep_rect) = layout.featured_separator
        && sep_rect.right() > clip.left() - 20.0 * s
        && sep_rect.left() < clip.right() + 20.0 * s
    {
        paint_vertical_featured_separator(ui.painter(), sep_rect);
    }

    let glow_dur = if input.reduced_motion {
        0.0
    } else {
        SpMotion::CAROUSEL_GLOW_SECS
    };
    let label_dur = if input.reduced_motion {
        0.0
    } else {
        SpMotion::CAROUSEL_LABEL_DELAY_SECS
    };

    // Pass 1: Paint all unfocused cards first, with no label beneath them.
    let mut focused_entry: Option<usize> = None;
    for (idx, (card_layout, focus_id, hit)) in registered.iter().enumerate() {
        if hit.focused {
            focused_entry = Some(idx);
            continue;
        }
        if !card_layout.is_go_to_library {
            // Seed label animation state to `0.0` while unfocused so focus entry animates cleanly.
            let _ = ui
                .ctx()
                .animate_bool_with_time(focus_id.with("sp-carousel-label"), false, label_dur);
        }
        if card_layout.rect.right() < clip.left() - 60.0 * s
            || card_layout.rect.left() > clip.right() + 60.0 * s
        {
            continue;
        }
        if card_layout.is_go_to_library {
            let _ = paint_go_to_library_tile(ui, card_layout.rect, hit, input.reduced_motion, s);
        } else {
            let card = &model.carousel[card_layout.index];
            let glow_t = ui
                .ctx()
                .animate_bool_with_time(focus_id.with("sp-carousel-glow"), false, glow_dur);
            let max_glow = if card_layout.is_featured_wide { 0.35 } else { 0.50 };
            let _ = paint_carousel_game_capsule_with_art(
                ui,
                card_layout.rect,
                card,
                home_capsule_art(card_layout.is_featured_wide, ambient_tone),
                hit,
                SpCapsuleStyle {
                    glow_alpha: glow_t * max_glow,
                    sheen_e: 0.0,
                    ring_sample: None,
                },
                s,
                portrait_art,
            );
        }
    }

    // Pass 2: Paint the focused card last, with metadata strictly below it.
    // Ordinary Odin Home narrows only the featured card's visual expansion.
    if let Some(entry_idx) = focused_entry {
        let (card_layout, focus_id, hit) = &registered[entry_idx];
        if card_layout.is_go_to_library {
            let shown =
                paint_go_to_library_tile(ui, card_layout.rect, hit, input.reduced_motion, s);
            bp.focus.ring_around_clipped(shown, SpMetrics::RADIUS_SM * s, clip.intersect(view));
        } else {
            let card = &model.carousel[card_layout.index];
            let glow_t = ui
                .ctx()
                .animate_bool_with_time(focus_id.with("sp-carousel-glow"), true, glow_dur);
            let max_glow = if card_layout.is_featured_wide { 0.35 } else { 0.50 };
            let sheen_e = if input.reduced_motion {
                1.0
            } else {
                ((input.now - bp.focus.changed_at) as f32 / 0.55).clamp(0.0, 1.0)
            };
            let odin_featured = input.odin_recents && card_layout.is_featured_wide;
            let art_rect = if odin_featured {
                odin_featured_painter_rect(
                    card_layout.rect, hit.glow, paint::is_reduced_motion_ctx(ui.ctx()),
                )
            } else {
                card_layout.rect
            };
            let shown = paint_carousel_game_capsule_with_art(
                ui,
                art_rect,
                card,
                home_capsule_art(card_layout.is_featured_wide, ambient_tone),
                hit,
                SpCapsuleStyle {
                    glow_alpha: glow_t * max_glow,
                    sheen_e,
                    ring_sample: None,
                },
                s,
                portrait_art,
            );
            if let Some(u) = gap16_featured {
                ui.painter().rect_stroke(shown.expand(3.0*u), CornerRadius::ZERO,
                    Stroke::new(2.5*u, Color32::from_white_alpha(118)), StrokeKind::Outside);
                bp.focus.hide_ring();
            } else if odin_featured && paint_odin_featured_focus(ui.painter(), shown, s) {
                bp.focus.hide_ring();
            } else {
                bp.focus.ring_around_clipped(shown, SpMetrics::RADIUS_SM * s, clip.intersect(view));
            }

            let label_t = if input.reduced_motion {
                1.0
            } else {
                ui.ctx()
                    .animate_bool_with_time(focus_id.with("sp-carousel-label"), true, label_dur)
                    .clamp(0.0, 1.0)
            };
            if label_t > 0.01 {
                let caption = if ambient_tone == HomeAmbientTone::OdinResting {
                    if odin_featured {
                        HomeCaptionStyle::OdinFeatured(shown)
                    } else {
                        HomeCaptionStyle::OdinPortrait(shown)
                    }
                } else if input.odin_recents {
                    HomeCaptionStyle::Odin
                } else {
                    HomeCaptionStyle::Legacy
                };
                paint_focused_carousel_label(
                    ui.painter(), layout.label_band_rect, card_layout.rect,
                    card, label_t, s, caption,
                );
            }
        }
    }

    let tab_top = layout.label_band_rect.bottom() + LOWER_TABS_GAP * s;
    draw_lower_tabs(bp, ui, &input, model, tab_top, strip_avail_w, action, news_unit)
}

/// Local geometry for the quiet Odin Home friends badge. Draw silhouettes
/// in the existing icon slot so count width and navigation stay unchanged.
fn paint_odin_home_friend_silhouettes(p: &Painter, slot: Rect, color: Color32) {
    let at = |x, y| pos2(
        slot.left() + x * slot.width(),
        slot.top() + y * slot.height(),
    );
    let person = |center: f32, head_y: f32, shoulder: f32, hem: f32, half: f32| {
        p.circle_filled(at(center, head_y), 0.141 * slot.width(), color);
        let outline = vec![
            at(center - half, hem),
            at(center - half, shoulder + 0.22),
            at(center - 0.91 * half, shoulder + 0.13),
            at(center - 0.64 * half, shoulder + 0.052),
            at(center - 0.29 * half, shoulder + 0.009),
            at(center, shoulder),
            at(center + 0.29 * half, shoulder + 0.009),
            at(center + 0.64 * half, shoulder + 0.052),
            at(center + 0.91 * half, shoulder + 0.13),
            at(center + half, shoulder + 0.22),
            at(center + half, hem),
        ];
        p.add(egui::Shape::convex_polygon(outline, color, Stroke::NONE));
    };
    // The shorter figure sits slightly above and to the right.
    person(0.765, 0.221, 0.459, 0.839, 0.209);
    person(0.263, 0.270, 0.527, 0.900, 0.238);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HomeTabRowStyle {
    Legacy,
    Resting,
    RestingSimplifiedChinese,
    NewsPane,
}

impl HomeTabRowStyle {
    fn for_home(resting: bool, simplified_chinese: bool) -> Self {
        if !resting {
            Self::Legacy
        } else if simplified_chinese {
            Self::RestingSimplifiedChinese
        } else {
            Self::Resting
        }
    }
}

fn odin_home_native_zh_label(
    p: &Painter,
    label: &egui::Galley,
    allow_native: bool,
    font_size: f32,
    scale: f32,
) -> Option<std::sync::Arc<egui::Galley>> {
    if !allow_native {
        return None;
    }
    let font = egui::FontId::new(font_size, ui::theme::odin_home_zh_label_family());
    let covered = p.fonts_mut(|f| {
        f.definitions().families.contains_key(&font.family) && f.has_glyphs(&font, &label.job.text)
    });
    if !covered {
        return None;
    }
    let candidate = p.layout_no_wrap(label.job.text.clone(), font, Color32::PLACEHOLDER);
    let size = candidate.size();
    let ink = candidate.mesh_bounds.translate(-size * 0.5);
    let limit = Rect::from_center_size(Pos2::ZERO, label.size() + vec2(2.0 * scale, 4.0 * scale));
    // Compose the measured label once with a real heavier face. Keep the
    // original advance, tab hit and adjoining icons, or retain the old label
    // entirely if the native metrics would spill into them.
    (candidate.rows.len() == 1 && limit.contains_rect(ink) && size.x <= limit.width())
        .then_some(candidate)
}

// One scroll offset and one focus owner for all three Home tabs. Coordinates
// are logical points, not physical pixels; offscreen items remain navigable.
mod home_tab_flow {
    pub(super) fn layout(
        w: f32,
        widths: &[f32],
        gap: f32,
        current: usize,
        prior: f32,
        reveal: bool,
    ) -> Option<(Vec<(f32, f32)>, f32)> {
        if !w.is_finite() || w <= 0.0 || widths.is_empty() {
            return None;
        }
        let mut end = 0.0;
        let mut cells = Vec::with_capacity(widths.len());
        for &natural in widths {
            if !natural.is_finite() || natural <= 0.0 {
                return None;
            }
            let x = if cells.is_empty() {
                0.0
            } else {
                end + gap.max(0.0)
            };
            end = x + natural.min(w);
            cells.push((x, end));
        }
        if end <= w {
            return None;
        }
        let mut offset = if prior.is_finite() { prior } else { 0.0 };
        if reveal {
            let (a, b) = cells[current.min(cells.len() - 1)];
            offset = offset.clamp((b - w).max(0.0), a.max(0.0));
        }
        offset = offset.clamp(0.0, end - w);
        for (a, b) in &mut cells {
            *a -= offset;
            *b -= offset;
        }
        Some((cells, offset))
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn localized_tabs_reveal_focused_item_in_both_directions_at_any_scale() {
            for w in [110.25, 320.0, 1280.0 / 1.5, 1280.0] {
                let mut previous = 0.0;
                for current in [0, 1, 2, 1, 0] {
                    let (cells, offset) = layout(
                        w,
                        &[w * 2.0, w * 0.8, w * 0.7],
                        9.0,
                        current,
                        previous,
                        true,
                    )
                    .unwrap();
                    assert!(cells.windows(2).all(|r| r[0].1 < r[1].0));
                    assert!(cells[current].0 >= -0.001 && cells[current].1 <= w + 0.001);
                    let (_, stable) =
                        layout(w, &[w * 2.0, w * 0.8, w * 0.7], 9.0, current, offset, true)
                            .unwrap();
                    assert!((stable - offset).abs() < 0.001);
                    previous = offset;
                }
            }
            assert!(layout(600.0, &[50.0, 100.0, 80.0], 9., 2, 999., true).is_none());
        }
        #[test]
        fn manual_scroll_clamps_and_next_focus_is_revealed() {
            let widths = [220., 200., 100.];
            let (cells, offset) = layout(170., &widths, 10., 0, 1000., false).unwrap();
            assert!((cells[2].1 - 170.).abs() < 0.001);
            let (first, reset) = layout(170., &widths, 10., 0, offset, true).unwrap();
            assert_eq!(reset, 0.0);
            assert_eq!(first[0], (0.0, 170.0));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn overflow_home_tabs(
    ui: &Ui,
    focus: &mut Focus,
    row: Rect,
    clip: Rect,
    tabs: &[SpTabItem<'_>],
    active: usize,
    s: f32,
    flank: f32,
    minimum_widths: Option<&[f32]>,
) -> Option<Option<usize>> {
    // Reserve shoulder controls in the wide painter when present. On overflow
    // the rail uses the whole row; shoulder input still selects the same tabs.
    let p = ui.painter();
    let font = w::font_bold(16.0 * s);
    let labels: Vec<_> = tabs
        .iter()
        .map(|t| {
            if let Some(n) = t.count.filter(|&n| n > 0) {
                format!("{}  {n}", t.label)
            } else {
                t.label.to_string()
            }
        })
        .collect();
    let widths: Vec<_> = tabs
        .iter()
        .zip(&labels)
        .enumerate()
        .map(|(idx, (tab, label))| {
            (paint::text_width(p, label, font.clone())
                + 32.0 * s
                + if tab.unread_dot { 12.0 * s } else { 0.0 })
            .max(paint::MIN_HIT_TARGET_PX)
            .max(minimum_widths.and_then(|w| w.get(idx)).copied().unwrap_or(0.0))
        })
        .collect();
    let gap = 10.0 * s;
    let room = (row.width() - flank.min(row.width() * 0.25)).max(1.0);
    let owner = focus
        .current
        .and_then(|id| tabs.iter().position(|t| t.id == id));
    let anchor = owner.unwrap_or(active);
    let state = ui.make_persistent_id("home-lower-tabs-horizontal-offset");
    let (old, prev, old_w) = ui
        .ctx()
        .data(|d| d.get_temp::<(f32, usize, f32)>(state))
        .unwrap_or((0., usize::MAX, 0.));
    let visible = row.intersect(clip).intersect(ui.clip_rect());
    let wheel = ui.input(|i| {
        if i.pointer.hover_pos().is_some_and(|p| visible.contains(p)) {
            i.smooth_scroll_delta.x
        } else {
            0.
        }
    });
    let reveal =
        anchor != prev || (old_w - room).abs() > 0.01 || (owner.is_some() && !focus.by_pointer);
    let (cells, offset) = home_tab_flow::layout(room, &widths, gap, anchor, old - wheel, reveal)?;
    ui.ctx()
        .data_mut(|d| d.insert_temp(state, (offset, anchor, room)));
    let start = row.center().x - room * 0.5;
    let visible = visible.intersect(Rect::from_min_max(
        pos2(start, row.top()),
        pos2(start + room, row.bottom()),
    ));
    let mut activated = None;
    for (i, ((a, b), tab)) in cells.into_iter().zip(tabs).enumerate() {
        let target = Rect::from_min_max(pos2(start + a, row.top()), pos2(start + b, row.bottom()));
        let hit = focus.item(ui, tab.id, target, visible, Place::Page);
        if hit.activated {
            activated = Some(i);
        }
        if let Some(r) = hit.response {
            r.on_hover_text(tab.label);
        }
        let cell = visible.intersect(target);
        if !cell.is_positive() {
            continue;
        }
        let ink = if hit.focused {
            focus.hide_ring();
            SpPalette::FOCUS_INK
        } else if i == active {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::GREYNEUTRAL_11
        };
        let painter = p.with_clip_rect(cell);
        if hit.focused {
            painter.rect_filled(
                target,
                primitives::corner_radius(4.0 * s),
                SpPalette::FOCUS_BG,
            );
        }
        let pad = (8.0 * s).min(target.width() * 0.1);
        let dot = if tab.unread_dot {
            (8.0 * s).min(target.width() * 0.15)
        } else {
            0.0
        };
        if dot > 0.0 {
            painter.circle_filled(
                pos2(target.right() - pad - dot * 0.5, target.center().y),
                dot * 0.35,
                SpPalette::BLUE_8,
            );
        }
        // Layout constrains advance, not the glyph mesh. Keep the same
        // hit cell, but never let an elided glyph paint into the dot lane.
        let label_left = target.left() + pad;
        let label_right = target.right() - pad - dot;
        let label_clip = cell.intersect(Rect::from_min_max(
            target.min, pos2(label_right, target.bottom()),
        ));
        if label_right > label_left && label_clip.is_positive() {
            paint::line(
                &painter.with_clip_rect(label_clip),
                pos2(label_left, target.center().y),
                Align2::LEFT_CENTER,
                &labels[i],
                font.clone(),
                ink,
                label_right - label_left,
            );
        }
    }
    Some(activated)
}

#[derive(Clone, Copy)]
struct HomeTabAddonMetrics {
    gap: f32,
    dot_diameter: f32,
    badge_height: f32,
    badge_pad: f32,
    badge_icon: f32,
    badge_icon_gap: f32,
    count_size: f32,
}

impl HomeTabAddonMetrics {
    fn measured(css: f32) -> Self {
        // Home goldens: 8 CSS px after the label, a 10 px dot, and
        // a 22 px badge with a 16 px icon and a 12 px bold live count.
        Self {
            gap: 8.0 * css,
            dot_diameter: 10.0 * css,
            badge_height: 22.0 * css,
            badge_pad: 5.5 * css,
            badge_icon: 16.0 * css,
            badge_icon_gap: 2.5 * css,
            count_size: 12.0 * css,
        }
    }

    fn legacy(s: f32) -> Self {
        Self {
            gap: 10.0 * s,
            dot_diameter: 12.5 * s,
            badge_height: 27.0 * s,
            badge_pad: 8.0 * s,
            badge_icon: 18.0 * s,
            badge_icon_gap: 5.0 * s,
            count_size: 14.0 * s,
        }
    }

    fn badge_width(self, count_width: f32) -> f32 {
        2.0 * self.badge_pad + self.badge_icon + self.badge_icon_gap + count_width
    }
}

// Odin's normal populated Home has a quiet three-item legend. Stick to the
// existing tab IDs, focus host and actions; the lower footer still advertises
// shoulder switching when it applies.
#[allow(clippy::too_many_arguments)]
fn draw_odin_home_tab_row(
    ui: &Ui,
    focus: &mut Focus,
    row: Rect,
    clip: Rect,
    tabs: &[SpTabItem<'_>],
    active: usize,
    family: GlyphFamily,
    scale: f32,
    style: HomeTabRowStyle,
) -> Option<usize> {
    if !primitives::rect_is_finite(row) || tabs.is_empty() {
        return None;
    }
    let s = primitives::sanitize_scale(scale);
    let p = ui.painter().with_clip_rect(row.intersect(clip));
    let p = &p;
    // The first-screen legend and the pinned pane are different states.
    // Only the pane uses the measured pills from home.tab.* and
    // home.newsinfo.scrolled (12px bold, 34px pill, 2px between pills).
    let news = style == HomeTabRowStyle::NewsPane;
    let css = super::chrome::home_css_unit(s);
    let metric = |golden, legacy| if news { golden * css } else { legacy * s };
    let tab_gap = metric(2.0, 31.0);
    let measured = HomeTabAddonMetrics::measured(css);
    let slot_addon = if news { measured } else { HomeTabAddonMetrics::legacy(s) };
    let resting = matches!(style, HomeTabRowStyle::Resting | HomeTabRowStyle::RestingSimplifiedChinese);
    // Match the first-screen marker boxes without resizing the established
    // localized focus slots or changing the painter for the pinned pane.
    let ink_addon = if resting { measured } else { slot_addon };
    let badge_h = ink_addon.badge_height.min(row.height());
    let label_font = w::font_bold(metric(12.0, 16.0));
    let count_font = w::font_bold(slot_addon.count_size);

    struct TabRun {
        label: std::sync::Arc<egui::Galley>,
        count: Option<std::sync::Arc<egui::Galley>>,
        content_w: f32,
        pill_w: f32,
    }
    let runs: Vec<_> = tabs.iter().map(|tab| {
        let label = p.layout_no_wrap(tab.label.to_string(), label_font.clone(), Color32::PLACEHOLDER);
        let count = tab.count.filter(|&n| n > 0).map(|n| {
            p.layout_no_wrap(n.to_string(), count_font.clone(), Color32::PLACEHOLDER)
        });
        let badge_w = count.as_ref().map_or(0.0, |g| {
            slot_addon.badge_width(g.size().x)
        });
        let content_w = label.size().x
            + if tab.unread_dot { slot_addon.gap + slot_addon.dot_diameter } else { 0.0 }
            + if badge_w > 0.0 { slot_addon.gap + badge_w } else { 0.0 };
        let pad_css = if tab.unread_dot || badge_w > 0.0 { 24.0 } else { 32.0 };
        let pill_w = content_w + pad_css * css;
        TabRun { label, count, content_w, pill_w }
    }).collect();
    let widths: Vec<_> = runs.iter()
        .map(|r| if news { r.pill_w.max(paint::MIN_HIT_TARGET_PX) } else { r.content_w })
        .collect();
    let total_w = widths.iter().sum::<f32>()
        + tab_gap * (tabs.len().saturating_sub(1) as f32);
    if let Some(action) = overflow_home_tabs(ui, focus, row, clip, tabs, active, s,
        if news { 96.0*s } else { 0.0 }, news.then_some(widths.as_slice())) { return action; }
    let cy = row.center().y + if news { 0.0 } else { 3.0 * s };
    if news {
        use super::glyphs::{self, GlyphStyle, SteamGlyph};
        let h = (20.5 * css).min(row.height() * 0.72);
        for (left, pad, key) in [(true, SteamGlyph::Lb, "F6"), (false, SteamGlyph::Rb, "F7")] {
            let glyph = if matches!(family, GlyphFamily::Keyboard) { SteamGlyph::KeyCap(key) } else { pad };
            let width = glyphs::measure_glyph(p, glyph, family, h, s);
            let x = if left { row.left() } else { row.right()-width };
            glyphs::paint_glyph(p, Rect::from_min_size(pos2(x,cy-h*0.5),vec2(width,h)),
                glyph, family, GlyphStyle::FooterLight, s);
        }
    }
    let mut slot_x = row.center().x - total_w * 0.5;
    let mut activated = None;
    for (idx, (tab, run)) in tabs.iter().zip(runs).enumerate() {
        let slot_w = widths[idx];
        let width = if news { slot_w } else { (run.content_w + 12.0 * s).max(paint::MIN_HIT_TARGET_PX) };
        let height = (44.0 * s).max(paint::MIN_HIT_TARGET_PX).min(row.height());
        let center = pos2(slot_x + slot_w * 0.5, cy);
        let target = Rect::from_center_size(center, vec2(width, height)).intersect(row);
        let pill = Rect::from_center_size(center, vec2(run.pill_w, (34.0 * css).min(height)))
            .intersect(target);
        let x = if news { pill.left() + 16.0 * css } else { slot_x };
        let hit = focus.item(ui, tab.id, target, clip.intersect(row), Place::Page);
        if hit.activated {
            activated = Some(idx);
        }
        if let Some(response) = hit.response {
            response.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        let ink = if hit.focused {
            focus.hide_ring();
            let (shape, radius) = if news { (pill, pill.height() * 0.5) } else { (target, 3.0 * s) };
            p.rect_filled(shape, primitives::corner_radius(radius), SpPalette::FOCUS_BG);
            if news { Color32::from_rgb(35, 38, 46) } else { SpPalette::FOCUS_INK }
        } else if news {
            if idx == active {
                p.rect_filled(pill, primitives::corner_radius(pill.height() * 0.5),
                    Color32::from_white_alpha(38));
                // The scrolled Home news pane uses white ink for the
                // selected tab while the content, not the tab, owns focus.
                Color32::WHITE
            } else {
                Color32::from_rgb(220, 222, 223)
            }
        } else if idx == active {
            SpPalette::GREYNEUTRAL_12
        } else {
            Color32::from_rgb(173, 181, 185)
        };
        let label_w = run.label.size().x;
        let native = odin_home_native_zh_label(
            p, &run.label, style == HomeTabRowStyle::RestingSimplifiedChinese && !hit.focused,
            label_font.size, s,
        );
        if let Some(native) = native {
            let pos = Align2::CENTER_CENTER.anchor_size(pos2(x + label_w * 0.5, cy), native.size()).min;
            p.galley(pos, native, ink);
        } else {
            let pos = Align2::LEFT_CENTER.anchor_size(pos2(x, cy), run.label.size()).min;
            p.galley(pos, run.label, ink);
        }
        let mut right = x + label_w;
        if tab.unread_dot {
            right += ink_addon.gap;
            let d = ink_addon.dot_diameter;
            p.circle_filled(
                pos2(right + d * 0.5, cy), d * 0.5,
                if news { Color32::from_rgb(26, 159, 255) } else { Color32::from_rgb(23, 125, 198) },
            );
            right += d;
        }
        if let Some(count) = run.count {
            let count = if resting {
                p.layout_no_wrap(count.job.text.clone(), w::font_bold(ink_addon.count_size), Color32::PLACEHOLDER)
            } else {
                count
            };
            let badge = Rect::from_min_size(
                pos2(right + ink_addon.gap, cy - badge_h * 0.5),
                vec2(ink_addon.badge_width(count.size().x), badge_h),
            );
            let reference = style != HomeTabRowStyle::Legacy && !hit.focused;
            // Match the official idle icon's neutral ink. The real numeric
            // count stays a little lighter for 4.62:1 contrast on the pill.
            let badge_ink = if news {
                Color32::from_rgb(220, 222, 223)
            } else if reference {
                Color32::from_rgb(187, 190, 193)
            } else {
                Color32::from_rgb(183, 208, 190)
            };
            p.rect_filled(
                badge, primitives::corner_radius(badge_h * 0.5),
                if news { Color32::from_rgb(35, 108, 57) } else { Color32::from_rgb(30, 86, 50) },
            );
            let icon_w = ink_addon.badge_icon;
            let icon_center = pos2(badge.left() + ink_addon.badge_pad + 0.5 * icon_w, cy);
            if reference {
                let icon = Rect::from_center_size(icon_center, vec2(icon_w, icon_w));
                // The pinned pane is not dimmed like the first-screen legend.
                let icon_ink = if news { badge_ink } else { Color32::from_rgb(169, 171, 174) };
                paint_odin_home_friend_silhouettes(p, icon, icon_ink);
            } else {
                p.text(icon_center, Align2::CENTER_CENTER, icons::USERS, w::font(icon_w), badge_ink);
            }
            let count_x = badge.left() + ink_addon.badge_pad + icon_w + ink_addon.badge_icon_gap;
            let count_pos =
                Align2::LEFT_CENTER.anchor_size(pos2(count_x, cy), count.size()).min;
            p.galley(count_pos, count, badge_ink);
        }
        slot_x += slot_w + tab_gap;
    }
    activated
}

fn draw_lower_tabs(
    bp: &mut BigPicture,
    ui: &mut Ui,
    input: &HomeDrawInput,
    model: &HomeModel,
    tab_bar_top: f32,
    strip_avail_w: f32,
    mut action: Option<HomeAction>,
    news_unit: Option<f32>,
) -> (f32, Option<HomeAction>) {
    let view = input.view;
    let top = input.top;
    let s = primitives::sanitize_scale(input.scale);
    let clip = ui.clip_rect();
    // 5. Lower Centered 3-Tab Strip (`What's New` / `Friends` / `Recommended`) flanked by `[LB]`/`[RB]`.
    let bands = news_unit.filter(|_| model.show_whats_new && !model.news.is_empty())
        .and_then(|u| gap16::NewsBands::fit(view.width(), u).map(|g| (u,g)));
    let content_w = bands.map_or_else(|| strip_avail_w.min(SpMetrics::CONTENT_MAX_WIDTH*s), |(_,g)| g.width);
    let content_left = bands.map_or(view.center().x-content_w*0.5, |(_,g)| view.left()+g.side);
    let tab_bar_h = bands.map_or_else(|| home_tab_bar_height(s), |(_,g)| g.tab_h);
    let tab_bar_rect =
        Rect::from_min_size(pos2(content_left, tab_bar_top), vec2(content_w, tab_bar_h));

    let tab_items: [SpTabItem<'_>; 3] = HomeTab::ALL.map(|tab| SpTabItem {
        id: tab.id(),
        label: tab.label(),
        count: match tab {
            HomeTab::Friends if model.online_friends_count > 0 => Some(model.online_friends_count),
            _ => None,
        },
        unread_dot: matches!(tab, HomeTab::WhatsNew) && model.show_whats_new && !model.news.is_empty(),
    });

    let odin_tabs = input.odin_recents && model.installed_ready && !model.carousel.is_empty();
    // Same first-screen, enabled state as the Odin resting carousel. Keep
    // the old legend art on scroll, UI coverage and non-reference states.
    let resting_badge =
        ui.is_enabled() && !show_recents_heading(odin_tabs, model.installed_ready, view.top() - top);
    let news_focus = bands.is_some() && bp.focus.current.is_some_and(|id| model.news_feed_focus(id));
    if news_focus && let Some((u,_)) = bands {
        let top = (tab_bar_top-10.0*u).max(view.top());
        let pane = Rect::from_min_max(pos2(view.left(),top), view.max);
        if pane.is_positive() {
            ui.painter().with_clip_rect(clip.intersect(view)).rect_filled(pane,CornerRadius::ZERO,
                Color32::from_rgb(12,16,20));
        }
    }
    let row_style = if news_focus { HomeTabRowStyle::NewsPane } else { HomeTabRowStyle::for_home(
        resting_badge, i18n::language() == i18n::Lang::SimplifiedChinese,
    ) };
    // The in-flow tab rectangle remains the layout/anchor reference. Only its
    // visual and hit rectangle sticks; the store banner and stories still scroll.
    let odin_news = odin_tabs && ui.is_enabled() && model.active_tab == HomeTab::WhatsNew
        && model.show_whats_new && !model.news.is_empty();
    let rail = NewsRail::layout(content_left, content_w, s, odin_news.then_some(view),
        bands.map(|(_, g)| g));
    let (visible_tabs, feed_clip) = rail.sticky_strip(tab_bar_rect, view, clip);
    let sticky = visible_tabs != tab_bar_rect;
    if sticky {
        let backing = Rect::from_min_max(view.min, pos2(view.right(), visible_tabs.bottom()));
        let color = if bands.is_some() { Color32::from_rgb(12, 16, 20) } else { SpPalette::GREYNEUTRAL_2 };
        ui.painter().rect_filled(backing, CornerRadius::ZERO, color);
    }
    let activated = if odin_tabs {
        draw_odin_home_tab_row(
            ui, &mut bp.focus, visible_tabs, clip, &tab_items, model.active_tab.index(),
            input.glyph_family, s, row_style,
        )
    } else if let Some(action) = overflow_home_tabs(ui, &mut bp.focus, visible_tabs, clip,
        &tab_items, model.active_tab.index(), s, 96.0*s, None) { action
    } else {
        primitives::sp_tab_bar(
            ui, &mut bp.focus, visible_tabs, clip, &tab_items, model.active_tab.index(),
            input.glyph_family, s,
        )
    };
    if let Some(idx) = activated && action.is_none() {
        action = Some(HomeAction::SelectTab(HomeTab::from_index(idx)));
    }

    // The ordinary first screen does not show a hard rule below the legend.
    // Keep the reserved divider space and show the previous divider when
    // scrolling to the lower panel or using another presentation.
    if !sticky && bands.is_none() && (!odin_tabs || view.top() - top > 1.0) {
        let divider_rect = Rect::from_min_size(
            pos2(content_left, tab_bar_rect.bottom() + 4.0 * s),
            vec2(content_w, (1.0 * s).max(1.0)),
        );
        primitives::sp_gradient_divider(
            ui.painter(),
            divider_rect,
            SpPalette::GREYNEUTRAL_8.gamma_multiply(0.65),
        );
    }

    // 6. Active Lower Tab Content Strip. Clip images, text, pointer hits and rings
    // below the pinned tabs together, without creating a separate page scroller.
    if sticky { ui.set_clip_rect(feed_clip); }
    let mut panel_top = home_lower_panel_top(tab_bar_rect.bottom(), s, !model.carousel.is_empty());
    if let Some((u,g)) = bands {
        bp.steam_home_navigation.news_anchor = Some(gap16::anchor(tab_bar_top, top, u));
        let banner = Rect::from_min_size(pos2(content_left, tab_bar_rect.bottom()+g.tab_gap),
            vec2(content_w,g.banner_h));
        if paint_news_store_entry(bp, ui, banner, feed_clip, u) && action.is_none() {
            action = Some(HomeAction::OpenStore);
        }
        panel_top = banner.bottom()+g.row_gap;
    }
    let (mut panel_h, panel_action) = match model.active_tab {
        HomeTab::WhatsNew => draw_whats_new_panel(
            rail,
            bp,
            ui,
            panel_top,
            feed_clip,
            model,
            input.reduced_motion,
            s,
        ),
        HomeTab::Friends => draw_friends_panel(
            bp,
            ui,
            content_left,
            panel_top,
            content_w,
            clip,
            model,
            input.reduced_motion,
            s,
        ),
        HomeTab::Recommended => draw_recommended_panel(
            bp,
            ui,
            content_left,
            panel_top,
            content_w,
            clip,
            model,
            input.reduced_motion,
            s,
        ),
    };
    if action.is_none() {
        action = panel_action;
    }

    if odin_news {
        for (key, heading, cards, wide_art) in [
            (NEWS_UPDATES, t!("Recently updated"), &model.updates, false),
            (NEWS_POPULAR, t!("Popular with your friends"), &model.popular, true),
        ] {
            if cards.is_empty() { continue; }
            panel_h += 28.0 * s;
            let (height, next) = news_continuation(bp, ui, rail, panel_top + panel_h,
                feed_clip, key, &heading, cards, wide_art, s);
            panel_h += height;
            if action.is_none() { action = next; }
        }
    }
    if sticky { ui.set_clip_rect(clip); }

    bp.steam_home_navigation.lower_top = Some(tab_bar_rect.top());
    let options = model.focused_options_target(bp.focus.current).filter(|_| {
        bp.focus.focused().is_some_and(|(rect, _)| rect.intersect(clip).is_positive())
    });
    bp.steam_home_navigation.options = options;
    if input.start && ui.is_enabled() && action.is_none() {
        action = options.map(|(_, app_id)| HomeAction::OpenOptions(app_id));
    }

    let mut total_height = (panel_top + panel_h - top + 36.0 * s).max(view.height());
    if let Some(a) = bp.steam_home_navigation.news_anchor { total_height = total_height.max(a + view.height()); }
    (total_height, action)
}

// ---------- Internal Painting Helpers ----------

/// Use only the existing all-over blur variant, at a bounded decode size.
/// The progressive game-detail blur intentionally leaves its top sharp.
fn home_ambient_uri(url: &str, size: egui::Vec2) -> Option<String> {
    if url.is_empty() || !size.x.is_finite() || !size.y.is_finite() || size.x <= 0.0 || size.y <= 0.0 {
        return None;
    }
    let downsample = (AMBIENT_MAX_EDGE_PX / size.x.max(size.y)).min(1.0);
    let mut uri = w::sized_url(url, (size * downsample).min(egui::Vec2::splat(AMBIENT_MAX_EDGE_PX)), true);
    if uri == url {
        return None; // No unblurred original for an unsupported or animated asset.
    }
    uri.push_str(w::BLUR_SUFFIX);
    Some(uri)
}

/// W135 broad Hero: roughly 1.60 viewport widths of live landscape art,
/// top anchored, with a two-stop luminance ramp. No captured UI or game IDs.
fn gap5_hero_mesh(texture: egui::load::SizedTexture, hero: Rect, clip: Rect, u: f32) -> Option<Mesh> {
    let tex = texture.size;
    if !primitives::rect_is_finite(hero) || !u.is_finite() || u <= 0.0
        || !tex.x.is_finite() || !tex.y.is_finite() || tex.y <= 0.0
        || !(2.4..=3.8).contains(&(tex.x / tex.y)) { return None; }
    let width = hero.width() * 1.60;
    let height = width * tex.y / tex.x;
    let origin = pos2(hero.center().x - width*0.5,hero.top()-4.0*u);
    let region = Rect::from_min_size(hero.min,vec2(hero.width(),(495.0*u).min(hero.height())));
    let visible = region.intersect(clip);
    if !primitives::rect_is_finite(visible) { return None; }
    let mut mesh = Mesh::with_texture(texture.id);
    let uv = |p: Pos2| pos2(((p.x-origin.x)/width).clamp(0.0,1.0),((p.y-origin.y)/height).clamp(0.0,1.0));
    for (y0,y1) in [(region.top(),region.top()+240.0*u),(region.top()+240.0*u,region.bottom())] {
        let band = Rect::from_min_max(pos2(region.left(),y0),pos2(region.right(),y1)).intersect(visible);
        if !band.is_positive() { continue; }
        let start = mesh.vertices.len();
        mesh.add_rect_with_uv(band,Rect::from_min_max(uv(band.min),uv(band.max)),Color32::WHITE);
        for v in &mut mesh.vertices[start..] {
            let phase = ((v.pos.y-region.top()) / (240.0*u)).clamp(0.0,1.0);
            v.color = Color32::from_gray((185.0 + 70.0*phase).round() as u8);
        }
    }
    (!mesh.vertices.is_empty()).then_some(mesh)
}

fn paint_gap5_featured_hero(ui: &Ui, rect: Rect, url: &str, unit: f32) {
    if url.is_empty() { return; }
    let uri = w::sized_url(url,vec2(1536.0,496.0),false);
    if let Ok(egui::load::TexturePoll::Ready { texture }) = ui.ctx()
        .try_load_texture(&uri,egui::TextureOptions::LINEAR,egui::load::SizeHint::default())
        && let Some(mesh) = gap5_hero_mesh(texture,rect,ui.clip_rect(),unit) {
        ui.painter().add(mesh);
    }
}

fn home_ambient_cover(
    texture: egui::load::SizedTexture, rect: Rect, clip: Rect, tone: HomeAmbientTone,
) -> Option<Mesh> {
    let visible = rect.intersect(clip);
    let tex = texture.size;
    if !primitives::rect_is_finite(rect) || !primitives::rect_is_finite(visible)
        || !tex.x.is_finite() || !tex.y.is_finite() || tex.x <= 0.0 || tex.y <= 0.0
    {
        return None;
    }
    let ta = tex.x / tex.y;
    let ra = rect.width() / rect.height();
    let crop = if ta > ra { vec2(ra / ta, 1.0) } else { vec2(1.0, ta / ra) };
    let uv0 = (egui::Vec2::splat(1.0) - crop) * 0.5;
    let to_uv = |point: Pos2| pos2(
        uv0.x + (point.x - rect.left()) / rect.width() * crop.x,
        uv0.y + (point.y - rect.top()) / rect.height() * crop.y,
    );
    let mut mesh = Mesh::with_texture(texture.id);
    mesh.add_rect_with_uv(
        visible,
        Rect::from_min_max(to_uv(visible.min), to_uv(visible.max)),
        Color32::from_white_alpha(AMBIENT_ART_OPACITY),
    );
    if tone == HomeAmbientTone::OdinResting {
        for vertex in &mut mesh.vertices {
            let x = (vertex.pos.x - rect.left()) / rect.width();
            let y = (vertex.pos.y - rect.top()) / rect.height();
            // Sample the true gradient at the clipped vertices instead of
            // unintentionally restarting the fade at the scissor edges.
            let mix = ODIN_RESTING_ART_OPACITY * (1.0 - 0.42 * x) * (1.0 - y);
            vertex.color = Color32::from_white_alpha(mix.round() as u8);
        }
    }
    Some(mesh)
}

fn paint_home_ambient_base(p: &Painter, rect: Rect) {
    let mid_y = rect.top() + rect.height() * 0.44;
    let night = Color32::from_rgb(20, 32, 45);
    let tint = Color32::from_rgb(21, 36, 50);
    w::gradient(p, Rect::from_min_max(rect.min, pos2(rect.right(), mid_y)), night, tint, false);
    w::gradient(
        p, Rect::from_min_max(pos2(rect.left(), mid_y), rect.max),
        tint, SpPalette::GREYNEUTRAL_2, false,
    );
}

fn paint_odin_resting_ambient(p: &Painter, rect: Rect) {
    // Low-frequency palette from stable Home captures (not game artwork or
    // a screenshot asset). One mesh also paints correctly for pending art.
    let columns = [0.0, 0.34, 0.67, 1.0];
    let rows = [
        (0.0, [[21, 35, 48], [19, 31, 43], [16, 26, 36], [15, 23, 32]]),
        (0.41, [[23, 39, 54], [20, 34, 47], [17, 28, 38], [15, 23, 32]]),
        (0.79, [[22, 38, 52], [19, 32, 44], [17, 26, 36], [15, 22, 30]]),
        (1.0, [[0; 3]; 4]),
    ];
    let bottom = rows.len() - 1;
    let width = columns.len();
    let mut mesh = Mesh::default();
    mesh.vertices.reserve(rows.len() * width);
    mesh.indices.reserve(bottom * (width - 1) * 6);
    for (row, (y, colors)) in rows.into_iter().enumerate() {
        for (x, [r, g, b]) in columns.into_iter().zip(colors) {
            let color = if row == bottom { SpPalette::GREYNEUTRAL_2 } else { Color32::from_rgb(r, g, b) };
            mesh.colored_vertex(
                pos2(rect.left() + x * rect.width(), rect.top() + y * rect.height()), color,
            );
        }
    }
    for row in 0..bottom {
        for column in 0..width - 1 {
            let tl = (row * width + column) as u32;
            let bl = tl + width as u32;
            mesh.add_triangle(tl, tl + 1, bl);
            mesh.add_triangle(tl + 1, bl + 1, bl);
        }
    }
    p.add(mesh);
}

fn resting_motif_pixel(kind: usize, p: egui::Vec2) -> bool {
    let dot = |x, y, r: f32| (p - vec2(x, y)).length_sq() <= r * r;
    let oval = |x: f32, y: f32, rx: f32, ry: f32| ((p.x - x) / rx).powi(2) + ((p.y - y) / ry).powi(2) <= 1.0;
    let stroke = |a: (f32, f32), b: (f32, f32), thickness: f32| {
        let a = vec2(a.0, a.1);
        let b = vec2(b.0, b.1);
        let d = b - a;
        let t = ((p - a).dot(d) / d.length_sq()).clamp(0.0, 1.0);
        (p - (a + t * d)).length_sq() <= thickness * thickness
    };
    let polygon = |v: &[(f32, f32)]| {
        let mut inside = false;
        for (&(ax, ay), &(bx, by)) in v.iter().zip(v.iter().cycle().skip(1)) {
            if (ay > p.y) != (by > p.y) && p.x < ax + (p.y - ay) * (bx - ax) / (by - ay) {
                inside = !inside;
            }
        }
        inside
    };
    match kind {
        0 => { // globe
            dot(0.0, 0.0, 0.83) && (!dot(0.0, 0.0, 0.65) || p.y.abs() < 0.09
                || (oval(0.0, 0.0, 0.42, 0.82) && !oval(0.0, 0.0, 0.26, 0.73)))
        }
        1 => { // controller, carved buttons
            let shell = oval(0.0, -0.08, 0.86, 0.49)
                || oval(-0.59, 0.26, 0.24, 0.41) || oval(0.59, 0.26, 0.24, 0.41);
            shell && !(dot(0.38, -0.14, 0.10) || dot(0.61, 0.02, 0.10)
                || stroke((-0.59, -0.04), (-0.29, -0.04), 0.06)
                || stroke((-0.44, -0.19), (-0.44, 0.11), 0.06))
        }
        2 => polygon(&[ // star
            (0.0,-0.86),(0.21,-0.30),(0.82,-0.24),(0.39,0.13),(0.48,0.74),
            (0.0,0.42),(-0.48,0.74),(-0.39,0.13),(-0.82,-0.24),(-0.21,-0.30),
        ]),
        3 => { // group
            dot(0.0, -0.49, 0.25) || dot(-0.61, -0.23, 0.19) || dot(0.61, -0.23, 0.19)
                || (p.y > 0.03 && p.y < 0.74
                    && (oval(-0.60, 0.42, 0.23, 0.39) || oval(0.60, 0.42, 0.23, 0.39)
                        || oval(0.0, 0.45, 0.32, 0.44)))
        }
        4 => { // music
            let note = dot(-0.29, 0.33, 0.18) || dot(0.25, 0.18, 0.17)
                || stroke((-0.17, 0.32), (-0.17, -0.38), 0.09)
                || stroke((0.37, 0.17), (0.37, -0.52), 0.09)
                || stroke((-0.17, -0.38), (0.37, -0.52), 0.11);
            dot(0.0,0.0,0.78) && !note
        }
        5 => polygon(&[ // crown
            (-0.78,-0.53),(-0.38,-0.17),(0.0,-0.67),(0.38,-0.17),(0.78,-0.53),
            (0.62,0.55),(-0.62,0.55),
        ]),
        6 => { // speech balloon
            let shell = dot(0.02, -0.09, 0.68) || polygon(&[(-0.46,0.29),(-0.70,0.66),(-0.12,0.51)]);
            shell && !(dot(-0.27,-0.08,0.10) || dot(0.01,-0.08,0.10) || dot(0.29,-0.08,0.10))
        }
        _ => { // player
            dot(0.0,-0.52,0.23) || (p.x.abs() < 0.37 && (-0.12..0.64).contains(&p.y))
                || stroke((-0.71,-0.21),(-0.15,0.29),0.13)
                || stroke((0.71,-0.21),(0.15,0.29),0.13)
        }
    }
}

fn odin_resting_motif_tile() -> egui::ColorImage {
    let [width, height] = ODIN_RESTING_MOTIF_TILE;
    let offsets = [(0.25,0.25),(0.75,0.25),(0.25,0.75),(0.75,0.75)];
    let mut pixels = vec![Color32::TRANSPARENT; width * height];
    for y in 0..height {
        let row = y / 17;
        let cy = (row as f32 + 0.5) * 17.0;
        let first = if row % 2 == 0 { 15.0 } else { 45.0 };
        for col in 0..4 {
            let cx = first + col as f32 * 60.0;
            let kind = (row * 5 + col * 3 + row / 2) % 8;
            for x in (cx as usize - 9)..=(cx as usize + 8) {
                let n = offsets.iter().filter(|(ox, oy)| {
                    let p = vec2(x as f32 + ox - cx, y as f32 + oy - cy) / 8.6;
                    resting_motif_pixel(kind, p)
                }).count();
                let alpha = ((n as u8 * ODIN_RESTING_MOTIF_ALPHA) + 2) / 4;
                if alpha > 0 {
                    pixels[y * width + x] = Color32::from_rgba_unmultiplied(70, 92, 120, alpha);
                }
            }
        }
    }
    egui::ColorImage::new(ODIN_RESTING_MOTIF_TILE, pixels)
}

fn home_resting_motif_texture(ctx: &egui::Context) -> egui::TextureId {
    let key = Id::unique("bp-odin-home-resting-motifs-v1");
    if let Some(texture) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(key)) {
        return texture.id();
    }
    let texture = ctx.load_texture(
        "home resting motifs", odin_resting_motif_tile(),
        egui::TextureOptions { wrap_mode: egui::TextureWrapMode::Repeat, ..egui::TextureOptions::LINEAR },
    );
    let tid = texture.id();
    ctx.data_mut(|d| d.insert_temp(key, texture));
    tid
}

fn paint_odin_resting_motifs(ui: &Ui, rect: Rect) {
    let band = Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + rect.height() * 0.84));
    let visible = band.intersect(ui.clip_rect());
    if !primitives::rect_is_finite(band) || !primitives::rect_is_finite(visible) {
        return;
    }
    // The tile repeats across the wallpaper, not each individual game card.
    // Scale with the view, preserve repeat phase under a scissor, and fade
    // to zero before content. No theme asset, URL request or new game state.
    let tile_w = band.width() * 0.25;
    let tile_h = tile_w * (ODIN_RESTING_MOTIF_TILE[1] as f32 / ODIN_RESTING_MOTIF_TILE[0] as f32);
    let knee = band.top() + band.height() * 0.65;
    let ys = [visible.top(), knee.clamp(visible.top(), visible.bottom()), visible.bottom()];
    let mut mesh = Mesh::with_texture(home_resting_motif_texture(ui.ctx()));
    for y in ys {
        let fade = ((band.bottom() - y) / (band.bottom() - knee)).clamp(0.0, 1.0);
        for x in [visible.left(), visible.right()] {
            let leftness = (x - band.left()) / band.width();
            let tint = ((232.0 - 128.0 * leftness) * fade).round() as u8;
            mesh.vertices.push(egui::epaint::Vertex {
                pos: pos2(x, y),
                uv: pos2((x - band.left()) / tile_w - 0.0375, (y - band.top()) / tile_h + 0.055),
                color: Color32::from_white_alpha(tint),
            });
        }
    }
    for row in 0..2 {
        if ys[row] < ys[row + 1] {
            let i = (row * 2) as u32;
            mesh.add_triangle(i, i + 1, i + 2);
            mesh.add_triangle(i + 1, i + 3, i + 2);
        }
    }
    ui.painter().add(mesh);
}

fn home_focus_wash_rect(
    layout: &HomeCarouselLayout, viewport: Rect, focused: Option<usize>, scale: f32,
) -> Option<Rect> {
    let card = layout.cards.get(focused?)?;
    if card.is_go_to_library || !primitives::rect_is_finite(viewport)
        || !card.rect.intersect(viewport).is_positive()
    {
        return None;
    }
    let s = primitives::sanitize_scale(scale);
    let wash = Rect::from_min_max(
        pos2(card.rect.left() - 62.0 * s, card.rect.bottom() - 20.0 * s),
        pos2(card.rect.right() + 108.0 * s, layout.label_band_rect.bottom() + 50.0 * s),
    );
    // Keep the unclipped bounds for a natural falloff at the screen edge.
    primitives::rect_is_finite(wash.intersect(viewport)).then_some(wash)
}

/// Soft, low-cost colour spill under the selected game, from the same
/// already-blurred texture as the hero. Sampling the central strip, with
/// transparent edges, avoids a second recognizable image under the caption.
fn home_focus_wash_mesh(texture: egui::load::SizedTexture, wash: Rect) -> Option<Mesh> {
    if !primitives::rect_is_finite(wash) || !texture.size.x.is_finite() || !texture.size.y.is_finite()
        || texture.size.x <= 0.0 || texture.size.y <= 0.0
    {
        return None;
    }
    let columns = [(0.0, 0.0), (0.17, 1.0), (0.44, 0.82), (0.72, 0.43), (1.0, 0.0)];
    let rows = [(0.0, 0.0), (0.26, 1.0), (0.58, 0.79), (0.80, 0.32), (1.0, 0.0)];
    let mut mesh = Mesh::with_texture(texture.id);
    mesh.vertices.reserve(columns.len() * rows.len());
    mesh.indices.reserve((columns.len() - 1) * (rows.len() - 1) * 6);
    for (v, vertical) in rows {
        for (u, horizontal) in columns {
            let alpha = (FOCUS_WASH_MAX_ALPHA * horizontal * vertical).round() as u8;
            mesh.vertices.push(egui::epaint::Vertex {
                pos: pos2(wash.left() + wash.width() * u, wash.top() + wash.height() * v),
                uv: pos2(0.20 + u * 0.60, 0.42 + v * 0.16),
                color: Color32::from_white_alpha(alpha),
            });
        }
    }
    let width = columns.len();
    for row in 0..rows.len() - 1 {
        for col in 0..width - 1 {
            let tl = (row * width + col) as u32;
            let tr = tl + 1;
            let bl = tl + width as u32;
            let br = bl + 1;
            mesh.add_triangle(tl, tr, br);
            mesh.add_triangle(tl, br, bl);
        }
    }
    Some(mesh)
}

/// One resident blurred candidate per Home; return even the pending URI so
/// the caller can retire it on title/viewport change. The optional focus
/// wash reuses that exact texture and never issues a second image request.
fn paint_home_ambient(
    ui: &Ui, rect: Rect, urls: &[&str], focus_wash: Option<Rect>, tone: HomeAmbientTone,
) -> Option<String> {
    let clip = ui.clip_rect();
    if !primitives::rect_is_finite(rect) {
        return None;
    }
    let hero_visible = rect.intersect(clip).is_positive();
    let wash = focus_wash.filter(|w| primitives::rect_is_finite(w.intersect(clip)));
    if !hero_visible && wash.is_none() {
        return None;
    }
    let p = ui.painter();
    if hero_visible {
        match tone {
            HomeAmbientTone::Legacy => paint_home_ambient_base(p, rect),
            HomeAmbientTone::OdinResting => {
                paint_odin_resting_ambient(p, rect);
                paint_odin_resting_motifs(ui, rect);
            }
        }
    }
    for url in urls {
        let Some(uri) = home_ambient_uri(url, rect.size()) else { continue };
        match ui.ctx().try_load_texture(&uri, egui::TextureOptions::LINEAR, egui::load::SizeHint::default()) {
            Ok(egui::load::TexturePoll::Ready { texture }) => {
                let mut used = false;
                if let Some(mesh) = home_ambient_cover(texture, rect, clip, tone) {
                    p.add(mesh);
                    if tone == HomeAmbientTone::Legacy {
                        let fade_y = rect.top() + rect.height() * 0.60;
                        w::gradient(
                            p, Rect::from_min_max(pos2(rect.left(), fade_y), rect.max),
                            Color32::TRANSPARENT, SpPalette::GREYNEUTRAL_2, false,
                        );
                    }
                    used = true;
                }
                if let Some(wash) = wash
                    && let Some(mesh) = home_focus_wash_mesh(texture, wash)
                {
                    p.with_clip_rect(wash.intersect(clip)).add(mesh);
                    used = true;
                }
                if used {
                    return Some(uri);
                }
            }
            Ok(egui::load::TexturePoll::Pending { .. }) => return Some(uri),
            Err(_) => {} // The local base is valid; try the alternate blurred cover.
        }
    }
    None
}

fn paint_vertical_featured_separator(p: &Painter, rect: Rect) {
    if !primitives::rect_is_finite(rect) {
        return;
    }
    let mut mesh = Mesh::default();
    mesh.vertices.reserve(6);
    mesh.indices.reserve(12);
    let edge = Color32::TRANSPARENT;
    let peak = SpPalette::FEATURED_SEPARATOR;
    let cy = rect.center().y;
    mesh.colored_vertex(pos2(rect.left(), rect.top()), edge);
    mesh.colored_vertex(pos2(rect.right(), rect.top()), edge);
    mesh.colored_vertex(pos2(rect.left(), cy), peak);
    mesh.colored_vertex(pos2(rect.right(), cy), peak);
    mesh.colored_vertex(pos2(rect.left(), rect.bottom()), edge);
    mesh.colored_vertex(pos2(rect.right(), rect.bottom()), edge);
    mesh.add_triangle(0, 1, 3);
    mesh.add_triangle(0, 3, 2);
    mesh.add_triangle(2, 3, 5);
    mesh.add_triangle(2, 5, 4);
    p.add(mesh);
}

/// Pre-compensate the shared painter without changing the actual card/focus
/// rect or the common 1.04x animation used elsewhere. Keep the same easing
/// and preserve reduced motion/idle exactly.
fn odin_featured_painter_rect(rect: Rect, glow: f32, reduced_motion: bool) -> Rect {
    if !primitives::rect_is_finite(rect) || reduced_motion || !glow.is_finite() || glow <= 0.0 {
        return rect;
    }
    let common = primitives::sp_capsule_card_rect(rect, glow, false);
    let common_zoom = common.width() / rect.width();
    if !common_zoom.is_finite() || common_zoom <= 1.0 {
        return rect;
    }
    let reference_zoom = 1.0 + (common_zoom - 1.0) * ODIN_FEATURED_ZOOM_BLEND;
    Rect::from_center_size(rect.center(), rect.size() * (reference_zoom / common_zoom))
}

fn paint_odin_featured_focus(p: &Painter, shown: Rect, s: f32) -> bool {
    let clip = p.clip_rect().intersect(shown);
    if !primitives::rect_is_finite(shown) || !clip.is_positive() {
        return false;
    }
    // A visible focus keyline without the external white halo that
    // obscures the gap between the wide and first portrait capsules.
    p.with_clip_rect(clip).rect_stroke(
        shown,
        primitives::corner_radius(SpMetrics::RADIUS_SM * s),
        Stroke::new((0.88 * s).max(1.0), Color32::from_white_alpha(190)),
        StrokeKind::Inside,
    );
    true
}

#[cfg(test)]
fn paint_carousel_game_capsule(
    ui: &Ui, rect: Rect, card: &HomeCarouselCard, art_mode: HomeCapsuleArt,
    hit: &Hit, style: SpCapsuleStyle, s: f32,
) -> Rect {
    paint_carousel_game_capsule_with_art(ui, rect, card, art_mode, hit, style, s, None)
}

#[allow(clippy::too_many_arguments)]
fn paint_carousel_game_capsule_with_art(
    ui: &Ui,
    rect: Rect,
    card: &HomeCarouselCard,
    art_mode: HomeCapsuleArt,
    hit: &Hit,
    style: SpCapsuleStyle,
    s: f32,
    portrait_art: Option<gap15::PortraitArt<'_>>,
) -> Rect {
    let placeholder = |p: &Painter, shown: Rect| {
        let title = card.title.trim();
        let bounds = shown.shrink(10.0 * s);
        if !bounds.is_positive() {
            return;
        }
        let clip = p.clip_rect().intersect(bounds);
        if !clip.is_positive() {
            return;
        }
        if title.is_empty() {
            // No cover AND no title: use a neutral game glyph, never invent a title.
            p.with_clip_rect(clip).text(clip.center(), Align2::CENTER_CENTER, icons::CONTROLLER,
                w::font((20.0*s).min(clip.width()).min(clip.height())), SpPalette::GREYNEUTRAL_11);
            return;
        }
        paint::line(
            &p.with_clip_rect(clip),
            clip.center(),
            Align2::CENTER_CENTER,
            title,
            w::font_semibold(16.0 * s),
            SpPalette::HIGH_EMPHASIS,
            clip.width(),
        );
    };
    match art_mode {
        HomeCapsuleArt::Featured => {
            let capsule = art::capsule(card.app_id);
            let header = art::header(card.app_id);
            let hero = art::hero(card.app_id);
            let urls = [header.as_str(), hero.as_str(), capsule.as_str()];
            primitives::sp_capsule_card_with_placeholder(ui, rect, &urls, hit, style, s, placeholder)
        }
        // Request the Steam portrait through its usual sized-image/cache path.
        // A missing poster is not a reason to crop or dress up a wide Header.
        HomeCapsuleArt::Portrait | HomeCapsuleArt::OdinPortrait => {
            let urls = gap15::portrait_urls(ui, portrait_art, card.app_id, rect);
            let refs: Vec<_> = urls.iter().map(String::as_str).collect();
            if matches!(art_mode, HomeCapsuleArt::OdinPortrait) && !hit.focused
                && (0.0..=0.01).contains(&hit.glow) && (0.0..=0.01).contains(&style.glow_alpha)
            {
                primitives::sp_capsule_card_odin_idle_portrait(ui, rect, &refs, hit, style, s, placeholder)
            } else {
                primitives::sp_capsule_card_with_placeholder(ui, rect, &refs, hit, style, s, placeholder)
            }
        }
    }
}

fn paint_go_to_library_tile(
    ui: &Ui,
    rect: Rect,
    hit: &Hit,
    reduced_motion: bool,
    s: f32,
) -> Rect {
    let shown = primitives::sp_capsule_card_rect(rect, hit.glow, reduced_motion);
    if !primitives::rect_is_finite(shown) {
        return shown;
    }
    let p = ui.painter();
    let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);

    // Base fill + `313deg` diagonal `#333333ab -> #555555ab` gradient (`mod 20566`).
    p.rect_filled(shown, cr, SpPalette::GO_TO_LIBRARY_START);
    let mid = w::mix(SpPalette::GO_TO_LIBRARY_START, SpPalette::GO_TO_LIBRARY_END, 0.5);
    let mut mesh = Mesh::default();
    mesh.colored_vertex(shown.left_top(), SpPalette::GO_TO_LIBRARY_END);
    mesh.colored_vertex(shown.right_top(), mid);
    mesh.colored_vertex(shown.right_bottom(), SpPalette::GO_TO_LIBRARY_START);
    mesh.colored_vertex(shown.left_bottom(), mid);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    p.with_clip_rect(shown.intersect(p.clip_rect())).add(mesh);

    let border_col = if hit.focused {
        SpPalette::HIGH_EMPHASIS.gamma_multiply(0.35)
    } else {
        SpPalette::GREYNEUTRAL_8.gamma_multiply(0.7)
    };
    p.rect_stroke(shown, cr, Stroke::new(1.0, border_col), StrokeKind::Inside);

    let fg = if hit.focused {
        SpPalette::HIGH_EMPHASIS
    } else {
        SpPalette::FIELD_LABEL
    };
    p.text(
        pos2(shown.center().x, shown.center().y - 24.0 * s),
        Align2::CENTER_CENTER,
        icons::BOOKS,
        w::font(28.0 * s),
        fg,
    );
    let pad = 14.0 * s;
    let max_w = (shown.width() - pad * 2.0).max(1.0);
    let label = t!("View more in your Library");
    let galley = {
        let mut job =
            egui::text::LayoutJob::simple(label.to_string(), w::font_semibold(14.0 * s), fg, max_w);
        job.wrap.max_rows = 3;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        p.layout_job(job)
    };
    let text_pos = Align2::CENTER_TOP
        .anchor_size(pos2(shown.center().x, shown.center().y + 8.0 * s), galley.size())
        .min;
    p.with_clip_rect(shown.intersect(p.clip_rect())).galley(text_pos, galley, fg);
    shown
}

/// A wide selected game's title starts near the painted left edge and can
/// continue past the art, but it never pushes the footer, adds another line,
/// or changes the registered card rectangles. Opt out if the art is clipped.
fn featured_caption_gutter(
    band: Rect, clip: Rect, card_rect: Rect, shown: Rect, s: f32,
) -> Option<(Rect, f32, f32)> {
    if !primitives::rect_is_finite(shown)
        || shown.left() < clip.left() || shown.right() > clip.right()
        || card_rect.left() + 0.5 * s < band.left()
    {
        return None;
    }
    let writable = Rect::from_min_max(
        pos2(band.left() - 10.0 * s, band.top()),
        band.right_bottom(),
    ).intersect(clip);
    if !primitives::rect_is_finite(writable) {
        return None;
    }
    let x = (shown.left() + 3.0 * s).max(writable.left());
    let width = (shown.width() + 32.0 * s).min(writable.right() - x);
    (width > 1.0).then_some((writable, x, width))
}


fn portrait_caption_gutter(
    band: Rect,
    clip: Rect,
    card_rect: Rect,
    shown: Rect,
    s: f32,
) -> Option<(Rect, f32, f32)> {
    if !primitives::rect_is_finite(shown) || !clip.contains_rect(shown) || shown.width() >= shown.height() {
        return None;
    }
    let writable = band.intersect(clip);
    if !primitives::rect_is_finite(writable) {
        return None;
    }
    let x = (shown.left() + 3.0 * s).max(writable.left());
    let width = card_rect.width().max(240.0 * s).min(writable.right() - x);
    // Leave the previous readable anchor for a cropped/tight trailing tile.
    (width >= 96.0 * s).then_some((writable, x, width))
}

fn carousel_social_caption(running: bool, status: &str, friends: &str) -> String {
    if status.is_empty() {
        format!("{}  {friends}", icons::USERS)
    } else if running {
        // The action-affecting state must survive single-line ellipsis.
        format!("{status} · {}  {friends}", icons::USERS)
    } else {
        format!("{}  {friends} · {status}", icons::USERS)
    }
}

/// Paint the focused game's title and real status underneath its artwork.
/// The band always limits the height. A fully visible resting Odin card
/// may anchor to its painted edge within the existing Home gutter.
fn paint_focused_carousel_label(
    p: &Painter,
    label_band_rect: Rect,
    card_rect: Rect,
    card: &HomeCarouselCard,
    alpha: f32,
    s: f32,
    style: HomeCaptionStyle,
) {
    if !primitives::rect_is_finite(label_band_rect) || alpha <= 0.01 {
        return;
    }
    let odin_recents = !matches!(style, HomeCaptionStyle::Legacy);
    let featured = match style {
        HomeCaptionStyle::OdinFeatured(shown) =>
            featured_caption_gutter(label_band_rect, p.clip_rect(), card_rect, shown, s),
        _ => None,
    };
    let portrait = match style {
        HomeCaptionStyle::OdinPortrait(shown) =>
            portrait_caption_gutter(label_band_rect, p.clip_rect(), card_rect, shown, s),
        _ => None,
    };
    let visible_band = label_band_rect.intersect(p.clip_rect());
    if !primitives::rect_is_finite(visible_band) { return; }
    let lift_y = (1.0 - alpha) * 4.0 * s;
    let (clip, x, max_w) = featured.or(portrait).unwrap_or_else(|| {
        let band = visible_band;
        let min_label_w = 240.0 * s;
        let x = card_rect.left().clamp(band.left(), (band.right() - min_label_w).max(band.left()));
        let width = card_rect.width().max(min_label_w).min((band.right() - x).max(1.0));
        (band.intersect(p.clip_rect()), x, width)
    });
    // The elision width alone does not clip wide fallback glyphs or the
    // leading status icon. Constrain both lines to the same visible gutter.
    let caption_clip = clip.intersect(Rect::from_min_max(pos2(x, clip.top()), pos2(x + max_w, clip.bottom())));
    if !caption_clip.is_positive() { return; }
    let clipped = p.with_clip_rect(caption_clip);

    // Row 1 is the media title, independent of install/playback status.
    let title_inset_y = if featured.is_some() { 9.5 } else if odin_recents { 8.0 } else { 12.0 };
    let title_y = label_band_rect.top() + title_inset_y * s + lift_y;
    let (lead_icon, lead_color) = if card.running || (card.installed && !card.soundtrack) {
        (icons::PLAY, SpPalette::PLAY_GREEN)
    } else if card.soundtrack {
        (icons::SPEAKER_HIGH, SpPalette::GREYNEUTRAL_11)
    } else {
        (icons::DOWNLOAD, SpPalette::BLUE_8)
    };

    let inset = if odin_recents { 0.0 } else { 20.0 * s };
    if !odin_recents {
        clipped.text(
            pos2(x, title_y + 9.0 * s),
            Align2::LEFT_CENTER,
            lead_icon,
            w::font(14.0 * s),
            lead_color.gamma_multiply(alpha),
        );
    }
    paint::line(
        &clipped,
        pos2(x + inset, title_y),
        Align2::LEFT_TOP,
        &card.title,
        if odin_recents {
            w::font_bold(SpTypography::MENU_ITEM * s)
        } else {
            w::font_medium(SpTypography::MENU_ITEM * s)
        },
        SpPalette::HIGH_EMPHASIS.gamma_multiply(alpha),
        (max_w - inset).max(1.0),
    );

    // Row 2 uses the existing install, play, soundtrack and friends state.
    let meta_inset_y = if featured.is_some() { 32.0 } else if odin_recents { 30.0 } else { 34.0 };
    let meta_y = label_band_rect.top() + meta_inset_y * s + lift_y;
    let meta_inset = if odin_recents { 16.0 * s } else { 0.0 };
    let meta_x = x + meta_inset;
    let meta_w = (max_w - meta_inset).max(1.0);
    if (featured.is_some() || portrait.is_some()) && lead_icon == icons::PLAY {
        // A real playable/running game uses the solid compact play mark
        // on the status line. Download and soundtrack glyphs stay truthful.
        let y = meta_y + (if featured.is_some() { 13.0 } else { 9.5 }) * s;
        let x = x + 1.4 * s;
        clipped.add(egui::Shape::convex_polygon(
            vec![pos2(x,y-5.0*s), pos2(x+8.7*s,y), pos2(x,y+5.0*s)],
            lead_color.gamma_multiply(alpha), Stroke::NONE,
        ));
    } else if odin_recents {
        let icon_y = if featured.is_some() { 11.0 } else { 7.0 };
        clipped.text(
            pos2(x, meta_y + icon_y * s),
            Align2::LEFT_CENTER,
            lead_icon,
            w::font(12.0 * s),
            lead_color.gamma_multiply(alpha),
        );
    }
    if card.friends_playing > 0 {
        let friends_text = t!("Friends playing right now: {n}", n = card.friends_playing);
        let combined = carousel_social_caption(card.running, &card.status_label, &friends_text);
        paint::line(
            &clipped,
            pos2(meta_x, meta_y),
            Align2::LEFT_TOP,
            &combined,
            w::font(SpTypography::ACTIVITY_META * s),
            SpPalette::PLAY_GREEN.gamma_multiply(alpha),
            meta_w,
        );
    } else if !card.status_label.is_empty() {
        let meta_col = if card.running {
            SpPalette::PLAY_GREEN
        } else {
            SpPalette::LABEL_SUBTEXT
        };
        paint::line(
            &clipped,
            pos2(meta_x, meta_y),
            Align2::LEFT_TOP,
            &card.status_label,
            w::font(SpTypography::ACTIVITY_META * s),
            meta_col.gamma_multiply(alpha),
            meta_w,
        );
    }
}

fn empty_go_to_library_id() -> Id {
    Id::unique("bp-steam-home-empty-go-library")
}

fn paint_empty_state(
    bp: &mut BigPicture,
    ui: &Ui,
    view: Rect,
    top: f32,
    s: f32,
    installed_ready: bool,
) -> Option<HomeAction> {
    let p = ui.painter();
    let cx = view.center().x;
    let y = top + 120.0 * s;
    p.text(
        pos2(cx, y),
        Align2::CENTER_CENTER,
        icons::BOOKS,
        w::font(52.0 * s),
        SpPalette::GREYNEUTRAL_11,
    );

    if !installed_ready {
        paint::line(
            p,
            pos2(cx, y + 54.0 * s),
            Align2::CENTER_CENTER,
            t!("Checking install folders…"),
            w::font_bold(22.0 * s),
            SpPalette::HIGH_EMPHASIS,
            (view.width() - 64.0 * s).max(1.0),
        );
        return None;
    }

    paint::line(
        p,
        pos2(cx, y + 54.0 * s),
        Align2::CENTER_CENTER,
        t!("Nothing installed yet"),
        w::font_bold(22.0 * s),
        SpPalette::HIGH_EMPHASIS,
        (view.width() - 64.0 * s).max(1.0),
    );
    paint::line(
        p,
        pos2(cx, y + 88.0 * s),
        Align2::CENTER_CENTER,
        t!("Install a game from your library to see it here."),
        w::font(16.0 * s),
        SpPalette::GREYNEUTRAL_11,
        (view.width() - 96.0 * s).max(1.0),
    );

    let label = t!("Go to your library");
    let btn_font = w::font_semibold(16.0 * s);
    let btn_w = (paint::text_width(p, label, btn_font.clone()) + 52.0 * s).max(180.0 * s);
    let btn_h = (44.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let btn_rect = Rect::from_center_size(pos2(cx, y + 148.0 * s), vec2(btn_w, btn_h));
    let btn_id = empty_go_to_library_id();
    bp.preferred = Some(btn_id);
    let hit = bp
        .focus
        .item(ui, btn_id, btn_rect, ui.clip_rect(), Place::Page);
    let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    let (bg, fg) = if hit.focused {
        bp.focus.hide_ring();
        (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
    } else {
        (SpPalette::BLUE_8, SpPalette::HIGH_EMPHASIS)
    };
    p.rect_filled(btn_rect, cr, bg);
    paint::line(
        p,
        btn_rect.center(),
        Align2::CENTER_CENTER,
        label,
        btn_font,
        fg,
        (btn_rect.width() - 20.0 * s).max(1.0),
    );
    hit.activated.then_some(HomeAction::OpenLibrary)
}

fn paint_lower_empty_notice(p: &Painter, left: f32, top: f32, width: f32, text: &str, s: f32) -> f32 {
    let h = 108.0 * s;
    let rect = Rect::from_min_size(pos2(left, top), vec2(width, h));
    let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    p.rect_filled(rect, cr, SpPalette::GREYNEUTRAL_6.gamma_multiply(0.55));
    p.rect_stroke(
        rect,
        cr,
        Stroke::new(1.0, SpPalette::GREYNEUTRAL_8.gamma_multiply(0.45)),
        StrokeKind::Inside,
    );
    paint::line(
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

fn paint_art_placeholder(p: &Painter, rect: Rect, cr: CornerRadius) {
    p.rect_filled(rect, cr, SpPalette::GREYNEUTRAL_6);
    let inner = rect.shrink(1.0);
    if primitives::rect_is_finite(inner) {
        w::gradient(
            &p.with_clip_rect(inner.intersect(p.clip_rect())),
            inner,
            SpPalette::GREYNEUTRAL_6,
            SpPalette::GREYNEUTRAL_3,
            false,
        );
    }
}

fn news_store_id() -> Id { Id::unique("bp-home-news-store") }

// Use the available gutter independently on each side. Keep partially scrolled
// cards clipped normally rather than drawing an artificial edge on the sticky strip.
fn news_focus_bounds(card: Rect, outer: Rect, clip: Rect) -> Rect {
    if clip.contains_rect(card) { outer.intersect(clip) } else { outer }
}

/// Return true only when a native focus border has actually been painted.
fn paint_news_entry_border(p: &Painter, rect: Rect, clip: Rect, u: f32, focused: bool) -> bool {
    if !focused || !rect.is_finite() || !rect.is_positive() || !rect.intersect(clip).is_positive()
        || !u.is_finite() || u <= 0.0 { return false; }
    let clip = clip.intersect(p.clip_rect());
    if !rect.intersect(clip).is_positive() { return false; }
    let width = 2.5 * u;
    let outer = rect.expand(3.0 * u + width);
    let bounds = news_focus_bounds(rect, outer, clip);
    // Preserve the original outline and pixel placement away from an edge.
    let (ring, kind) = if bounds == outer { (rect.expand(3.0 * u), StrokeKind::Outside) }
        else { (bounds, StrokeKind::Inside) };
    p.with_clip_rect(clip).rect_stroke(ring, CornerRadius::ZERO,
        Stroke::new(width, Color32::from_white_alpha(190)), kind);
    true
}

/// Steam's campaign capture leads to the store, not to a library announcement.
/// Aurora has no trusted live seasonal banner field: use a clearly labeled native
/// store surface rather than claiming a sale or borrowing a game's event artwork.
fn paint_news_store_entry(bp: &mut BigPicture, ui: &Ui, rect: Rect, clip: Rect, u: f32) -> bool {
    let id = news_store_id();
    let hit = bp.focus.item(ui, id, rect, clip, Place::Page);
    if let Some(resp) = &hit.response {
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), t!("Store")));
    }
    if rect.intersect(clip).is_positive() {
        let p = ui.painter().with_clip_rect(clip);
        primitives::sp_horizontal_gradient(&p, rect, CornerRadius::ZERO,
            Color32::from_rgb(24,48,65), Color32::from_rgb(17,31,49));
        let ink = SpPalette::HIGH_EMPHASIS;
        p.text(rect.center()-vec2(0.0,28.0*u), Align2::CENTER_CENTER, icons::STOREFRONT,
            w::font(54.0*u), ink);
        paint::line(&p, rect.center()+vec2(0.0,40.0*u), Align2::CENTER_CENTER, t!("Store"),
            w::font_semibold(40.0*u), ink, rect.width()-40.0*u);
        if paint_news_entry_border(&p, rect, clip, u, hit.focused) { bp.focus.hide_ring(); }
    }
    hit.activated
}

// One geometry source for painting, hit testing and reveal. A fitted gap16
// shelf owns every measured band, even while its stories scroll underneath
// sticky tabs. Otherwise use the gap1b Odin rail or the unmodified legacy rail.
#[derive(Clone, Copy, Debug)]
struct NewsRail {
    left: f32,
    width: f32,
    card_w: f32,
    img_h: f32,
    meta_h: f32,
    date_h: f32,
    gap: f32,
    odin: bool,
}

impl NewsRail {
    fn layout(left: f32, width: f32, s: f32, view: Option<Rect>, bands: Option<gap16::NewsBands>) -> Self {
        if let Some(g) = bands {
            Self {
                left, width: g.width, card_w: g.story_w, img_h: g.art_h,
                meta_h: g.meta_h, date_h: g.date_h, gap: g.story_gap, odin: true,
            }
        } else if let Some(view) = view {
            let inset = (36.0 * s).min(view.width() * 0.1);
            Self {
                left: view.left() + inset, width: (view.width() - inset).max(1.0),
                card_w: 380.0 * s, img_h: (640.0 / 3.0) * s,
                meta_h: 122.0 * s, date_h: 0.0, gap: 15.0 * s, odin: true,
            }
        } else {
            Self {
                left, width, card_w: 320.0 * s, img_h: 180.0 * s,
                meta_h: 62.0 * s, date_h: 0.0, gap: SpMetrics::CAROUSEL_CARD_GAP * s, odin: false,
            }
        }
    }

    fn sticky_strip(self, flow: Rect, view: Rect, clip: Rect) -> (Rect, Rect) {
        if !self.odin || flow.top() >= view.top() { return (flow, clip); }
        let pinned = flow.translate(vec2(0.0, view.top() - flow.top()));
        let body = Rect::from_min_max(pos2(view.left(), pinned.bottom()), view.max);
        (pinned, clip.intersect(body))
    }

    fn paint_reader(self, p: &Painter, art: Rect, clip: Rect, summary: &str, focused: bool, s: f32) {
        let visible = art.intersect(clip).intersect(p.clip_rect());
        if !self.odin || !focused || summary.trim().is_empty() || !visible.is_positive() { return; }
        let reader = p.with_clip_rect(visible);
        reader.rect_filled(art, CornerRadius::ZERO, Color32::from_black_alpha(190));
        let pad = 12.0 * s;
        paint::wrapped(&reader, art.min + vec2(pad, pad), summary, w::font(18.0 * s),
            SpPalette::HIGH_EMPHASIS, (art.width() - 2.0 * pad).max(1.0), 7);
    }
}

#[allow(clippy::too_many_arguments)]
fn news_continuation(
    bp: &mut BigPicture, ui: &Ui, rail: NewsRail, top: f32, clip: Rect,
    key: &'static str, heading: &str, cards: &[HomeRecommendedCard], wide_art: bool, s: f32,
) -> (f32, Option<HomeAction>) {
    let p = ui.painter_at(clip);
    paint::line(&p, pos2(rail.left, top), Align2::LEFT_TOP, heading, w::font(22.0 * s),
        SpPalette::HIGH_EMPHASIS, rail.width);
    let heading_h = 42.0 * s;
    let (cw, ch) = if wide_art { (296.0 * s, 172.0 * s) } else { (rail.card_w, 138.0 * s) };
    let scroll = bp.scroller(key).pos;
    let mut action = None;
    for (i, card) in cards.iter().enumerate() {
        let offset = i as f32 * (cw + rail.gap);
        let rect = Rect::from_min_size(pos2(rail.left + offset - scroll, top + heading_h), vec2(cw, ch));
        let hit = bp.focus.item(ui, Id::unique((key, card.app_id)), rect, clip, Place::Page);
        if let Some(r) = &hit.response {
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &card.title));
        }
        if hit.focused && bp.focus.moved {
            bp.scroller(key).reveal(offset, offset + cw, rail.width, 16.0 * s);
        }
        if hit.activated && action.is_none() {
            action = Some(if card.owned_play_next { HomeAction::OpenGame(card.app_id) }
                else { HomeAction::OpenStoreApp(card.app_id) });
        }
        // Bind the focus ring before culling. A pad-selected row can be fully
        // behind the sticky strip for a frame while the page scroll catches up.
        if hit.focused { bp.focus.ring_around_clipped(rect, 0.0, clip); }
        if !rect.intersect(clip).is_positive() { continue; }
        p.rect_filled(rect, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_6);
        let inset = 10.0 * s;
        if wide_art {
            let image = Rect::from_min_size(rect.min, vec2(cw, ch - 32.0 * s));
            if !w::paint_cover_first(ui, image, &[&art::header(card.app_id)], CornerRadius::ZERO) {
                paint_art_placeholder(&p, image, CornerRadius::ZERO);
            }
            paint::line(&p, pos2(rect.left() + inset, image.bottom() + 4.0 * s), Align2::LEFT_TOP,
                &card.title, w::font(16.0 * s), SpPalette::HIGH_EMPHASIS, cw - 2.0 * inset);
        } else {
            let split = rect.top() + ch * 0.65;
            paint::line(&p, pos2(rect.left() + inset, (rect.top() + split) * 0.5), Align2::LEFT_CENTER,
                &card.title, w::font(20.0 * s), SpPalette::HIGH_EMPHASIS, cw - 2.0 * inset);
            p.rect_filled(Rect::from_min_max(pos2(rect.left(), split), rect.max),
                CornerRadius::ZERO, SpPalette::GREYNEUTRAL_7);
            paint::line(&p, pos2(rect.left() + inset, (split + rect.bottom()) * 0.5), Align2::LEFT_CENTER,
                &card.subtitle, w::font(15.0 * s), SpPalette::LABEL_SUBTEXT, cw - 2.0 * inset);
        }
    }
    let content_w = (cards.len() as f32 * (cw + rail.gap) - rail.gap).max(0.0);
    let row = Rect::from_min_size(pos2(rail.left, top + heading_h), vec2(rail.width, ch)).intersect(clip);
    advance_horizontal_scroller(bp.scroller(key), ui, row, content_w, rail.width);
    (heading_h + ch, action)
}

fn draw_whats_new_panel(
    rail: NewsRail, bp: &mut BigPicture, ui: &Ui, top: f32,
    clip: Rect,
    model: &HomeModel,
    reduced_motion: bool,
    s: f32,
) -> (f32, Option<HomeAction>) {
    let NewsRail { left, width, card_w, img_h, meta_h, date_h, gap, odin } = rail;
    if !model.show_whats_new {
        return (
            paint_lower_empty_notice(ui.painter(), left, top, width, t!("Nothing here yet"), s),
            None,
        );
    }

    let top = top + date_h;
    let card_h = img_h + meta_h;
    let cr = if odin { CornerRadius::ZERO } else { primitives::corner_radius(SpMetrics::RADIUS_SM * s) };

    if model.news.is_empty() {
        if model.news_loading {
            for i in 0..4 {
                let x = left + i as f32 * (card_w + gap);
                if x > left + width {
                    break;
                }
                let r = Rect::from_min_size(pos2(x, top), vec2(card_w, card_h));
                paint_art_placeholder(ui.painter(), r, cr);
                ui.painter().rect_stroke(
                    r,
                    cr,
                    Stroke::new(1.0, SpPalette::GREYNEUTRAL_8.gamma_multiply(0.4)),
                    StrokeKind::Inside,
                );
            }
            return (card_h, None);
        }
        return (
            paint_lower_empty_notice(ui.painter(), left, top, width, t!("Nothing here yet"), s),
            None,
        );
    }

    let scroll_x = bp.scroller("steam-home-news").pos;
    let mut action = None;
    for (i, item) in model.news.iter().enumerate() {
        let local_x = i as f32 * (card_w + gap);
        let rect = Rect::from_min_size(pos2(left + local_x - scroll_x, top), vec2(card_w, card_h));
        let id = Id::unique(("bp-news", item.app_id, item.post_index));
        let hit = bp.focus.item(ui, id, rect, clip, Place::Page);
        if odin && let Some(r) = &hit.response {
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &item.title));
        }
        if hit.focused {
            if bp.focus.moved {
                bp.scroller("steam-home-news")
                    .reveal(local_x, local_x + card_w, width, card_w * 0.35 + gap);
            }
            bp.bg_want = Some(item.app_id);
        }
        if hit.activated && action.is_none() {
            action = Some(HomeAction::OpenNews(item.app_id, item.post_index));
        }

        if rect.right() < clip.left() - 40.0 * s || rect.left() > clip.right() + 40.0 * s {
            continue;
        }
        // A long continuation can take the entire story row off screen. Keep
        // registering focus for navigation, but do not fetch or paint hidden art.
        let whole_story = Rect::from_min_max(pos2(rect.left(), rect.top() - date_h), rect.max);
        if odin && !whole_story.expand(5.0 * s).intersect(clip).is_positive() {
            if hit.focused { bp.focus.hide_ring(); }
            continue;
        }
        let shown = if odin { rect } else { primitives::sp_capsule_card_rect(rect, hit.glow, reduced_motion) };
        let p = ui.painter();
        let surface = if hit.focused {
            SpPalette::GREYNEUTRAL_7
        } else {
            SpPalette::GREYNEUTRAL_6
        };
        p.rect_filled(shown, cr, surface);

        let img_rect = Rect::from_min_size(
            shown.min,
            vec2(shown.width(), (shown.height() * (img_h / card_h)).max(1.0)),
        );
        let fallback_header = art::header(item.app_id);
        let mut urls: Vec<&str> = item.image_urls.iter().map(String::as_str).collect();
        urls.push(fallback_header.as_str());
        if !w::paint_cover_first(ui, img_rect, &urls, cr) {
            paint_art_placeholder(ui.painter(), img_rect, cr);
        }

        let p = ui.painter();
        let pad_x = 12.0 * s;
        let max_text_w = (shown.width() - pad_x * 2.0).max(1.0);
        rail.paint_reader(p, img_rect, clip, &item.summary, hit.focused, s);
        if odin && date_h == 0.0 {
            paint::wrapped(p, pos2(shown.left() + pad_x, img_rect.bottom() + 12.0 * s), &item.title,
                w::font_semibold(21.0 * s), SpPalette::HIGH_EMPHASIS, max_text_w, 2);
            if !item.source_meta.is_empty() {
                paint::wrapped(p, pos2(shown.left() + pad_x, img_rect.bottom() + 72.0 * s),
                    &item.source_meta, w::font(16.0 * s), SpPalette::LABEL_SUBTEXT, max_text_w, 2);
            }
        } else {
            // A gap16 shelf keeps its date/source above the art and its title
            // below, not in the taller footer of the unbanded gap1b rail.
            paint::line(p, pos2(shown.left() + pad_x, img_rect.bottom() + 10.0 * s), Align2::LEFT_TOP,
                &item.title, w::font_semibold(15.0 * s), SpPalette::HIGH_EMPHASIS, max_text_w);
            if !item.source_meta.is_empty() {
                let meta_pos = if date_h > 0.0 { pos2(rect.left(), rect.top() - date_h) }
                    else { pos2(shown.left() + pad_x, img_rect.bottom() + 34.0 * s) };
                paint::line(p, meta_pos, Align2::LEFT_TOP, &item.source_meta,
                    w::font(SpTypography::ACTIVITY_META * s), SpPalette::LABEL_SUBTEXT, max_text_w);
            }
        }
        p.rect_stroke(
            shown,
            cr,
            Stroke::new(1.0, SpPalette::GREYNEUTRAL_8.gamma_multiply(0.6)),
            StrokeKind::Inside,
        );
        if hit.focused {
            if odin {
                bp.focus.hide_ring();
                let clip = clip.intersect(p.clip_rect());
                let ring = news_focus_bounds(shown, shown.expand(14.0 / 3.0 * s), clip);
                p.with_clip_rect(clip).rect_stroke(ring,
                    cr, Stroke::new(8.0 / 3.0 * s, Color32::from_rgb(154, 157, 160)), StrokeKind::Inside);
            } else {
                bp.focus.ring_around(shown, SpMetrics::RADIUS_SM * s);
            }
        }
    }

    let content_w = (model.news.len() as f32 * (card_w + gap) - gap).max(0.0);
    let row_rect = Rect::from_min_size(pos2(left, top), vec2(width, card_h));
    advance_horizontal_scroller(bp.scroller("steam-home-news"), ui, row_rect.intersect(clip), content_w, width);
    (card_h + date_h, action)
}

#[allow(clippy::too_many_arguments)]
fn draw_friends_panel(
    bp: &mut BigPicture,
    ui: &Ui,
    left: f32,
    top: f32,
    width: f32,
    clip: Rect,
    model: &HomeModel,
    reduced_motion: bool,
    s: f32,
) -> (f32, Option<HomeAction>) {
    if model.friends.is_empty() {
        return (
            paint_lower_empty_notice(ui.painter(), left, top, width, t!("No friends online"), s),
            None,
        );
    }

    let card_w = 280.0 * s;
    let banner_h = 104.0 * s;
    let footer_h = 64.0 * s;
    let card_h = banner_h + footer_h;
    let gap = SpMetrics::CAROUSEL_CARD_GAP * s;
    let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);

    let scroll_x = bp.scroller("steam-home-friends").pos;
    let mut action = None;
    for (i, friend) in model.friends.iter().enumerate() {
        let local_x = i as f32 * (card_w + gap);
        let rect = Rect::from_min_size(pos2(left + local_x - scroll_x, top), vec2(card_w, card_h));
        let id = Id::unique(("bp-steam-home-friend", friend.steam_id));
        let hit = bp.focus.item(ui, id, rect, clip, Place::Page);
        if hit.focused {
            if bp.focus.moved {
                bp.scroller("steam-home-friends")
                    .reveal(local_x, local_x + card_w, width, card_w * 0.35 + gap);
            }
            if let Some(gid) = friend.game_app_id.filter(|&g| g != 0) {
                bp.bg_want = Some(gid);
            }
        }
        if hit.activated && action.is_none() {
            action = Some(
                if friend.owns_game
                    && let Some(gid) = friend.game_app_id.filter(|&g| g != 0)
                {
                    HomeAction::OpenGame(gid)
                } else {
                    HomeAction::OpenFriend(friend.steam_id)
                },
            );
        }

        if rect.right() < clip.left() - 40.0 * s || rect.left() > clip.right() + 40.0 * s {
            continue;
        }
        let shown = primitives::sp_capsule_card_rect(rect, hit.glow, reduced_motion);
        let surface = if hit.focused {
            SpPalette::GREYNEUTRAL_7
        } else {
            SpPalette::GREYNEUTRAL_6
        };
        ui.painter().rect_filled(shown, cr, surface);

        let banner_rect = Rect::from_min_size(
            shown.min,
            vec2(shown.width(), (shown.height() * (banner_h / card_h)).max(1.0)),
        );
        let painted_banner = if let Some(gid) = friend.game_app_id.filter(|&g| g != 0) {
            let header_u = art::header(gid);
            let cap_u = art::capsule(gid);
            w::paint_cover_first(ui, banner_rect, &[header_u.as_str(), cap_u.as_str()], cr)
        } else {
            false
        };
        if !painted_banner {
            paint_art_placeholder(ui.painter(), banner_rect, cr);
        }

        // Square `36×36` avatar + presence border in the bottom strip.
        let av_side = 36.0 * s;
        let footer_cy = (banner_rect.bottom() + shown.bottom()) * 0.5;
        let av_rect = Rect::from_min_size(
            pos2(shown.left() + 12.0 * s, footer_cy - av_side * 0.5),
            vec2(av_side, av_side),
        );
        let av_url = art::avatar(friend.avatar_hash.as_deref());
        if !w::paint_cover_first(ui, av_rect, &[av_url.as_str()], cr) {
            let p = ui.painter();
            p.rect_filled(av_rect, cr, SpPalette::GREYNEUTRAL_5);
            p.text(
                av_rect.center(),
                Align2::CENTER_CENTER,
                icons::USER,
                w::font(16.0 * s),
                SpPalette::FIELD_LABEL,
            );
        }
        let presence_col = if friend.in_game {
            SpPalette::FRIEND_IN_GAME
        } else {
            SpPalette::FRIEND_ONLINE
        };
        let p = ui.painter();
        p.rect_stroke(
            av_rect,
            cr,
            Stroke::new((2.0 * s).clamp(1.0, 2.5), presence_col),
            StrokeKind::Inside,
        );

        let text_x = av_rect.right() + 10.0 * s;
        let max_text_w = (shown.right() - text_x - 10.0 * s).max(1.0);
        paint::line(
            p,
            pos2(text_x, banner_rect.bottom() + 10.0 * s),
            Align2::LEFT_TOP,
            &friend.name,
            w::font_semibold(15.0 * s),
            SpPalette::HIGH_EMPHASIS,
            max_text_w,
        );
        if !friend.status_text.is_empty() {
            paint::line(
                p,
                pos2(text_x, banner_rect.bottom() + 34.0 * s),
                Align2::LEFT_TOP,
                &friend.status_text,
                w::font(SpTypography::ACTIVITY_META * s),
                presence_col,
                max_text_w,
            );
        }
        p.rect_stroke(
            shown,
            cr,
            Stroke::new(1.0, SpPalette::GREYNEUTRAL_8.gamma_multiply(0.6)),
            StrokeKind::Inside,
        );
        if hit.focused {
            bp.focus.ring_around(shown, SpMetrics::RADIUS_SM * s);
        }
    }

    let content_w = (model.friends.len() as f32 * (card_w + gap) - gap).max(0.0);
    let row_rect = Rect::from_min_size(pos2(left, top), vec2(width, card_h));
    advance_horizontal_scroller(bp.scroller("steam-home-friends"), ui, row_rect, content_w, width);
    (card_h, action)
}

#[allow(clippy::too_many_arguments)]
fn draw_recommended_panel(
    bp: &mut BigPicture,
    ui: &Ui,
    left: f32,
    top: f32,
    width: f32,
    clip: Rect,
    model: &HomeModel,
    reduced_motion: bool,
    s: f32,
) -> (f32, Option<HomeAction>) {
    if model.recommended.is_empty() {
        return (
            paint_lower_empty_notice(ui.painter(), left, top, width, t!("Nothing here yet"), s),
            None,
        );
    }

    let card_w = 280.0 * s;
    let img_h = 158.0 * s; // 16:9
    let meta_h = 60.0 * s;
    let card_h = img_h + meta_h;
    let gap = SpMetrics::CAROUSEL_CARD_GAP * s;
    let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);

    let scroll_x = bp.scroller("steam-home-recommended").pos;
    let mut action = None;
    for (i, rec) in model.recommended.iter().enumerate() {
        let local_x = i as f32 * (card_w + gap);
        let rect = Rect::from_min_size(pos2(left + local_x - scroll_x, top), vec2(card_w, card_h));
        let id = Id::unique(("bp-steam-home-rec", rec.app_id, rec.owned_play_next));
        let hit = bp.focus.item(ui, id, rect, clip, Place::Page);
        if hit.focused {
            if bp.focus.moved {
                bp.scroller("steam-home-recommended")
                    .reveal(local_x, local_x + card_w, width, card_w * 0.35 + gap);
            }
            bp.bg_want = Some(rec.app_id);
        }
        if hit.activated && action.is_none() {
            action = Some(if rec.owned_play_next {
                HomeAction::OpenGame(rec.app_id)
            } else {
                HomeAction::OpenStoreApp(rec.app_id)
            });
        }

        if rect.right() < clip.left() - 40.0 * s || rect.left() > clip.right() + 40.0 * s {
            continue;
        }
        let shown = primitives::sp_capsule_card_rect(rect, hit.glow, reduced_motion);
        let surface = if hit.focused {
            SpPalette::GREYNEUTRAL_7
        } else {
            SpPalette::GREYNEUTRAL_6
        };
        ui.painter().rect_filled(shown, cr, surface);

        let img_rect = Rect::from_min_size(
            shown.min,
            vec2(shown.width(), (shown.height() * (img_h / card_h)).max(1.0)),
        );
        let header_u = art::header(rec.app_id);
        let cap_u = art::capsule(rec.app_id);
        if !w::paint_cover_first(ui, img_rect, &[header_u.as_str(), cap_u.as_str()], cr) {
            paint_art_placeholder(ui.painter(), img_rect, cr);
        }

        let p = ui.painter();
        let pad_x = 12.0 * s;
        let max_text_w = (shown.width() - pad_x * 2.0).max(1.0);
        paint::line(
            p,
            pos2(shown.left() + pad_x, img_rect.bottom() + 10.0 * s),
            Align2::LEFT_TOP,
            &rec.title,
            w::font_semibold(15.0 * s),
            SpPalette::HIGH_EMPHASIS,
            max_text_w,
        );
        if !rec.subtitle.is_empty() {
            let sub_col = if rec.owned_play_next {
                SpPalette::BLUE_8
            } else {
                SpPalette::LABEL_SUBTEXT
            };
            paint::line(
                p,
                pos2(shown.left() + pad_x, img_rect.bottom() + 34.0 * s),
                Align2::LEFT_TOP,
                &rec.subtitle,
                w::font(SpTypography::ACTIVITY_META * s),
                sub_col,
                max_text_w,
            );
        }
        p.rect_stroke(
            shown,
            cr,
            Stroke::new(1.0, SpPalette::GREYNEUTRAL_8.gamma_multiply(0.6)),
            StrokeKind::Inside,
        );
        if hit.focused {
            bp.focus.ring_around(shown, SpMetrics::RADIUS_SM * s);
        }
    }

    let content_w = (model.recommended.len() as f32 * (card_w + gap) - gap).max(0.0);
    let row_rect = Rect::from_min_size(pos2(left, top), vec2(width, card_h));
    advance_horizontal_scroller(
        bp.scroller("steam-home-recommended"),
        ui,
        row_rect,
        content_w,
        width,
    );
    (card_h, action)
}

fn advance_horizontal_scroller(
    sc: &mut super::super::focus::Scroller,
    ui: &Ui,
    row_rect: Rect,
    content_w: f32,
    view_w: f32,
) {
    if ui.rect_contains_pointer(row_rect) {
        let dx = ui.input(|i| i.smooth_scroll_delta.x);
        if dx != 0.0 {
            sc.target -= dx;
        }
    }
    sc.clamp(content_w, view_w);
    sc.step(ui);
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Shape;

    #[test]
    fn home_backdrop_lru_hits_promote_and_seventh_evicts_only_lru() {
        let mut lru = HomeBackdropLru::default();
        for uri in ["a", "b", "c", "d", "e", "f"] {
            assert_eq!(lru.touch(uri), None);
        }
        assert_eq!(lru.touch("a"), None);
        assert_eq!(lru.touch("a"), None);
        assert_eq!(lru.touch("g").as_deref(), Some("b"));
        assert_eq!(lru.0.iter().map(String::as_str).collect::<Vec<_>>(), ["c", "d", "e", "f", "a", "g"]);
    }

    #[test]
    fn home_backdrop_none_clears_current_and_ctx_lru() {
        let ctx = egui::Context::default();
        let id = Id::unique("steam-home-backdrop-lru");
        let mut current = None;
        for uri in ["a", "b", "a"] {
            sync_home_backdrop(&ctx, &mut current, Some(uri.to_owned()));
        }
        assert_eq!(current.as_deref(), Some("a"));
        assert_eq!(ctx.data(|d| d.get_temp::<HomeBackdropLru>(id)).unwrap().0.len(), 2);
        sync_home_backdrop(&ctx, &mut current, None);
        assert!(current.is_none());
        assert!(ctx.data(|d| d.get_temp::<HomeBackdropLru>(id)).is_none());
    }

    #[test]
    fn w32_news_focus_fits_first_and_last_visible_card_without_faking_a_scrolled_edge() {
        for (physical, density) in [(vec2(1280.0, 720.0), 1.0), (vec2(1920.0, 1080.0), 1.5),
                                    (vec2(1366.0, 768.0), 1.25)] {
            let screen = Rect::from_min_size(pos2(3.0, 7.0), physical / density);
            let clip = screen.shrink2(vec2(17.0, 43.0));
            let size = vec2(240.0, 112.0);
            for origin in [clip.min, clip.max - size] {
                let card = Rect::from_min_size(origin, size);
                let ring = news_focus_bounds(card, card.expand(5.5), clip);
                assert!(clip.contains_rect(ring) && ring.contains_rect(card) && ring != card);
            }
            let partly = Rect::from_min_size(clip.min - vec2(4.0, 0.0), size);
            assert_eq!(news_focus_bounds(partly, partly.expand(5.5), clip), partly.expand(5.5));
        }
    }

    #[test]
    fn w29_home_back_keeps_carousel_focus_for_both_skins() {
        use crate::bigpicture::{Tab, steam_skin_switch::ActiveSkin};
        for skin in ActiveSkin::ALL {
            let mut bp = BigPicture::default();
            bp.skin.set_skin(skin);
            bp.tab = Tab::Home;
            bp.stack.clear();
            let card = Id::unique("w29-running-recent");
            bp.focus.current = Some(card);
            bp.scroller("steam-home-carousel").pos = 64.0;
            assert_eq!(bp.consume_steam_home_back(), skin.is_steam_game_mode());
            assert_eq!(bp.focus.current, Some(card));
            assert_eq!(bp.scroller("steam-home-carousel").pos, 64.0);
        }
    }

    #[test]
    fn w29_running_caption_precedes_social_text_without_inventing_status() {
        let social = "正在玩此游戏的好友".repeat(12);
        assert!(carousel_social_caption(true, "运行中", &social).starts_with("运行中 · "));
        assert!(carousel_social_caption(false, "已安装", &social).ends_with(" · 已安装"));
        assert!(!carousel_social_caption(true, "", &social).contains('·'));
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

    fn sample_home_model(active_tab: HomeTab) -> HomeModel {
        HomeModel {
            installed_ready: true,
            carousel: vec![
                HomeCarouselCard {
                    app_id: 1091500,
                    focus_id: Id::unique(("bp-home-main", 1091500_u32)),
                    title: "Cyberpunk 2077".into(),
                    status_label: "Played today".into(),
                    installed: true,
                    running: true,
                    soundtrack: false,
                    options_available: true,
                    friends_playing: 2,
                },
                HomeCarouselCard {
                    app_id: 1145360,
                    focus_id: Id::unique(("bp-recent", 1145360_u32)),
                    title: "Hades".into(),
                    status_label: "2 days ago".into(),
                    installed: true,
                    running: false,
                    soundtrack: false,
                    options_available: true,
                    friends_playing: 0,
                },
                HomeCarouselCard {
                    app_id: 367520,
                    focus_id: Id::unique(("bp-recent", 367520_u32)),
                    title: "Hollow Knight OST".into(),
                    status_label: "Soundtrack ready".into(),
                    installed: true,
                    running: false,
                    soundtrack: true,
                    options_available: false,
                    friends_playing: 0,
                },
            ],
            active_tab,
            show_whats_new: true,
            news_loading: false,
            updates: Vec::new(),
            popular: Vec::new(),
            news: vec![HomeNewsCard {
                app_id: 1091500,
                post_index: 0,
                title: "Patch 2.2 Notes".into(),
                summary: "Live event summary".into(),
                source_meta: "Update Bulletin · Today".into(),
                image_urls: Vec::new(),
            }],
            online_friends_count: 3,
            friends: vec![HomeFriendCard {
                steam_id: 76561198000000001,
                name: "Alex".into(),
                status_text: "Playing Hades".into(),
                game_app_id: Some(1145360),
                owns_game: true,
                avatar_hash: None,
                in_game: true,
            }],
            recommended: vec![HomeRecommendedCard {
                app_id: 1245620,
                title: "Elden Ring".into(),
                subtitle: "Play next".into(),
                owned_play_next: true,
            }],
        }
    }

    #[test]
    fn carousel_first_card_is_460_215_remaining_are_2_3_with_12px_gap_and_go_to_library_tail() {
        for (vp, scale) in [
            (Rect::from_min_size(pos2(0.0, 40.0), vec2(1280.0, 640.0)), 1.0_f32),
            (Rect::from_min_size(pos2(0.0, 60.0), vec2(1920.0, 960.0)), 1.5_f32),
        ] {
            let game_count = 4;
            let layout = compute_home_carousel_layout(vp, vp.top(), game_count, 0.0, scale);

            // 4 games + 1 tail GoToLibrary tile.
            assert_eq!(layout.cards.len(), game_count + 1);

            // Card 0: strictly 460:215 featured wide capsule.
            let c0 = layout.cards[0];
            assert!(c0.is_featured_wide);
            assert!(!c0.is_go_to_library);
            let ratio0 = c0.rect.width() / c0.rect.height();
            assert!(
                (ratio0 - SpMetrics::HOME_FEATURED_ASPECT).abs() < 1e-4,
                "card 0 ratio {ratio0} must equal 460/215 ({})",
                SpMetrics::HOME_FEATURED_ASPECT
            );

            // Cards 1..game_count: strictly 2:3 vertical portrait capsules.
            for card in &layout.cards[1..game_count] {
                assert!(!card.is_featured_wide);
                assert!(!card.is_go_to_library);
                let ratio = card.rect.width() / card.rect.height();
                assert!(
                    (ratio - SpMetrics::CAPSULE_PORTRAIT_ASPECT).abs() < 1e-4,
                    "card {} ratio {ratio} must equal 2:3 ({})",
                    card.index,
                    SpMetrics::CAPSULE_PORTRAIT_ASPECT
                );
                assert!(
                    (card.rect.height() - c0.rect.height()).abs() < 1e-4,
                    "all carousel cards must share identical height"
                );
            }

            // Tail GoToLibrary card: strictly 2:3 at index == game_count.
            let tail = *layout.cards.last().expect("tail card");
            assert_eq!(tail.index, game_count);
            assert!(tail.is_go_to_library);
            assert!(!tail.is_featured_wide);
            let tail_ratio = tail.rect.width() / tail.rect.height();
            assert!(
                (tail_ratio - SpMetrics::CAPSULE_PORTRAIT_ASPECT).abs() < 1e-4,
                "GoToLibrary tile ratio {tail_ratio} must equal 2:3"
            );

            // Uniform 12px * scale gap between every adjacent pair of cards.
            let expected_gap = SpMetrics::CAROUSEL_CARD_GAP * scale;
            for pair in layout.cards.windows(2) {
                let actual_gap = pair[1].rect.left() - pair[0].rect.right();
                assert!(
                    (actual_gap - expected_gap).abs() < 1e-3,
                    "expected uniform {expected_gap}px gap, got {actual_gap}px"
                );
            }

            // `.FeaturedSeparator` strictly between card 0 and card 1, 2px * scale wide.
            let sep = layout
                .featured_separator
                .expect(".FeaturedSeparator must exist between card 0 and card 1");
            assert!((sep.width() - FEATURED_SEPARATOR_WIDTH_PX * scale).abs() < 1e-3);
            assert!(sep.left() >= layout.cards[0].rect.right() - 1e-3);
            assert!(sep.right() <= layout.cards[1].rect.left() + 1e-3);

            // Reserved `52px * scale` `.CarouselGameLabelWrapper` immediately beneath `strip_rect`.
            assert!((layout.label_band_rect.top() - layout.strip_rect.bottom()).abs() < 1e-3);
            assert!(
                (layout.label_band_rect.height() - SpMetrics::CAROUSEL_LABEL_HEIGHT * scale).abs()
                    < 1e-3
            );
            assert!(layout.content_width > c0.rect.width());
        }

        // Empty game_count yields empty cards, no separator, zero content_width; NaN inputs stay finite.
        let empty = compute_home_carousel_layout(
            Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(f32::INFINITY, 720.0)),
            f32::NAN,
            0,
            f32::NAN,
            f32::NAN,
        );
        assert!(empty.cards.is_empty());
        assert!(empty.featured_separator.is_none());
        assert_eq!(empty.content_width, 0.0);
        assert!(primitives::rect_is_finite(empty.label_band_rect));
    }



    #[test]
    fn w22_resting_motif_tile_has_faint_repeatable_ink_and_clear_edges() {
        let a = odin_resting_motif_tile();
        let b = odin_resting_motif_tile();
        assert_eq!(a.size, [240, 136]);
        assert_eq!(a.pixels, b.pixels);
        let [w, h] = a.size;
        let mut lit = 0;
        let mut partial = 0;
        for (n, color) in a.pixels.iter().enumerate() {
            let x = n % w;
            let y = n / w;
            let alpha = color.a();
            assert!(alpha <= 22);
            if alpha > 0 { lit += 1; }
            if (1..22).contains(&alpha) { partial += 1; }
            if x == 0 || x + 1 == w || y == 0 || y + 1 == h {
                assert_eq!(*color, Color32::TRANSPARENT);
            }
        }
        assert!((w * h / 20..w * h / 5).contains(&lit), "coverage {lit}");
        assert!(partial > 0);
        assert!(a.pixels[17 * w..34 * w] != a.pixels[34 * w..51 * w]);
        println!("tile {} pixels: {} marked, {} antialiased", w * h, lit, partial);
    }

    #[test]
    fn w22_resting_motif_upload_once_clips_and_does_not_follow_current_game() {
        use std::sync::{Arc, Mutex, atomic::AtomicBool};
        let ctx = egui::Context::default();
        let loader = Arc::new(FocusWashLoader {
            ready: AtomicBool::new(true), calls: Mutex::new(Vec::new()),
        });
        ctx.add_texture_loader(loader.clone());
        let tex_key = Id::unique("bp-odin-home-resting-motifs-v1");
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let hero = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 600.0));
        let crop = Rect::from_min_max(pos2(120.0, 70.0), pos2(1810.0, 651.0));
        let a = "https://fixture.invalid/w22-a.jpg";
        let b = "https://fixture.invalid/w22-b.jpg";
        let mut same_id = None;
        for (tone, url, upload) in [
            (HomeAmbientTone::Legacy, a, false), (HomeAmbientTone::OdinResting, a, true),
            (HomeAmbientTone::OdinResting, b, false), (HomeAmbientTone::Legacy, b, false),
        ] {
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(crop);
                    let uri = paint_home_ambient(ui, hero, &[url], None, tone);
                    assert_eq!(uri, home_ambient_uri(url, hero.size()));
                },
            );
            let texture = ctx.data(|d| d.get_temp::<egui::TextureHandle>(tex_key));
            {
                let mesh = texture.as_ref().and_then(|texture| {
                    output.shapes.iter().find_map(|clipped| match &clipped.shape {
                        Shape::Mesh(m) if m.texture_id == texture.id() => Some(m),
                        _ => None,
                    })
                });
                let updates = texture.as_ref().map_or(0, |texture| {
                    output.textures_delta.set.iter().filter(|(id, _)| **id == texture.id()).map(|(_, d)| d.len()).sum()
                });
                assert_eq!(updates, usize::from(upload));
                assert_eq!(mesh.is_some(), tone == HomeAmbientTone::OdinResting);
                if let Some(m) = mesh {
                    let id = texture.as_ref().unwrap().id();
                    assert_eq!(*same_id.get_or_insert(id), id);
                    assert_eq!(m.vertices.len(), 6);
                    assert!(m.vertices.iter().all(|v| crop.contains(v.pos)));
                    assert_eq!(m.vertices[0].pos, crop.left_top());
                    let want_u = crop.left() / (hero.width() * 0.25) - 0.0375;
                    assert!((m.vertices[0].uv.x - want_u).abs() < 0.0001);
                    assert!(m.vertices[1].uv.x - m.vertices[0].uv.x > 3.3);
                    assert!(m.vertices[0].color.a() > m.vertices[1].color.a());
                    assert!(m.vertices.iter().skip(4).all(|v| v.color.a() == 0));
                    assert!((m.vertices[4].pos.y - 504.0).abs() < 0.001);
                    if upload {
                        assert!(output.textures_delta.set.iter().any(|(tid, change)|
                            *tid == id && change.iter().any(|delta| delta.options.wrap_mode == egui::TextureWrapMode::Repeat)));
                    }
                }
            }
            output.textures_delta.clear();
        }
        let expected: Vec<_> = [a, a, b, b].into_iter().map(|url| home_ambient_uri(url, hero.size()).unwrap()).collect();
        assert_eq!(*loader.calls.lock().unwrap(), expected);
    }

    #[test]
    fn w22_resting_motif_stays_behind_real_home_cards_only_on_the_resting_route() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        for (odin, ready, scroll, covered, expected) in [
            (true,true,0.0,false,true),(true,false,0.0,false,false),
            (false,true,0.0,false,false),(true,true,38.0,false,false),(true,true,0.0,true,false),
        ] {
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            let mut model = sample_home_model(HomeTab::WhatsNew);
            model.installed_ready = ready;
            let game = model.carousel[0].focus_id;
            let mut actual_action = None;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(2.0), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(screen);
                    if covered { ui.disable(); }
                    bp.focus.current = Some(game);
                    bp.focus.begin(ui, None, !covered);
                    (_, actual_action) = draw_inner(&mut bp, ui, HomeDrawInput {
                        view, top: view.top() - scroll, scale: 1.5, now: 2.0,
                        lb:false,rb:false,start:false,glyph_family:GlyphFamily::Xbox,
                        reduced_motion:true,odin_recents:odin,
                    }, &model);
                },
            );
            out.textures_delta.clear();
            let key = Id::unique("bp-odin-home-resting-motifs-v1");
            let handle = ctx.data(|d| d.get_temp::<egui::TextureHandle>(key));
            assert_eq!(handle.is_some(), expected, "rest route {odin} {ready} {scroll} {covered}");
            if expected {
                assert_eq!(bp.focus.current, Some(game));
                assert_eq!(actual_action, Some(HomeAction::OpenGame(model.carousel[0].app_id)));
                let tid = handle.unwrap().id();
                let ellipse = out.shapes.iter().position(|clipped| matches!(&clipped.shape,
                    Shape::Mesh(m) if m.texture_id == tid)).unwrap();
                assert!(out.shapes.iter().skip(ellipse+1).any(|clipped| !clipped.shape.visual_bounding_rect().is_negative()));
            }
        }
    }

    #[test]
    fn w21_recents_honors_real_ui_contrast_and_short_circuits_other_routes() {
        let view = Rect::from_min_size(pos2(5.0, 12.0), vec2(768.0, 384.0));
        let real_contrast_reads = std::cell::Cell::new(0);
        let ui_contrast = || {
            real_contrast_reads.set(real_contrast_reads.get() + 1);
            true
        };
        assert!(!gamepad_recents_enabled(view, 2.5, true, true, true, ui_contrast));
        assert!(!gamepad_recents_enabled(view, 2.5, false, true, false, ui_contrast));
        assert!(!gamepad_recents_enabled(view, 2.5, true, false, false, ui_contrast));
        assert_eq!(real_contrast_reads.get(), 0);
        assert!(!gamepad_recents_enabled(view, 2.5, true, true, false, ui_contrast));
        assert_eq!(real_contrast_reads.get(), 1);
        assert!(gamepad_recents_enabled(view, 2.5, true, true, false, || false));
    }

    #[test]
    fn w21_odin_resting_palette_is_drawn_only_on_populated_uncovered_home() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        for (odin, ready, scroll, covered, expected) in [
            (true, true, 0.0, false, true), (true,true,0.0,true,false),
            (true, false, 0.0, false, false), (true, true, 80.0, false, false),
            (false, true, 0.0, false, false),
        ] {
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            let mut model = sample_home_model(HomeTab::WhatsNew);
            model.installed_ready = ready;
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(screen);
                    if covered { ui.disable(); }
                    bp.focus.current = Some(model.carousel[0].focus_id);
                    bp.focus.begin(ui, None, false);
                    let _ = draw_inner(&mut bp, ui, HomeDrawInput {
                        view, top: view.top() - scroll, scale: 1.5, now: 1.0,
                        lb: false, rb: false, start: false, glyph_family: GlyphFamily::Xbox,
                        reduced_motion: true, odin_recents: odin,
                    }, &model);
                },
            );
            output.textures_delta.clear();
            let mesh = output.shapes.iter().find_map(|clipped| match &clipped.shape {
                Shape::Mesh(m) if m.texture_id == egui::TextureId::default()
                    && m.vertices.len() == 16 && m.indices.len() == 54
                    && m.vertices[0].pos == screen.min => Some(m),
                _ => None,
            });
            assert_eq!(mesh.is_some(), expected, "odin={odin} ready={ready} scroll={scroll} covered={covered}");
            if let Some(m) = mesh {
                assert!(m.vertices.iter().all(|v| screen.contains(v.pos) && v.color.a() == 255));
                assert!(m.vertices[4].color.b() > m.vertices[7].color.b() + 16);
                assert!(m.vertices[8].color.g() > m.vertices[11].color.g() + 14);
                assert!(m.vertices.iter().skip(12).all(|v| v.color == SpPalette::GREYNEUTRAL_2));
            }
        }
    }

    #[test]
    fn w21_resting_art_is_dimmed_in_place_and_focus_spill_is_unchanged() {
        use std::sync::{Arc, Mutex, atomic::AtomicBool};
        let ctx = egui::Context::default();
        let loader = Arc::new(FocusWashLoader { ready: AtomicBool::new(true), calls: Mutex::new(Vec::new()) });
        ctx.add_texture_loader(loader.clone());
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0,1080.0));
        let hero = Rect::from_min_size(Pos2::ZERO, vec2(1920.0,595.0));
        let wash = Rect::from_min_max(pos2(-20.0,800.0), pos2(915.0,980.0));
        let url = "https://fixture.invalid/w21-hero.jpg";
        let wanted = home_ambient_uri(url, hero.size()).unwrap();
        let x = Rect::from_min_max(pos2(180.0, 230.0), pos2(1710.0, 540.0));
        let mut legacy_wash = None;
        for tone in [HomeAmbientTone::Legacy, HomeAmbientTone::OdinResting] {
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    assert_eq!(
                        paint_home_ambient(ui, hero, &[url], Some(wash), tone).as_deref(),
                        Some(wanted.as_str()),
                    );
                },
            );
            output.textures_delta.clear();
            let images: Vec<_> = output.shapes.iter().filter_map(|clipped| match &clipped.shape {
                Shape::Mesh(m) if m.texture_id == egui::TextureId::Managed(19) => Some(m),
                _ => None,
            }).collect();
            assert_eq!(images.len(), 2);
            let texture = egui::load::SizedTexture { id: egui::TextureId::Managed(19), size: vec2(384.0, 192.0) };
            let cropped = home_ambient_cover(texture, hero, x, tone).expect("existing UV cover");
            let alpha = images[0].vertices.iter().map(|v| v.color.a()).collect::<Vec<_>>();
            if tone == HomeAmbientTone::Legacy {
                assert!(alpha.iter().all(|a| *a == 31));
                legacy_wash = Some(images[1].vertices.clone());
            } else {
                assert!(alpha.iter().all(|a| *a <= 12) && alpha.iter().filter(|a| **a == 0).count() == 2);
                assert!(cropped.vertices.iter().all(|v| x.contains(v.pos) && v.color.a() < 8));
                assert_eq!(legacy_wash.as_ref().unwrap(), &images[1].vertices);
            }
        }
        assert_eq!(loader.calls.lock().unwrap().as_slice(), [wanted.clone(), wanted]);
    }

    #[test]
    fn w14_home_ambient_requests_only_small_all_over_blurred_derivatives() {
        let url = "https://fixture.invalid/art.jpg?kind=hero";
        for view in [vec2(1280.0, 435.0), vec2(1920.0, 595.2), vec2(600.0, 938.0)] {
            let uri = home_ambient_uri(url, view).expect("sized static derivative");
            assert!(!uri.ends_with(w::BLUR_BOTTOM_SUFFIX));
            let plain = uri.strip_suffix(w::BLUR_SUFFIX).expect("fully blurred variant");
            let (source, cover, width, height) = w::parse_sized(plain).expect("sized input");
            assert_eq!(source, url);
            assert!(cover && width <= 384 && height <= 384);
        }
        assert!(home_ambient_uri("https://fixture.invalid/art.gif", vec2(1920.0, 595.2)).is_none());
        assert!(home_ambient_uri(url, vec2(f32::NAN, 595.2)).is_none());
        assert!(home_ambient_uri("", vec2(1920.0, 595.2)).is_none());
    }

    #[test]
    fn w194_home_uses_only_landscape_art_with_clipped_stable_uv_and_tint() {
        let rect = Rect::from_min_size(Pos2::ZERO,vec2(1920.0,640.0));
        let texture = egui::load::SizedTexture { id:egui::TextureId::Managed(42),size:vec2(1920.,620.) };
        let mesh = gap5_hero_mesh(texture,rect,rect,1.0).unwrap();
        assert!(mesh.vertices.iter().all(|v| v.pos.y <= 495.0 && (0.0..=1.0).contains(&v.uv.x)));
        assert_eq!(mesh.vertices[0].color,Color32::from_gray(185));
        assert!(mesh.vertices.iter().any(|v| v.color == Color32::WHITE));
        let portrait = egui::load::SizedTexture {size:vec2(600.,900.),..texture};
        assert!(gap5_hero_mesh(portrait,rect,rect,1.0).is_none());
    }

    #[test]
    fn w14_home_ambient_texture_uses_dim_tint_and_preserves_cover_clip() {
        let rect = Rect::from_min_size(pos2(17.0, 9.0), vec2(1280.0, 360.0));
        let clip = Rect::from_min_max(pos2(117.0, 45.0), pos2(1217.0, 333.0));
        let id = egui::TextureId::Managed(19);
        let texture = egui::load::SizedTexture { id, size: vec2(384.0, 192.0) };
        let mesh = home_ambient_cover(texture, rect, clip, HomeAmbientTone::Legacy).expect("visible tinted cover");
        assert_eq!(mesh.texture_id, id);
        assert_eq!(mesh.vertices.len(), 4);
        for v in &mesh.vertices {
            assert!(clip.contains(v.pos));
            let expected_u = (v.pos.x - rect.left()) / rect.width();
            let expected_v = 0.21875 + (v.pos.y - rect.top()) / rect.height() * 0.5625;
            assert!((v.uv.x - expected_u).abs() < 0.0001);
            assert!((v.uv.y - expected_v).abs() < 0.0001);
            assert_eq!(v.color.a(), 31, "background art must remain ambient");
        }
        assert!(home_ambient_cover(texture, rect, clip.translate(vec2(0.0, 1000.0)), HomeAmbientTone::Legacy).is_none());
    }

    #[test]
    fn w14_home_missing_art_retains_the_dark_tone_without_loading_a_texture() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let hero = Rect::from_min_size(screen.min, vec2(screen.width(), 480.0));
        let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            assert!(paint_home_ambient(ui, hero, &[], None, HomeAmbientTone::Legacy).is_none());
        });
        frame.textures_delta.clear();
        let meshes = frame.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Mesh(m) if m.texture_id == egui::TextureId::default() => Some(m),
            _ => None,
        }).collect::<Vec<_>>();
        assert!(meshes.len() >= 2);
        assert!(meshes.iter().flat_map(|m| &m.vertices).any(|v| v.pos.y == hero.top()
            && v.color == Color32::from_rgb(20, 32, 45)));
        assert!(meshes.iter().flat_map(|m| &m.vertices).any(|v| v.pos.y == hero.bottom()
            && v.color == SpPalette::GREYNEUTRAL_2));
    }





    #[test]
    fn all_recents_painters_share_canonical_spacing_and_tail_reveal() {
        let view = Rect::from_min_size(pos2(0.0, 60.0), vec2(1920.0, 960.0));
        let legacy = compute_home_carousel_layout(view, view.top(), 6, 0.0, 1.5);
        let odin = compute_home_carousel_layout_with_gap(
            view, view.top(), 6, 0.0, 1.5, SpMetrics::CAROUSEL_CARD_GAP,
        );
        assert_eq!(legacy.cards[0], odin.cards[0]);
        assert_eq!(legacy.strip_rect, odin.strip_rect);
        assert_eq!(legacy.label_band_rect, odin.label_band_rect);
        for i in 0..odin.cards.len() {
            let a = legacy.cards[i].rect;
            let b = odin.cards[i].rect;
            assert!((b.left() - a.left()).abs() < 0.005);
            assert!((a.width() - b.width()).abs() < 0.005);
            assert_eq!(a.y_range(), b.y_range());
        }
        for pair in odin.cards.windows(2) {
            assert!((pair[1].rect.left() - pair[0].rect.right() - 1.5 * SpMetrics::CAROUSEL_CARD_GAP).abs() < 0.005);
        }
        assert!((odin.content_width - legacy.content_width).abs() < 0.005);
        assert!((odin.featured_separator.unwrap().center().x
            - legacy.featured_separator.unwrap().center().x).abs() < 0.005);
        let right_gap = (view.right() - odin.gutter) - odin.cards.last().unwrap().rect.right();
        let tail = compute_home_carousel_layout_with_gap(
            view, view.top(), 6, -right_gap, 1.5, SpMetrics::CAROUSEL_CARD_GAP,
        );
        assert!(tail.cards.last().unwrap().is_go_to_library);
        assert!((tail.cards.last().unwrap().rect.right() - (view.right() - odin.gutter)).abs() < 0.005);
    }

    #[test]
    fn recents_pitch_uses_one_scaled_gap_on_all_viewports() {
        for width in [640., 1280., 1920.] {
            let view = Rect::from_min_size(Pos2::ZERO, vec2(width,720.));
            let layout = compute_home_carousel_layout(view, view.top(), 6, 0.0, 1.5);
            for pair in layout.cards.windows(2) {
                let actual = pair[1].rect.left() - pair[0].rect.right();
                assert!((actual - SpMetrics::CAROUSEL_CARD_GAP * 1.5).abs() < 0.01);
            }
        }
    }
    #[test]
    fn w19_odin_recents_real_later_card_uses_the_new_spacing_but_same_action_and_id() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let model = sample_home_model(HomeTab::WhatsNew);
        let card = &model.carousel[2];
        for measured in [false, true] {
            let mut bp = BigPicture::default();
            let mut action = None;
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(view);
                    bp.focus.current = Some(card.focus_id);
                    bp.focus.begin(ui, None, true);
                    (_, action) = draw_inner(&mut bp, ui, HomeDrawInput {
                        view, top: view.top(), scale: 1.5, now: 1.0, lb: false, rb: false,
                        start: false, glyph_family: GlyphFamily::Xbox, reduced_motion: true,
                        odin_recents: measured,
                    }, &model);
                },
            );
            output.textures_delta.clear();
            assert_eq!(action, Some(HomeAction::OpenGame(card.app_id)));
            let layout = compute_home_carousel_layout(view, view.top(), model.carousel.len(), 0.0, 1.5);
            let expected = layout.cards[2].rect;
            assert_eq!(bp.focus.current, Some(card.focus_id));
            let (actual, place) = bp.focus.focused().expect("current-frame target");
            assert_eq!(place, Place::Page);
            assert!((actual.left() - expected.left()).abs() < 0.005, "{actual:?}, {expected:?}");
            assert_eq!(actual.y_range(), expected.y_range());
        }
    }

    #[test]
    fn w19_odin_recents_visible_tail_and_confirm_use_the_same_scroll_extent() {
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        for i in 1..=7u32 {
            let mut game = model.carousel[0].clone();
            game.app_id = i;
            game.focus_id = Id::unique(("w19-tail-item", i));
            model.carousel.push(game);
        }
        let expected = compute_home_carousel_layout_with_gap(
            view, view.top(), model.carousel.len(), 0.0, 1.5, SpMetrics::CAROUSEL_CARD_GAP,
        );
        let max_scroll = (expected.content_width - expected.strip_rect.width()).max(0.0);
        assert!(max_scroll > 0.0);
        let tail = go_to_library_id();
        bp.focus.current = Some(tail);
        let mut paint = |now: f64, confirm: bool, dpad: bool| {
            let mut selected = None;
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(view);
                    bp.focus.begin(ui, None, confirm);
                    bp.focus.moved = dpad;
                    (_, selected) = draw_inner(&mut bp, ui, HomeDrawInput {
                        view, top: view.top(), scale: 1.5, now, lb: false, rb: false, start: false,
                        glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: true,
                    }, &model);
                },
            );
            output.textures_delta.clear();
            selected
        };
        assert_eq!(paint(1.0, false, true), None);
        assert_eq!(paint(2.0, true, false), Some(HomeAction::OpenLibrary));
        assert!((bp.scroller("steam-home-carousel").pos - max_scroll).abs() < 0.01);
        let on_screen = ctx.read_response(tail).expect("tail rebound into actual visible focus").rect;
        assert!(view.contains_rect(on_screen));
        assert!((on_screen.right() - (view.right() - expected.gutter)).abs() < 0.01);
    }

    struct FocusWashLoader {
        ready: std::sync::atomic::AtomicBool,
        calls: std::sync::Mutex<Vec<String>>,
    }

    impl egui::load::TextureLoader for FocusWashLoader {
        fn id(&self) -> &str { "w18-home-wash-fixture" }

        fn load(
            &self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: egui::load::SizeHint,
        ) -> egui::load::TextureLoadResult {
            use egui::load::{LoadError, SizedTexture, TexturePoll};
            if !uri.ends_with(w::BLUR_SUFFIX) {
                return Err(LoadError::NotSupported);
            }
            self.calls.lock().unwrap().push(uri.to_owned());
            if self.ready.load(std::sync::atomic::Ordering::Relaxed) {
                Ok(TexturePoll::Ready { texture: SizedTexture {
                    id: egui::TextureId::Managed(19), size: vec2(384.0, 192.0),
                }})
            } else {
                Ok(TexturePoll::Pending { size: None })
            }
        }

        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }

    #[test]
    fn w18_home_focus_spill_is_under_the_actual_visible_focus_not_the_idle_cover() {
        let view = Rect::from_min_size(pos2(0.0, 60.0), vec2(1920.0, 960.0));
        let layout = compute_home_carousel_layout(view, view.top(), 4, 0.0, 1.5);
        let first = home_focus_wash_rect(&layout, view, Some(0), 1.5).expect("focus wash");
        let second = home_focus_wash_rect(&layout, view, Some(1), 1.5).expect("focus wash");
        assert!(first.top() < layout.label_band_rect.top());
        assert!(first.bottom() > layout.label_band_rect.bottom());
        assert!(first.bottom() < view.bottom());
        assert!(first.center().x < second.center().x);
        assert!(home_focus_wash_rect(&layout, view, None, 1.5).is_none());
        assert!(home_focus_wash_rect(&layout, view, Some(4), 1.5).is_none());
        let shifted = compute_home_carousel_layout(view, view.top(), 4, 10000.0, 1.5);
        assert!(home_focus_wash_rect(&shifted, view, Some(0), 1.5).is_none());
    }

    #[test]
    fn w18_home_focus_spill_has_transparent_edges_and_valid_center_strip_uvs() {
        let texture = egui::load::SizedTexture {
            id: egui::TextureId::Managed(19), size: vec2(384.0, 192.0),
        };
        let rect = Rect::from_min_max(pos2(-15.0, 800.0), pos2(950.0, 980.0));
        let m = home_focus_wash_mesh(texture, rect).expect("soft texture");
        assert_eq!(m.texture_id, texture.id);
        assert_eq!(m.vertices.len(), 25);
        assert_eq!(m.indices.len(), 96);
        let max_alpha = m.vertices.iter().map(|v| v.color.a()).max().unwrap();
        assert_eq!(max_alpha, 118);
        for (i, v) in m.vertices.iter().enumerate() {
            assert!(rect.contains(v.pos));
            assert!((0.199..=0.801).contains(&v.uv.x) && (0.419..=0.581).contains(&v.uv.y));
            if i % 5 == 0 || i % 5 == 4 || i < 5 || i >= 20 {
                assert_eq!(v.color.a(), 0);
            }
        }
        assert!(home_focus_wash_mesh(texture, Rect::NOTHING).is_none());
    }

    #[test]
    fn w18_home_focus_spill_reuses_one_ambient_uri_and_only_paints_ready_art() {
        use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};
        let ctx = egui::Context::default();
        let loader = Arc::new(FocusWashLoader {
            ready: AtomicBool::new(false), calls: Mutex::new(Vec::new()),
        });
        ctx.add_texture_loader(loader.clone());
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let hero = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 595.0));
        let wash = Rect::from_min_max(pos2(-20.0, 800.0), pos2(915.0, 980.0));
        let url = "https://fixture.invalid/home-wash.jpg";
        let wanted = home_ambient_uri(url, hero.size()).expect("the existing derivative");
        for (ready, area, count) in [(false, Some(wash), 0), (true, Some(wash), 2), (true, None, 1)] {
            loader.ready.store(ready, Ordering::Relaxed);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    assert_eq!(
                        paint_home_ambient(ui, hero, &[url], area, HomeAmbientTone::Legacy).as_deref(), Some(wanted.as_str()),
                    );
                },
            );
            out.textures_delta.clear();
            let meshes: Vec<_> = out.shapes.iter().filter_map(|clipped| match &clipped.shape {
                Shape::Mesh(m) if m.texture_id == egui::TextureId::Managed(19) =>
                    Some((m, clipped.clip_rect)),
                _ => None,
            }).collect();
            assert_eq!(meshes.len(), count, "ready={ready} focus={area:?}");
            if count == 2 {
                assert_eq!(meshes[1].1, wash.intersect(screen));
                assert_eq!(meshes[1].0.vertices.len(), 25);
            }
        }
        assert_eq!(loader.calls.lock().unwrap().as_slice(), [wanted.clone(), wanted.clone(), wanted]);
    }

    #[test]
    fn w18_home_draw_loses_the_focus_spill_when_focus_moves_to_the_header() {
        use std::sync::{Arc, Mutex, atomic::AtomicBool};
        let ctx = egui::Context::default();
        let loader = Arc::new(FocusWashLoader {
            ready: AtomicBool::new(true), calls: Mutex::new(Vec::new()),
        });
        ctx.add_texture_loader(loader);
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let model = sample_home_model(HomeTab::WhatsNew);
        let game = model.carousel[0].focus_id;
        let header = super::super::chrome::top_search_id();
        for (time, focus, expected) in [(1.0, game, true), (2.0, header, false)] {
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(screen);
                    bp.focus.current = Some(focus);
                    bp.focus.begin(ui, None, false);
                    let _ = draw_inner(&mut bp, ui, HomeDrawInput {
                        view, top: view.top(), scale: 1.5, now: time, lb: false, rb: false,
                        start: false, glyph_family: GlyphFamily::Xbox, reduced_motion: true,
                        odin_recents: true,
                    }, &model);
                },
            );
            output.textures_delta.clear();
            let has_wash = output.shapes.iter().any(|s| matches!(&s.shape, Shape::Mesh(m)
                if m.texture_id == egui::TextureId::Managed(19) && m.vertices.len() == 25));
            assert_eq!(has_wash, expected, "focus={focus:?}");
        }
    }

    #[test]
    fn w17_odin_tabs_draw_reference_badges_from_live_fields_without_flanking_button_names() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let row = Rect::from_min_size(pos2(450.0, 918.0), vec2(1020.0, 66.0));
        let tabs = [
            SpTabItem { id: HomeTab::WhatsNew.id(), label: "News stream", count: None, unread_dot: true },
            SpTabItem { id: HomeTab::Friends.id(), label: "Friends", count: Some(244), unread_dot: false },
            SpTabItem { id: HomeTab::Recommended.id(), label: "Recommended", count: None, unread_dot: false },
        ];
        let mut focus = Focus::default();
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                focus.begin(ui, None, false);
                assert_eq!(draw_odin_home_tab_row(
                    ui, &mut focus, row, screen, &tabs, 0, GlyphFamily::Xbox, 1.5, HomeTabRowStyle::Legacy,
                ), None);
            },
        );
        out.textures_delta.clear();
        let shapes = flatten_clipped_shapes(&out.shapes);
        let texts: Vec<_> = shapes.iter().filter_map(|shape| match shape {
            Shape::Text(x) => Some(x.galley.job.text.as_str()),
            _ => None,
        }).collect();
        assert!(texts.contains(&"244") && texts.contains(&icons::USERS), "{texts:?}");
        assert!(!texts.contains(&"LB") && !texts.contains(&"RB"), "{texts:?}");
        assert!(shapes.iter().any(|shape| matches!(shape, Shape::Circle(dot)
            if dot.fill == Color32::from_rgb(23, 125, 198) && (dot.radius * 2.0 - 18.75).abs() < 0.05
                && (dot.center.y - 955.5).abs() < 0.05)));
        assert!(shapes.iter().any(|shape| matches!(shape, Shape::Rect(badge)
            if badge.fill == Color32::from_rgb(30, 86, 50) && row.contains_rect(badge.rect)
                && (badge.rect.height() - 40.5).abs() < 0.05)));
        for tab in &tabs {
            let rect = ctx.read_response(tab.id).expect("click/tab target").rect;
            assert!(row.contains_rect(rect));
            assert!(rect.width() >= 44.0 && rect.height() >= 44.0);
        }
    }

    #[test]
    fn w17_odin_tabs_never_invent_a_friend_count_or_unread_mark() {
        let ctx = egui::Context::default();
        let row = Rect::from_min_size(pos2(100.0, 350.0), vec2(1100.0, 66.0));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let mut focus = Focus::default();
        let tabs = [
            SpTabItem { id: HomeTab::WhatsNew.id(), label: "News", count: None, unread_dot: false },
            SpTabItem { id: HomeTab::Friends.id(), label: "Friends", count: Some(0), unread_dot: false },
            SpTabItem { id: HomeTab::Recommended.id(), label: "Recommended", count: None, unread_dot: false },
        ];
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                focus.begin(ui, None, false);
                draw_odin_home_tab_row(
                    ui, &mut focus, row, screen, &tabs, 0, GlyphFamily::Xbox, 1.5, HomeTabRowStyle::Resting,
                );
            },
        );
        out.textures_delta.clear();
        let shapes = flatten_clipped_shapes(&out.shapes);
        assert!(!shapes.iter().any(|s| matches!(s, Shape::Text(t)
            if t.galley.job.text == "0" || t.galley.job.text == icons::USERS)));
        assert!(!shapes.iter().any(|s| matches!(s, Shape::Circle(t)
            if t.fill == Color32::from_rgb(23, 125, 198))));
    }

    #[test]
    fn w17_odin_home_reference_uses_physical_not_logical_viewport_room() {
        let high_dpi = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 450.0));
        assert!(gamepad_recents_enabled(high_dpi, 1.0, true, true, false, || false));
        assert!(gamepad_recents_enabled(high_dpi, 2.0, true, true, false, || false));
        assert!(!gamepad_recents_enabled(high_dpi, f32::NAN, true, true, false, || false));
        assert!(!gamepad_recents_enabled(high_dpi, 2.0, true, true, true, || false));
        assert!(!gamepad_recents_enabled(high_dpi, 2.0, false, true, false, || false));
    }

#[test]
    fn w25_resting_friend_badge_paints_filled_people_preserving_count_and_hit_geometry() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let row = Rect::from_min_size(pos2(450.0, 918.0), vec2(1020.0, 66.0));
        let tabs = [
            SpTabItem { id: HomeTab::WhatsNew.id(), label: "News", count: None, unread_dot: true },
            SpTabItem { id: HomeTab::Friends.id(), label: "Friends", count: Some(1_240), unread_dot: false },
            SpTabItem { id: HomeTab::Recommended.id(), label: "Recommended", count: None, unread_dot: false },
        ];
        let render = |resting, focused| {
            let ctx = egui::Context::default();
            let mut focus = Focus::default();
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
                |ui| {
                    if focused {
                        focus.current = Some(HomeTab::Friends.id());
                    }
                    focus.begin(ui, None, focused);
                    assert_eq!(
                        draw_odin_home_tab_row(
                            ui, &mut focus, row, screen, &tabs, 0, GlyphFamily::Xbox, 1.5,
                            HomeTabRowStyle::for_home(resting, false),
                        ),
                        focused.then_some(HomeTab::Friends.index()),
                    );
                },
            );
            out.textures_delta.clear();
            let hits: [Rect; 3] = std::array::from_fn(|i| {
                ctx.read_response(tabs[i].id).expect("real tab").rect
            });
            (hits, out.shapes)
        };
        let (legacy_hits, legacy) = render(false, false);
        let (resting_hits, resting) = render(true, false);
        let (focused_hits, focused) = render(true, true);
        assert_eq!(resting_hits, legacy_hits);
        assert_eq!(resting_hits, focused_hits);
        for hit in resting_hits {
            assert!(row.contains_rect(hit) && hit.height() >= 44.0 && hit.width() >= 44.0);
        }
        let day = Color32::from_rgb(169, 171, 174);
        let pill = Color32::from_rgb(30, 86, 50);
        let visible_count = Color32::from_rgb(187, 190, 193);
        for (shapes, resting_style, has_figures) in [
            (&legacy, false, false), (&resting, true, true), (&focused, true, false),
        ] {
            let shapes = flatten_clipped_shapes(shapes);
            let circle_heads: Vec<_> = shapes.iter().filter_map(|shape| match shape {
                Shape::Circle(c) if c.fill == day => Some(c),
                _ => None,
            }).collect();
            let bodies: Vec<_> = shapes.iter().filter_map(|shape| match shape {
                Shape::Path(p) if p.fill == day => Some(p),
                _ => None,
            }).collect();
            let capsule = shapes.iter().find_map(|shape| match shape {
                Shape::Rect(r) if r.fill == pill => Some(r.rect),
                _ => None,
            }).expect("positive friend count badge");
            let digits = shapes.iter().find_map(|shape| match shape {
                Shape::Text(t) if t.galley.job.text == "1240" => Some(t),
                _ => None,
            }).expect("actual four-digit number");
            let expected_h = if resting_style { 31.24 } else { 40.5 };
            let expected_font = if resting_style { 17.04 } else { 21.0 };
            assert!((capsule.height() - expected_h).abs() < 0.05);
            assert!((digits.galley.job.sections[0].format.font_id.size - expected_font).abs() < 0.05);
            assert!(capsule.contains_rect(digits.galley.mesh_bounds.translate(digits.pos.to_vec2())));
            let outline = shapes.iter().any(|shape| {
                matches!(shape, Shape::Text(t) if t.galley.job.text == icons::USERS)
            });
            assert_eq!((circle_heads.len(), bodies.len(), outline),
                if has_figures { (2, 2, false) } else { (0, 0, true) });
            if has_figures {
                assert_eq!(digits.fallback_color, visible_count);
                let luminance = |c: Color32| {
                    let linear = |d| {
                        let d = f32::from(d) / 255.0;
                        if d <= 0.04045 { d / 12.92 } else { ((d + 0.055) / 1.055).powf(2.4) }
                    };
                    0.2126 * linear(c.r()) + 0.7152 * linear(c.g()) + 0.0722 * linear(c.b())
                };
                assert!((luminance(visible_count) + 0.05) / (luminance(pill) + 0.05) >= 4.5);
                let ink = circle_heads.iter().fold(Rect::NOTHING, |bounds, c| {
                    bounds.union(Rect::from_center_size(c.center, vec2(c.radius, c.radius) * 2.0))
                });
                let ink = bodies.iter().flat_map(|p| &p.points).fold(ink, |bounds, &v| {
                    bounds.union(Rect::from_min_max(v, v))
                });
                assert!(capsule.contains_rect(ink));
                let icon_box = Rect::from_min_size(
                    pos2(capsule.left() + 7.81, capsule.center().y - 11.36), vec2(22.72, 22.72),
                );
                assert!(icon_box.expand(0.01).contains_rect(ink), "{ink:?}");
                assert!(ink.right() < digits.pos.x);
            }
            let expected_diameter = if resting_style { 14.2 } else { 18.75 };
            assert!(shapes.iter().any(|s| matches!(s, Shape::Circle(c) if
                c.fill == Color32::from_rgb(23, 125, 198)
                    && (c.radius * 2.0 - expected_diameter).abs() < 0.05)));
        }
    }

    #[test]
    fn w25_real_home_limits_badge_style_to_first_screen_keeps_real_count_and_shoulder_action() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let icon_ink = Color32::from_rgb(169, 171, 174);
        for (odin, scroll, enabled, ready, populated, count, expect_figure) in [
            (true, 0.0, true, true, true, 32, true),
            (true, 48.0, true, true, true, 32, false),
            (true, 0.0, false, true, true, 32, false),
            (false, 0.0, true, true, true, 32, false),
            (true, 0.0, true, false, true, 32, false),
            (true, 0.0, true, true, false, 32, false),
            (true, 0.0, true, true, true, 0, false),
        ] {
            let mut model = sample_home_model(HomeTab::WhatsNew);
            model.installed_ready = ready;
            model.online_friends_count = count;
            if !populated {
                model.carousel.clear();
            }
            let mut bp = BigPicture::default();
            let ctx = egui::Context::default();
            let mut action = None;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(screen);
                    if !enabled {
                        ui.disable();
                    }
                    bp.focus.current = model.carousel.first().map(|c| c.focus_id);
                    bp.focus.begin(ui, None, false);
                    (_, action) = draw_inner(&mut bp, ui, HomeDrawInput {
                        view, top: view.top() - scroll, scale: 1.5, now: 1.0,
                        lb: false, rb: true, start: false,
                        glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: odin,
                    }, &model);
                },
            );
            out.textures_delta.clear();
            if enabled {
                assert_eq!(action, Some(HomeAction::SelectTab(HomeTab::Friends)));
            }
            let shapes = flatten_clipped_shapes(&out.shapes);
            let glyph = shapes.iter().filter(|s| matches!(s, Shape::Circle(c) if c.fill == icon_ink)).count();
            assert_eq!(glyph, if expect_figure { 2 } else { 0 },
                "odin={odin}, scroll={scroll}, enabled={enabled}, ready={ready}, populated={populated}, count={count}");
            assert_eq!(shapes.iter().any(|s| matches!(s, Shape::Text(t) if t.galley.job.text == "32")), count > 0);
        }
    }

    #[test]
    fn w26_odin_home_native_zh_tab_label_preserves_hit_rows_active_focus_and_fallback() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let row = Rect::from_min_size(pos2(450.0, 918.0), vec2(1020.0, 66.0));
        let tabs = [
            SpTabItem { id: HomeTab::WhatsNew.id(), label: "News", count: None, unread_dot: true },
            SpTabItem { id: HomeTab::Friends.id(), label: "Friends", count: Some(32), unread_dot: false },
            SpTabItem { id: HomeTab::Recommended.id(), label: "Recommended", count: None, unread_dot: false },
        ];
        let family = ui::theme::odin_home_zh_label_family();
        let render = |has_family: bool, style: HomeTabRowStyle, on_friends: bool| {
            let ctx = egui::Context::default();
            if has_family {
                let mut fonts = egui::FontDefinitions::default();
                // Portable fixture for paint routing: the production face
                // loader separately certifies the specific native SC face.
                let baseline = fonts.families[&egui::FontFamily::Proportional].clone();
                fonts.families.insert(family.clone(), baseline);
                ctx.set_fonts(fonts);
            }
            let mut focus = Focus::default();
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    if on_friends {
                        focus.current = Some(HomeTab::Friends.id());
                    }
                    focus.begin(ui, None, on_friends);
                    assert_eq!(
                        draw_odin_home_tab_row(
                            ui, &mut focus, row, screen, &tabs, 0, GlyphFamily::Xbox, 1.5, style,
                        ),
                        on_friends.then_some(HomeTab::Friends.index()),
                    );
                },
            );
            output.textures_delta.clear();
            let hits: [Rect; 3] = std::array::from_fn(|i| ctx.read_response(tabs[i].id).unwrap().rect);
            let picked = tabs.iter().map(|tab| {
                flatten_clipped_shapes(&output.shapes).into_iter().find_map(|s| match s {
                    Shape::Text(t) if t.galley.job.text == tab.label => {
                        Some(t.galley.job.sections[0].format.font_id.family == family)
                    }
                    _ => None,
                }).expect("exactly one original label")
            }).collect::<Vec<_>>();
            (hits, picked)
        };
        let (legacy, _) = render(false, HomeTabRowStyle::Legacy, false);
        for (has_face, resting, chinese, focused, expected) in [
            (true, true, true, false, [true, true, true]),
            (true, true, true, true, [true, false, true]),
            (true, false, true, false, [false, false, false]),
            (true, true, false, false, [false, false, false]),
            (false, true, true, false, [false, false, false]),
        ] {
            let (rects, native) = render(has_face, HomeTabRowStyle::for_home(resting, chinese), focused);
            assert_eq!(rects, legacy);
            assert_eq!(native, expected);
        }
    }

    fn w52i_home_tab_cjk_context() -> egui::Context {
        // A checked-in subset with real Han glyphs; not a weight or native
        // installation fixture. Keep this registration in this context only.
        let mut fonts = egui::FontDefinitions::default();
        let family = w::font_bold(16.0).family;
        let native = ui::theme::odin_home_zh_label_family();
        let key = "home-tab-cjk-fixture";
        fonts.font_data.insert(
            key.into(),
            std::sync::Arc::new(egui::FontData::from_static(include_bytes!(
                "sort_font_w52/DroidSansFallback-W52.ttf"
            ))),
        );
        let mut stack = fonts.families[&egui::FontFamily::Proportional].clone();
        stack.insert(0, key.into());
        fonts.families.insert(family, stack);
        fonts.families.insert(native, vec![key.into()]);
        let ctx = egui::Context::default();
        ctx.set_fonts(fonts);
        ctx
    }

    fn w52i_home_tab_input(row: Rect, ppp: f32) -> egui::RawInput {
        let mut raw = egui::RawInput { screen_rect: Some(row.expand(40.0)), ..Default::default() };
        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
        raw
    }

    #[test]
    fn w52i_odin_home_zh_tab_ink_and_addons_share_stable_hits() {
        let tabs = [
            SpTabItem { id: HomeTab::WhatsNew.id(), label: "好友在玩", count: None, unread_dot: true },
            SpTabItem { id: HomeTab::Friends.id(), label: "好友", count: Some(1240), unread_dot: false },
            SpTabItem { id: HomeTab::Recommended.id(), label: "正在玩", count: None, unread_dot: false },
        ];
        let native = ui::theme::odin_home_zh_label_family();
        for (s, ppp) in [(1.0, 1.0), (1.5, 1.25)] {
            let ctx = w52i_home_tab_cjk_context();
            let row = Rect::from_min_size(pos2(60.0, 80.0), vec2(560.0 * s, 48.0 * s));
            let mut stable_hits = None;
            for current in [None, Some(0), Some(1)] {
                let mut focus = Focus::default();
                let out = ctx.run_ui(w52i_home_tab_input(row, ppp), |ui| {
                    focus.current = current.map(|i| tabs[i].id);
                    focus.begin(ui, None, current.is_some());
                    assert_eq!(
                        draw_odin_home_tab_row(
                            ui, &mut focus, row, row, &tabs, 0, GlyphFamily::Xbox, s,
                            HomeTabRowStyle::RestingSimplifiedChinese,
                        ),
                        current,
                    );
                });
                let hits: [Rect; 3] = std::array::from_fn(|i| ctx.read_response(tabs[i].id).unwrap().rect);
                assert_eq!(*stable_hits.get_or_insert(hits), hits);
                assert!(hits.windows(2).all(|pair| pair[0].right() < pair[1].left()));
                let shapes = flatten_clipped_shapes(&out.shapes);
                let text = |name: &str| shapes.iter().find_map(|shape| match shape {
                    Shape::Text(t) if t.galley.job.text == name => {
                        Some((&t.galley, t.galley.mesh_bounds.translate(t.pos.to_vec2())))
                    }
                    _ => None,
                }).expect("drawn tab text");
                for (i, tab) in tabs.iter().enumerate() {
                    let (galley, ink) = text(tab.label);
                    assert_eq!(galley.job.sections[0].format.font_id.family == native, current != Some(i));
                    assert!(ink.is_positive() && hits[i].contains_rect(ink));
                }
                let dot = shapes.iter().find_map(|shape| match shape {
                    Shape::Circle(c) if c.fill == Color32::from_rgb(23, 125, 198) =>
                        Some(Rect::from_center_size(c.center, egui::Vec2::splat(c.radius * 2.0))),
                    _ => None,
                }).expect("unread dot");
                let badge = shapes.iter().find_map(|shape| match shape {
                    Shape::Rect(r) if r.fill == Color32::from_rgb(30, 86, 50) => Some(r.rect),
                    _ => None,
                }).expect("friend badge");
                assert!(hits[0].contains_rect(dot) && text(tabs[0].label).1.right() < dot.left());
                assert!(hits[1].contains_rect(badge) && text(tabs[1].label).1.right() < badge.left());
                assert!(badge.contains_rect(text("1240").1));
                // Change only the egui scale, never apply the native DPR a second time.
                assert!((dot.width() - 14.2 * s / 1.5).abs() < 0.01);
                assert!((badge.height() - 31.24 * s / 1.5).abs() < 0.01);
            }
        }
    }

    #[test]
    fn w52i_odin_home_zh_overflow_keeps_elided_ink_out_of_dot_lane() {
        let tabs = [
            SpTabItem { id: HomeTab::WhatsNew.id(), label: "好友在玩好友在玩好友在玩", count: None, unread_dot: true },
            SpTabItem { id: HomeTab::Friends.id(), label: "正在玩好友正在玩好友", count: Some(1240), unread_dot: false },
            SpTabItem { id: HomeTab::Recommended.id(), label: "好友好友好友好友好友好友", count: None, unread_dot: false },
        ];
        let family = w::font_bold(16.0).family;
        for (s, ppp) in [(1.0, 1.0), (1.5, 1.25)] {
            let ctx = w52i_home_tab_cjk_context();
            let row = Rect::from_min_size(pos2(60.0, 80.0), vec2(108.0 * s, 48.0 * s));
            for i in [0, 1, 2, 1, 0] {
                let mut focus = Focus::default();
                let out = ctx.run_ui(w52i_home_tab_input(row, ppp), |ui| {
                    focus.current = Some(tabs[i].id);
                    focus.begin(ui, None, true);
                    assert_eq!(
                        draw_odin_home_tab_row(
                            ui, &mut focus, row, row, &tabs, 0, GlyphFamily::Xbox, s,
                            HomeTabRowStyle::RestingSimplifiedChinese,
                        ),
                        Some(i),
                    );
                    assert!(tabs.iter().all(|tab| focus.exists(tab.id)));
                });
                let hit = ctx.read_response(tabs[i].id).unwrap().rect;
                assert!(row.expand(0.001).contains_rect(hit));
                assert!((hit.width() - row.width()).abs() < 0.001);
                let (label_clip, label) = out.shapes.iter().find_map(|shape| match &shape.shape {
                    Shape::Text(t) if t.galley.job.text.starts_with(tabs[i].label) => Some((shape.clip_rect, t)),
                    _ => None,
                }).expect("visible overflow tab label");
                assert!(label.galley.elided && label.galley.rows.len() == 1);
                assert_eq!(label.galley.job.sections[0].format.font_id.family, family);
                let visible_ink = label_clip.intersect(label.galley.mesh_bounds.translate(label.pos.to_vec2()));
                assert!(visible_ink.is_positive() && hit.expand(0.001).contains_rect(visible_ink));
                if i == 0 {
                    let dot = out.shapes.iter().find_map(|shape| match &shape.shape {
                        Shape::Circle(c) if c.fill == SpPalette::BLUE_8 => Some(c),
                        _ => None,
                    }).expect("visible overflow dot");
                    assert!(hit.contains_rect(Rect::from_center_size(dot.center, egui::Vec2::splat(dot.radius * 2.0))));
                    // The scissor must enforce the separation even for a glyph
                    // whose actual ink is wider than its measured advance.
                    assert!(label_clip.right() < dot.center.x - dot.radius);
                }
            }
        }
    }

    #[test]
    fn w17_odin_tab_pointer_and_shoulder_get_to_the_same_home_action() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let model = sample_home_model(HomeTab::WhatsNew);
        bp.focus.current = Some(model.carousel[0].focus_id);
        let mut step = |now: f64, events: Vec<egui::Event>, rb| {
            let mut action = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), events, time: Some(now), ..Default::default()
            }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.begin(ui, None, false);
                (_, action) = draw_inner(&mut bp, ui, HomeDrawInput {
                    view, top: view.top(), scale: 1.5, now, lb: false, rb, start: false,
                    glyph_family: GlyphFamily::Xbox, reduced_motion: true, odin_recents: true,
                }, &model);
            });
            out.textures_delta.clear();
            action
        };
        assert_eq!(step(1.0, vec![], false), None);
        let clicked = ctx.read_response(HomeTab::Friends.id()).expect("live Home tab").rect.center();
        let button = |pressed| egui::Event::PointerButton {
            pos: clicked, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        step(1.1, vec![egui::Event::PointerMoved(clicked), button(true)], false);
        assert_eq!(step(1.2, vec![button(false)], false), Some(HomeAction::SelectTab(HomeTab::Friends)));
        assert_eq!(step(1.3, vec![], true), Some(HomeAction::SelectTab(HomeTab::Friends)));
    }

    #[test]
    fn w16_odin_featured_paint_matches_the_observed_active_size_without_moving_the_hit_rect() {
        let card = Rect::from_min_size(pos2(46.08, 504.0), vec2(324.0 * (460.0 / 215.0), 324.0));
        assert_eq!(odin_featured_painter_rect(card, 0.0, false), card);
        assert_eq!(odin_featured_painter_rect(card, 1.0, true), card);
        assert_eq!(odin_featured_painter_rect(card, f32::NAN, false), card);
        let tuned_input = odin_featured_painter_rect(card, 1.0, false);
        let shown = primitives::sp_capsule_card_rect(tuned_input, 1.0, false);
        let common = primitives::sp_capsule_card_rect(card, 1.0, false);
        assert!((shown.width() / card.width() - 1.025).abs() < 1e-4);
        assert!((common.width() / card.width() - 1.040).abs() < 1e-4);
        assert!(shown.center().distance(card.center()) < 0.001);
        assert!((shown.left() - 37.4).abs() < 0.1);
        assert!((shown.top() - 500.0).abs() < 0.1);
    }

    #[test]
    fn w16_odin_caption_scope_keeps_startup_scrolled_and_other_modes() {
        let view = Rect::from_min_size(pos2(0.0, 60.0), vec2(1920.0, 960.0));
        assert!(gamepad_recents_enabled(view, 1.0, true, true, false, || false));
        assert!(!gamepad_recents_enabled(view, 1.0, true, true, true, || false));
        assert!(!gamepad_recents_enabled(view, 1.0, true, false, false, || false));
        assert!(!gamepad_recents_enabled(view, 1.0, false, true, false, || false));
        assert!(gamepad_recents_enabled(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0)), 1.0, true, true, false, || false));
        assert!(!show_recents_heading(true, true, 0.0));
        assert!(show_recents_heading(false, true, 0.0));
        assert!(show_recents_heading(true, false, 0.0));
        assert!(show_recents_heading(true, true, 65.0));
    }



    use std::sync::Arc;

    struct W24PortraitLoader {
        portrait: String,
        local_portrait: Option<String>,
        header: String,
        hero: String,
        phase: std::sync::atomic::AtomicU8,
        calls: std::sync::Mutex<Vec<String>>,
    }

    impl W24PortraitLoader {
        fn new(app_id: AppId, phase: u8) -> Self {
            Self {
                portrait: art::capsule(app_id), header: art::header(app_id), hero: art::hero(app_id),
                local_portrait: None,
                phase: std::sync::atomic::AtomicU8::new(phase),
                calls: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl egui::load::TextureLoader for W24PortraitLoader {
        fn id(&self) -> &str { "w24-home-portrait-fixture" }

        fn load(
            &self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: egui::load::SizeHint,
        ) -> egui::load::TextureLoadResult {
            use egui::load::{LoadError,SizedTexture,TexturePoll};
            let phase=self.phase.load(std::sync::atomic::Ordering::Relaxed);
            let ready=|id,size| Ok(TexturePoll::Ready { texture: SizedTexture {
                id:egui::TextureId::User(id),size,
            }});
            if self.local_portrait.as_deref() == Some(uri) {
                self.calls.lock().unwrap().push(uri.into());
                ready(713, vec2(60.0, 90.0))
            } else if uri.starts_with(&self.portrait) {
                self.calls.lock().unwrap().push(uri.into());
                match phase {
                    0 => Ok(TexturePoll::Pending { size: None }),
                    1 => ready(710, vec2(360.0,540.0)),
                    _ => Err(LoadError::Loading("HTTP 404 fixture portrait".into())),
                }
            } else if uri.starts_with(&self.header) {
                self.calls.lock().unwrap().push(uri.into());
                if phase == 3 { Err(LoadError::Loading("HTTP 404 fixture header".into())) }
                else { ready(711,vec2(460.0,215.0)) }
            } else if uri.starts_with(&self.hero) {
                ready(712,vec2(380.0,202.0))
            } else {
                Err(LoadError::NotSupported)
            }
        }

        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }

    #[test]
    fn featured_home_slot_still_requests_wide_header_art() {
        let ctx = egui::Context::default();
        let mut card = sample_home_model(HomeTab::WhatsNew).carousel.remove(0);
        card.app_id = 982_701;
        let loader = Arc::new(W24PortraitLoader::new(card.app_id, 2));
        ctx.add_texture_loader(loader.clone());
        let card_rect = Rect::from_min_size(pos2(32.0, 24.0), vec2(460.0, 215.0));
        let hit = Hit { focused: false, activated: false, glow: 0.0, response: None };
        let mut out = ctx.run_ui(Default::default(), |ui| {
            paint_carousel_game_capsule(ui, card_rect, &card, HomeCapsuleArt::Featured,
                &hit, SpCapsuleStyle::default(), 1.0);
        });
        out.textures_delta.clear();
        let calls = loader.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert!(w::parse_sized(&calls[0]).is_some_and(|(url, cover, ..)|
            url == loader.header.as_str() && cover));
    }

    #[test]
    fn home_portrait_slots_never_request_header_while_pending_or_missing() {
        let ctx = egui::Context::default();
        let app_id = 982_702;
        let loader = Arc::new(W24PortraitLoader::new(app_id, 0));
        ctx.add_texture_loader(loader.clone());
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let card = Rect::from_min_size(pos2(960.0, 504.0), vec2(216.0, 324.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let c = &mut model.carousel[0];
        c.app_id = app_id;
        c.title = "Actual title fallback".into();
        let hit = Hit { focused: false, activated: false, glow: 0.0, response: None };
        for mode in [HomeCapsuleArt::Portrait, HomeCapsuleArt::OdinPortrait] {
            for (phase, title) in [(0, true), (1, false), (2, true)] {
                loader.phase.store(phase, std::sync::atomic::Ordering::Relaxed);
                loader.calls.lock().unwrap().clear();
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| assert_eq!(paint_carousel_game_capsule(
                        ui, card, c, mode, &hit, SpCapsuleStyle::default(), 1.5,
                    ), card),
                );
                out.textures_delta.clear();
                let calls = loader.calls.lock().unwrap();
                assert_eq!(calls.len(), 1, "{calls:?}");
                assert!(w::parse_sized(&calls[0]).is_some_and(|(url, cover, ..)|
                    url == loader.portrait.as_str() && cover));
                assert_eq!(out.shapes.iter().any(|s|
                    matches!(&s.shape, Shape::Text(t) if t.galley.text() == c.title)), title);
            }
        }
    }

    #[test]
    fn real_home_requests_only_portrait_for_its_neighbour_without_moving_a_navigation() {
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1920.0,1080.0));
        let view=Rect::from_min_max(pos2(0.0,60.0),pos2(1920.0,1020.0));
        for (odin, scroll) in [(true, 0.0), (true, 32.0), (false, 0.0)] {
            let ctx=egui::Context::default();
            let mut model=sample_home_model(HomeTab::WhatsNew);
            let c=&mut model.carousel[1];
            c.app_id=982_703;
            let app_id=c.app_id;
            let game=c.focus_id;
            let loader=Arc::new(W24PortraitLoader::new(app_id, 2));
            ctx.add_texture_loader(loader.clone());
            let mut bp=BigPicture::default();
            let mut action=None;
            let mut out=ctx.run_ui(
                egui::RawInput { screen_rect:Some(screen), time:Some(1.0), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(screen);
                    bp.focus.current=Some(game);
                    bp.focus.begin(ui,None,true);
                    (_,action)=draw_inner(&mut bp,ui,HomeDrawInput {
                        view,top:view.top()-scroll,scale:1.5,now:1.0,
                        lb:false,rb:false,start:false,glyph_family:GlyphFamily::Xbox,
                        reduced_motion:true,odin_recents:odin,
                    },&model);
                },
            );
            out.textures_delta.clear();
            assert_eq!(action,Some(HomeAction::OpenGame(app_id)));
            let layout=if odin {compute_home_carousel_layout_with_gap(view,view.top()-scroll, model.carousel.len(),0.0,1.5,SpMetrics::CAROUSEL_CARD_GAP)}
                else {compute_home_carousel_layout(view,view.top()-scroll,model.carousel.len(),0.0,1.5)};
            assert_eq!(bp.focus.focused().unwrap().0, layout.cards[1].rect);
            let calls = loader.calls.lock().unwrap();
            assert!(calls.iter().any(|uri| uri.starts_with(&loader.portrait)));
            assert!(!calls.iter().any(|uri| uri.starts_with(&loader.header)));
        }
    }

    #[test]
    fn tb0_home_portrait_painter_uses_current_owner_without_wide_fallback() {
        use std::time::{Duration, Instant};

        let root = tempfile::tempdir().unwrap();
        let grid = root.path().join("userdata/7/config/grid");
        std::fs::create_dir_all(&grid).unwrap();
        let mut card = sample_home_model(HomeTab::WhatsNew).carousel.remove(1);
        card.app_id = 983_704;
        let path = grid.join(format!("{}p.png", card.app_id));
        image::RgbImage::new(60, 90).save(&path).unwrap();
        let local_url = reqwest::Url::from_file_path(path).unwrap().to_string();
        let mut fixture = W24PortraitLoader::new(card.app_id, 1);
        fixture.local_portrait = Some(local_url.clone());
        let loader = Arc::new(fixture);
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        ctx.add_texture_loader(loader.clone());
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let rect = Rect::from_min_size(pos2(960.0, 504.0), vec2(216.0, 324.0));
        let hit = Hit { focused: false, activated: false, glow: 0.0, response: None };

        // Reuse the same UI context to catch stale artwork across an account switch.
        for (owner, expected) in [(7, local_url.as_str()), (8, loader.portrait.as_str())] {
            loader.calls.lock().unwrap().clear();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        ui.set_clip_rect(screen);
                        assert_eq!(paint_carousel_game_capsule_with_art(
                            ui, rect, &card, HomeCapsuleArt::OdinPortrait, &hit,
                            SpCapsuleStyle::default(), 1.5, Some((root.path(), rt.handle(), owner)),
                        ), rect);
                    },
                );
                out.textures_delta.clear();
                let calls = loader.calls.lock().unwrap();
                if !calls.is_empty() {
                    assert!(calls.iter().all(|uri| if owner == 7 {
                        uri == expected // file:// requests use the original URI.
                    } else {
                        w::parse_sized(uri).is_some_and(|(url, cover, ..)| url == expected && cover)
                    }), "owner={owner} requests={calls:?}");
                    break;
                }
                drop(calls);
                assert!(Instant::now() < deadline, "portrait lookup did not finish for owner={owner}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    #[test]
    fn w29_idle_odin_portrait_scales_opaque_art_ink_without_touching_focus() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let card_rect = Rect::from_min_size(pos2(940.0, 504.0), vec2(216.0, 324.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let card = &mut model.carousel[1];
        card.app_id = 982_901;
        let subdued = Color32::from_gray(230);
        for (phase, mode, focused, glow, expect_color, texture_id) in [
            (1, HomeCapsuleArt::OdinPortrait, false, 0.0, subdued, 710),
            (1, HomeCapsuleArt::OdinPortrait, true, 0.0, Color32::WHITE, 710),
            (1, HomeCapsuleArt::OdinPortrait, false, 0.4, Color32::WHITE, 710),
            (1, HomeCapsuleArt::Portrait, false, 0.0, Color32::WHITE, 710),
        ] {
            let ctx = egui::Context::default();
            let loader = Arc::new(W24PortraitLoader::new(card.app_id, phase));
            ctx.add_texture_loader(loader.clone());
            let hit = Hit { focused, activated: false, glow, response: None };
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    paint_carousel_game_capsule(
                        ui, card_rect, card, mode, &hit, SpCapsuleStyle::default(), 1.5,
                    );
                },
            );
            out.textures_delta.clear();
            let prim = ctx.tessellate(out.shapes, out.pixels_per_point);
            let opaque: Vec<_> = prim.iter().flat_map(|p| match &p.primitive {
                egui::epaint::Primitive::Mesh(m) if m.texture_id == egui::TextureId::User(texture_id) => {
                    m.vertices.iter().filter(|v| v.color.a() == 255).collect::<Vec<_>>()
                }
                _ => Vec::new(),
            }).collect();
            assert!(opaque.iter().any(|v| v.color == expect_color), "phase={phase} focused={focused} glow={glow}");
            assert!(!opaque.iter().any(|v| v.color == if expect_color == subdued { Color32::WHITE } else { subdued }));
            if phase == 1 && glow == 0.0 {
                let uv = opaque.iter().fold(Rect::NOTHING, |r, v| r.union(Rect::from_min_max(v.uv, v.uv)));
                assert!(uv.left() < 0.02 && uv.top() < 0.02 && uv.right() > 0.98 && uv.bottom() > 0.98);
            }
            let calls = loader.calls.lock().unwrap();
            assert_eq!(calls.iter().filter(|u| u.starts_with(&loader.portrait)).count(), 1);
            assert!(!calls.iter().any(|u| u.starts_with(&loader.header)));
        }
    }

    #[test]
    fn w29_real_home_dims_only_ready_idle_portrait_without_changing_a() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0),pos2(1920.0, 1020.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        model.carousel[1].app_id = 982_902;
        for (odin, scroll, target, expected) in [
            (true, 0.0, 0, Color32::from_gray(230)),
            (true, 0.0, 1, Color32::WHITE),
            (true, 40.0, 0, Color32::WHITE),
            (false, 0.0, 0, Color32::WHITE),
        ] {
            let mut bp = BigPicture::default();
            let ctx = egui::Context::default();
            ctx.add_texture_loader(Arc::new(W24PortraitLoader::new(model.carousel[1].app_id, 1)));
            let mut action = None;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(screen);
                    bp.focus.current = Some(model.carousel[target].focus_id);
                    bp.focus.begin(ui, None, true);
                    (_, action) = draw_inner(&mut bp, ui, HomeDrawInput {
                        view, top: view.top() - scroll, scale: 1.5, now: 1.0,
                        lb: false, rb: false, start: false, glyph_family: GlyphFamily::Xbox,
                        reduced_motion: true, odin_recents: odin,
                    }, &model);
                },
            );
            out.textures_delta.clear();
            assert_eq!(action, Some(HomeAction::OpenGame(model.carousel[target].app_id)));
            let prim = ctx.tessellate(out.shapes, out.pixels_per_point);
            let expected_pixels = prim.iter().any(|p| matches!(&p.primitive, egui::epaint::Primitive::Mesh(m)
                if m.texture_id == egui::TextureId::User(710) && m.vertices.iter().any(|v| v.color == expected)));
            assert!(expected_pixels, "odin={odin} scroll={scroll} target={target}");
        }
    }

    #[test]
    fn w28_ready_idle_odin_portrait_uses_single_pixel_keyline_without_touching_fallback() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let card_rect = Rect::from_min_size(pos2(900.0, 504.0), vec2(216.0, 324.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let card = &mut model.carousel[1];
        card.app_id = 982_801;
        let low = Color32::from_rgba_unmultiplied(6, 10, 14, 46);
        let old = Color32::from_rgba_unmultiplied(6, 10, 14, 115);
        for (phase, mode, focused, glow, wash, dpi, expected) in [
            (1, HomeCapsuleArt::OdinPortrait, false, 0.0, 0.0, 1.0, true),
            (1, HomeCapsuleArt::OdinPortrait, false, 0.0, 0.0, 2.0, true),
            (1, HomeCapsuleArt::OdinPortrait, true, 0.0, 0.0, 1.0, false),
            (1, HomeCapsuleArt::OdinPortrait, false, 0.35, 0.0, 1.0, false),
            (1, HomeCapsuleArt::OdinPortrait, false, 0.0, 0.2, 1.0, false),
            (0, HomeCapsuleArt::OdinPortrait, false, 0.0, 0.0, 1.0, false),
            (2, HomeCapsuleArt::OdinPortrait, false, 0.0, 0.0, 1.0, false),
            (1, HomeCapsuleArt::Portrait, false, 0.0, 0.0, 1.0, false),
        ] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(dpi);
            let loader = Arc::new(W24PortraitLoader::new(card.app_id, phase));
            ctx.add_texture_loader(loader.clone());
            let hit = Hit { focused, activated: false, glow, response: None };
            let mut shown = card_rect;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| shown = paint_carousel_game_capsule(
                    ui, card_rect, card, mode, &hit,
                    SpCapsuleStyle { glow_alpha: wash, ..Default::default() }, 1.5,
                ),
            );
            out.textures_delta.clear();
            let ppp = out.pixels_per_point;
            assert!((ppp - dpi).abs() < 0.01, "expected physical DPI {dpi}, got {ppp}");
            let shapes = flatten_clipped_shapes(&out.shapes);
            let keylines: Vec<_> = shapes.iter().filter_map(|s| match s {
                Shape::Rect(r) if r.rect == shown && [low, old].contains(&r.stroke.color) => {
                    Some(r.stroke)
                }
                _ => None,
            }).collect();
            assert_eq!(keylines.len(), 1, "one existing edge, no duplicate drawing");
            assert_eq!(keylines[0].color, if expected { low } else { old });
            assert!((keylines[0].width - if expected { (1.0 / ppp).min(1.5) } else { 1.5 }).abs() < 0.01);
            let calls = loader.calls.lock().unwrap();
            assert_eq!(calls.iter().filter(|u| u.starts_with(&loader.portrait)).count(), 1);
            assert!(!calls.iter().any(|u| u.starts_with(&loader.header)));
        }
    }

    #[test]
    fn w28_real_home_paints_quiet_edge_only_for_ready_idle_odin_portrait() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        model.carousel[1].app_id = 982_802;
        let low = Color32::from_rgba_unmultiplied(6, 10, 14, 46);
        for (odin, scroll, expect_edge) in [(true, 0.0, true), (true, 48.0, false), (false, 0.0, false)] {
            let ctx = egui::Context::default();
            ctx.add_texture_loader(Arc::new(W24PortraitLoader::new(model.carousel[1].app_id, 1)));
            let mut bp = BigPicture::default();
            let mut action = None;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(screen);
                    bp.focus.current = Some(model.carousel[0].focus_id);
                    bp.focus.begin(ui, None, true);
                    (_, action) = draw_inner(&mut bp, ui, HomeDrawInput {
                        view, top: view.top() - scroll, scale: 1.5, now: 1.0,
                        lb: false, rb: false, start: false, glyph_family: GlyphFamily::Xbox,
                        reduced_motion: true, odin_recents: odin,
                    }, &model);
                },
            );
            out.textures_delta.clear();
            assert_eq!(action, Some(HomeAction::OpenGame(model.carousel[0].app_id)));
            let shapes = flatten_clipped_shapes(&out.shapes);
            let quiet: Vec<_> = shapes.iter().filter_map(|s| match s {
                Shape::Rect(r) if r.stroke.color == low => Some(r.rect),
                _ => None,
            }).collect();
            assert_eq!(quiet.len(), usize::from(expect_edge), "odin={odin} scroll={scroll}");
            if let Some(rect) = quiet.first() {
                let layout = compute_home_carousel_layout_with_gap(
                    view, view.top(), model.carousel.len(), 0.0, 1.5, SpMetrics::CAROUSEL_CARD_GAP,
                );
                assert_eq!(*rect, layout.cards[1].rect);
                assert_eq!(bp.focus.focused().unwrap().0, layout.cards[0].rect);
            }
        }
    }

    #[test]
    fn w27_focused_odin_portrait_caption_follows_visible_art_and_only_marks_real_play() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let band = Rect::from_min_max(pos2(39.0, 838.0), pos2(1881.0, 922.0));
        let card_rect = Rect::from_min_size(pos2(1000.0, 505.0), vec2(216.0, 324.0));
        let painted = Rect::from_min_size(pos2(993.0, 497.0), vec2(230.0, 340.0));
        let art_title = "Portrait caption";
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let card = &mut model.carousel[1];
        card.title = art_title.into();
        card.status_label = "Actual play status".into();
        card.friends_playing = 0;
        for (running, installed, soundtrack, crop, ref_style, expected_icon, triangle) in [
            (false, true, false, false, true, icons::PLAY, true),
            (true, false, false, false, true, icons::PLAY, true),
            (false, false, false, false, true, icons::DOWNLOAD, false),
            (false, true, true, false, true, icons::SPEAKER_HIGH, false),
            (false, true, false, true, true, icons::PLAY, false),
            (false, true, false, false, false, icons::PLAY, false),
        ] {
            card.running = running;
            card.installed = installed;
            card.soundtrack = soundtrack;
            let shown = if crop { painted.translate(vec2(804.0, 0.0)) } else { painted };
            let actual = if crop { card_rect.translate(vec2(804.0, 0.0)) } else { card_rect };
            let style = if ref_style { HomeCaptionStyle::OdinPortrait(shown) } else { HomeCaptionStyle::Odin };
            let ctx = egui::Context::default();
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| paint_focused_carousel_label(ui.painter(), band, actual, card, 1.0, 1.5, style),
            );
            out.textures_delta.clear();
            let shapes = flatten_clipped_shapes(&out.shapes);
            let title = shapes.iter().find_map(|s| match s {
                Shape::Text(t) if t.galley.job.text == art_title => Some(t),
                _ => None,
            }).unwrap();
            if ref_style && !crop {
                assert!((title.pos.x - (painted.left() + 4.5)).abs() < 0.6, "{title:?}");
            } else if !crop {
                assert!((title.pos.x - card_rect.left()).abs() < 0.6);
            } else {
                assert!((title.pos.x - (band.right() - 360.0)).abs() < 0.6);
            }
            assert!(shapes.iter().any(|s| matches!(s, Shape::Text(t) if
                t.galley.job.text == card.status_label)));
            let paths: Vec<_> = shapes.iter().filter_map(|s| match s {
                Shape::Path(p) if p.fill == SpPalette::PLAY_GREEN && p.points.len() == 3 => Some(p),
                _ => None,
            }).collect();
            assert_eq!(paths.len(), usize::from(triangle));
            if let Some(path) = paths.first() {
                let center_y = band.top() + (30.0 + 9.5) * 1.5;
                assert_eq!(path.points[0].y, center_y - 7.5);
                assert_eq!(path.points[1].y, center_y);
                assert_eq!(path.points[2].y, center_y + 7.5);
                assert!(path.points.iter().all(|p| band.contains(*p)));
            }
            let existing = shapes.iter().any(|s| matches!(s, Shape::Text(t) if
                t.galley.job.text == expected_icon));
            assert_eq!(existing, !triangle);
        }
    }

    #[test]
    fn w27_real_home_uses_portrait_status_only_on_resting_odin_and_keeps_a_launch_target() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let card = &mut model.carousel[1];
        card.installed = true;
        card.running = false;
        card.soundtrack = false;
        let target = card.focus_id;
        let app = card.app_id;
        for (odin, scroll, expected) in [(true, 0.0, true), (true, 36.0, false), (false, 0.0, false)] {
            let mut bp = BigPicture::default();
            let ctx = egui::Context::default();
            let mut action = None;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(screen);
                    bp.focus.current = Some(target);
                    bp.focus.begin(ui, None, true);
                    (_, action) = draw_inner(&mut bp, ui, HomeDrawInput {
                        view, top: view.top() - scroll, scale: 1.5, now: 1.0,
                        lb: false, rb: false, start: false, glyph_family: GlyphFamily::Xbox,
                        reduced_motion: true, odin_recents: odin,
                    }, &model);
                },
            );
            out.textures_delta.clear();
            assert_eq!(action, Some(HomeAction::OpenGame(app)));
            let shapes = flatten_clipped_shapes(&out.shapes);
            let count = shapes.iter().filter(|s| matches!(s, Shape::Path(p) if
                p.fill == SpPalette::PLAY_GREEN && p.points.len() == 3)).count();
            assert_eq!(count, usize::from(expected), "odin={odin} scroll={scroll}");
            let layout = if odin {
                compute_home_carousel_layout_with_gap(
                    view, view.top() - scroll, model.carousel.len(), 0.0, 1.5, SpMetrics::CAROUSEL_CARD_GAP,
                )
            } else {
                compute_home_carousel_layout(view, view.top() - scroll, model.carousel.len(), 0.0, 1.5)
            };
            assert_eq!(bp.focus.focused().unwrap().0, layout.cards[1].rect);
        }
    }

    #[test]
    fn w26_recent_long_cjk_title_elides_in_its_visible_gutter() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let band = Rect::from_min_max(pos2(12.0, 220.0), pos2(450.0, 280.0));
        let card = Rect::from_min_max(pos2(300.0, 20.0), pos2(432.0, 220.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let card_data = &mut model.carousel[0];
        card_data.title = "长标题游戏".repeat(80);
        for style in [HomeCaptionStyle::OdinPortrait(card), HomeCaptionStyle::Legacy] {
            let out = ctx.run_ui(egui::RawInput {screen_rect:Some(Rect::from_min_size(Pos2::ZERO,vec2(480.0,320.0))),..Default::default()}, |ui| {
                paint_focused_carousel_label(ui.painter(),band,card,card_data,1.0,1.0,style);
            });
            let (t, clip) = out.shapes.iter().find_map(|c| match &c.shape {
                Shape::Text(t) if t.galley.job.text == card_data.title => Some((t,c.clip_rect)),
                _ => None,
            }).expect("active title");
            assert!(t.galley.elided && band.contains_rect(clip));
            assert!(t.pos.x >= clip.left() && t.pos.x + t.galley.size().x <= clip.right() + 1.0);
        }
    }

    #[test]
    fn w23_featured_caption_follows_the_painted_edge_and_fits_a_title_beyond_the_art() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let band = Rect::from_min_max(pos2(46.0, 828.0), pos2(1874.0, 906.0));
        let card = Rect::from_min_max(pos2(46.0, 504.0), pos2(740.0, 828.0));
        let shown = Rect::from_min_max(pos2(37.0, 500.0), pos2(749.0, 833.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let c = &mut model.carousel[0];
        c.status_label = "Actual play activity".into();
        let mut input_width = 0.0;
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                let p = ui.painter();
                let font = w::font_bold(SpTypography::MENU_ITEM * 1.5);
                let (sample, width) = (20..90).find_map(|n| {
                    let title = "W".repeat(n);
                    let width = p.layout_no_wrap(title.clone(), font.clone(), Color32::WHITE).size().x;
                    (width > card.width() + 12.0 && width < shown.width() + 38.0)
                        .then_some((title, width))
                }).expect("one-line title between the old and the observed width");
                c.title = sample;
                input_width = width;
                paint_focused_carousel_label(
                    p, band, card, c, 1.0, 1.5, HomeCaptionStyle::OdinFeatured(shown),
                );
            },
        );
        out.textures_delta.clear();
        let (title, clip) = out.shapes.iter().find_map(|clipped| match &clipped.shape {
            Shape::Text(t) if t.galley.job.text == c.title => Some((t, clipped.clip_rect)),
            _ => None,
        }).expect("title");
        assert!(!title.galley.elided, "measured title of {input_width}px was elided under the wider caption");
        assert!((title.pos.x - 41.5).abs() < 0.51);
        assert!(title.pos.x + title.galley.size().x > shown.right());
        assert!(title.pos.y >= band.top());
        assert_eq!(clip.top(), band.top());
        assert_eq!(clip.bottom(), band.bottom());
        assert!(clip.left() < band.left() && screen.contains_rect(clip));
    }

    #[test]
    fn w23_featured_caption_marks_only_real_play_actions_and_respects_horizontal_clip() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let band = Rect::from_min_max(pos2(46.0, 828.0), pos2(1874.0, 906.0));
        let card = Rect::from_min_max(pos2(46.0, 504.0), pos2(740.0, 828.0));
        let shown = Rect::from_min_max(pos2(37.0, 500.0), pos2(749.0, 833.0));
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let c = &mut model.carousel[0];
        c.title = "Evidence title".into();
        c.status_label = "Evidence status".into();
        c.running = false;
        c.friends_playing = 0;
        for (installed, soundtrack, requested, scissor, expected, text_glyph) in [
            (true,false,HomeCaptionStyle::OdinFeatured(shown),screen,true,None),
            (false,false,HomeCaptionStyle::OdinFeatured(shown),screen,false,Some(icons::DOWNLOAD)),
            (true,true,HomeCaptionStyle::OdinFeatured(shown),screen,false,Some(icons::SPEAKER_HIGH)),
            (true,false,HomeCaptionStyle::Odin,screen,false,Some(icons::PLAY)),
            (true,false,HomeCaptionStyle::OdinFeatured(shown),
                Rect::from_min_max(pos2(40.0, 0.0), screen.max),false,Some(icons::PLAY)),
        ] {
            c.installed = installed;
            c.soundtrack = soundtrack;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| paint_focused_carousel_label(
                    &ui.painter().with_clip_rect(scissor), band, card, c, 1.0, 1.5, requested,
                ),
            );
            out.textures_delta.clear();
            let icon = out.shapes.iter().find_map(|clipped| match &clipped.shape {
                Shape::Path(path) if path.closed && path.points.len() == 3
                    && path.fill == SpPalette::PLAY_GREEN => Some((path, clipped.clip_rect)),
                _ => None,
            });
            assert_eq!(icon.is_some(), expected);
            let title = out.shapes.iter().find_map(|clipped| match &clipped.shape {
                Shape::Text(t) if t.galley.job.text == c.title => Some(t),
                _ => None,
            }).unwrap();
            if let Some((path, clip)) = icon {
                assert!(path.points.iter().all(|p| p.y > title.pos.y && clip.contains(*p)));
                assert!((path.points[1].y - 895.5).abs() < 0.01);
            }
            if let Some(glyph) = text_glyph {
                assert!(out.shapes.iter().any(|item| matches!(&item.shape,
                    Shape::Text(t) if t.galley.job.text == glyph && t.pos.y > title.pos.y)));
            }
            assert!(out.shapes.iter().any(|item| matches!(&item.shape,
                Shape::Text(t) if t.galley.job.text == c.status_label && t.pos.y > title.pos.y)));
        }
    }

    #[test]
    fn w23_home_draw_selects_featured_caption_in_steady_view_without_moving_focus_or_action() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        for (odin,ready,scroll,expected) in [
            (true,true,0.0,true),(true,true,38.0,false),(true,false,0.0,false),(false,true,0.0,false),
        ] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let mut bp = BigPicture::default();
            let mut model = sample_home_model(HomeTab::WhatsNew);
            model.installed_ready = ready;
            model.carousel[0].title = "Stable title from the actual model".into();
            model.carousel[0].installed = true;
            let game = model.carousel[0].focus_id;
            let mut action = None;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(screen);
                    bp.focus.current = Some(game);
                    bp.focus.begin(ui, None, true);
                    (_,action)=draw_inner(&mut bp, ui, HomeDrawInput {
                        view, top: view.top()-scroll, scale:1.5, now:1.0,
                        lb:false,rb:false,start:false,glyph_family:GlyphFamily::Xbox,
                        reduced_motion:true,odin_recents:odin,
                    }, &model);
                },
            );
            out.textures_delta.clear();
            let layout = compute_home_carousel_layout(view, view.top()-scroll, model.carousel.len(), 0.0, 1.5);
            let clip=out.shapes.iter().find_map(|clipped| match &clipped.shape {
                Shape::Text(t) if t.galley.job.text == model.carousel[0].title
                    && t.pos.y >= layout.label_band_rect.top() => Some(clipped.clip_rect),
                _ => None,
            }).expect("caption below art, not the empty-cover fallback");
            // Wave 26 intersects the caption clip with [x, x + max_w], so the featured
            // caption starts left of label_band_rect.left() (~41.5px vs 46px) while
            // non-featured captions stay within label_band_rect.left().
            assert_eq!(clip.left() < layout.label_band_rect.left(), expected);
            let real = bp.focus.focused().expect("live selected card").0;
            assert_eq!(real,layout.cards[0].rect);
            assert_eq!(action,Some(HomeAction::OpenGame(model.carousel[0].app_id)));
        }
    }

    #[test]
    fn w16_odin_metadata_has_a_clean_title_and_keeps_the_actual_status_on_line_two() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let band = Rect::from_min_max(pos2(46.0, 828.0), pos2(1874.0, 906.0));
        let card_rect = Rect::from_min_max(pos2(46.0, 504.0), pos2(740.0, 828.0));
        for (installed, running, soundtrack, icon) in [
            (true, false, false, icons::PLAY),
            (false, false, false, icons::DOWNLOAD),
            (true, false, true, icons::SPEAKER_HIGH),
            (true, true, false, icons::PLAY),
        ] {
            let card = HomeCarouselCard {
                app_id: 1, focus_id: Id::unique("w16-fixture-app"), title: "Fixture game".into(),
                status_label: "Actual status".into(), installed, running, soundtrack,
                options_available: true, friends_playing: 0,
            };
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| paint_focused_carousel_label(
                    ui.painter(), band, card_rect, &card, 1.0, 1.5, HomeCaptionStyle::Odin,
                ),
            );
            out.textures_delta.clear();
            let texts: Vec<_> = out.shapes.iter().filter_map(|x|
                if let Shape::Text(t) = &x.shape { Some((t, x.clip_rect)) } else { None }).collect();
            let pick = |s| texts.iter().find(|(t, _)| t.galley.job.text == s).expect("text");
            let (title, clip) = pick("Fixture game");
            let (status, _) = pick("Actual status");
            let (lead, _) = pick(icon);
            assert!((title.pos.x - band.left()).abs() < 0.01);
            assert!(lead.pos.y > title.pos.y && status.pos.y > title.pos.y);
            assert!(lead.pos.x < status.pos.x);
            assert_eq!(clip.intersect(band), *clip);
        }
    }

    #[test]
    fn w16_odin_featured_focus_is_visible_inside_the_art_and_does_not_expand_the_clip() {
        let ctx = egui::Context::default();
        let clip = Rect::from_min_max(pos2(45.0, 480.0), pos2(600.0, 950.0));
        let art = Rect::from_min_max(pos2(37.0, 500.0), pos2(747.0, 832.0));
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 980.0));
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(view), ..Default::default() },
            |ui| {
                let before = ui.painter().with_clip_rect(clip);
                assert!(paint_odin_featured_focus(&before, art, 1.5));
                assert!(!paint_odin_featured_focus(&before, art.translate(vec2(0.0, 1000.0)), 1.5));
            },
        );
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|clipped| match &clipped.shape {
            Shape::Rect(stroke) => stroke.rect == art && stroke.stroke.width >= 1.0
                && stroke.stroke.color.a() == 190 && clipped.clip_rect == clip.intersect(art),
            _ => false,
        }));
    }

    #[test]
    fn w16_odin_home_draw_keeps_confirm_target_and_paints_the_observed_first_screen() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1920.0, 1020.0));
        let model = sample_home_model(HomeTab::WhatsNew);
        assert!(model.installed_ready);
        let card = &model.carousel[0];
        let expected = compute_home_carousel_layout(view, view.top(), model.carousel.len(), 0.0, 1.5);
        let mut action = None;
        let mut output = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| {
                ui.set_clip_rect(view);
                bp.focus.current = Some(card.focus_id);
                bp.focus.begin(ui, None, true);
                (_, action) = draw_inner(&mut bp, ui, HomeDrawInput {
                    view, top: view.top(), scale: 1.5, now: 1.0, lb: false, rb: false,
                    start: false, glyph_family: GlyphFamily::Xbox, reduced_motion: true,
                    odin_recents: true,
                }, &model);
            },
        );
        output.textures_delta.clear();
        assert_eq!(action, Some(HomeAction::OpenGame(card.app_id)));
        assert_eq!(ctx.read_response(card.focus_id).expect("live item").rect, expected.cards[0].rect);
        let shapes = flatten_clipped_shapes(&output.shapes);
        assert!(!shapes.iter().any(|shape| matches!(shape, Shape::Text(text)
            if text.galley.job.text == t!("Recent Games|home"))));
        assert!(shapes.iter().any(|shape| matches!(shape, Shape::Text(text)
            if text.galley.job.text == card.title && text.pos.y >= expected.label_band_rect.top()
               && (text.pos.x - expected.cards[0].rect.left()).abs() <= 15.0)));
    }

    #[test]
    fn w197_news_bands_win_and_sticky_strip_only_clips_the_feed() {
        let view = Rect::from_min_max(pos2(20.0, 76.0), pos2(1940.0, 1004.0));
        let g = gap16::NewsBands::fit(view.width(), 1.0).unwrap();
        let rail = NewsRail::layout(74.0, 1812.0, 1.5, Some(view), Some(g));
        assert_eq!((rail.left, rail.width, rail.card_w, rail.gap), (74.0, 1812.0, 570.0, 22.0));
        assert_eq!((rail.img_h, rail.meta_h, rail.date_h), (320.0, 58.0, 38.0));
        let flow = Rect::from_min_size(pos2(rail.left, 40.0), vec2(rail.width, g.tab_h));
        let (pinned, body) = rail.sticky_strip(flow, view, view);
        assert_eq!((pinned.top(), pinned.height(), body.top(), body.bottom()), (76.0, 90.0, 166.0, 1004.0));
        let normal = flow.translate(vec2(0.0, 300.0));
        assert_eq!(rail.sticky_strip(normal, view, view), (normal, view));
        let unbanded = NewsRail::layout(100.0, 1400.0, 1.5, Some(view), None);
        assert_eq!((unbanded.left, unbanded.width, unbanded.img_h, unbanded.meta_h),
            (74.0, 1866.0, 320.0, 183.0));
        assert_eq!(unbanded.card_w + unbanded.gap, 592.5);
        let legacy = NewsRail::layout(100.0, 1400.0, 1.5, None, None);
        assert_eq!((legacy.left, legacy.width, legacy.img_h), (100.0, 1400.0, 270.0));
        assert_eq!(legacy.sticky_strip(flow, view, view), (flow, view));
    }

    #[test]
    fn w52t_news_pill_focus_and_active_fill_are_distinct_inside_stable_hit_cells() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let row = Rect::from_min_size(pos2(54.0, 76.0), vec2(1812.0, 90.0));
        let tabs = [
            SpTabItem { id: HomeTab::WhatsNew.id(), label: "News", count: None, unread_dot: true },
            SpTabItem { id: HomeTab::Friends.id(), label: "Friends", count: Some(12), unread_dot: false },
            SpTabItem { id: HomeTab::Recommended.id(), label: "Recommended", count: None, unread_dot: false },
        ];
        let ctx = egui::Context::default();
        let mut previous = None;
        for owned in [false, true] {
            let mut focus = Focus::default();
            let out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.current = owned.then_some(tabs[0].id);
                focus.begin(ui, None, false);
                assert_eq!(draw_odin_home_tab_row(ui, &mut focus, row, row, &tabs, 0,
                    GlyphFamily::Xbox, 1.5, HomeTabRowStyle::NewsPane), None);
            });
            let hits: [Rect; 3] = std::array::from_fn(|i| ctx.read_response(tabs[i].id).unwrap().rect);
            assert_eq!(*previous.get_or_insert(hits), hits);
            assert!((hits[1].left() - hits[0].right() - 2.84).abs() < 0.01);
            let fill = if owned { Color32::WHITE } else { Color32::from_white_alpha(38) };
            let shapes = flatten_clipped_shapes(&out.shapes);
            let pill = shapes.iter().find_map(|c| match c {
                Shape::Rect(r) if r.fill == fill && r.rect.center().distance(hits[0].center()) < 0.01 => Some(r),
                _ => None,
            }).expect("active pane pill");
            assert!((pill.rect.height() - 48.28).abs() < 0.01);
            assert!(hits[0].contains_rect(pill.rect) && hits[0].height() > pill.rect.height());
            assert!(shapes.iter().any(|s| matches!(s, Shape::Circle(c)
                if c.fill == Color32::from_rgb(26, 159, 255)
                    && (c.radius * 2.0 - 14.2).abs() < 0.01)));
            let news_label_ink = if owned { Color32::from_rgb(35, 38, 46) } else { Color32::WHITE };
            let idle_ink = Color32::from_rgb(220, 222, 223);
            for (label, ink) in [("News", news_label_ink), ("Friends", idle_ink), ("12", idle_ink)] {
                assert!(shapes.iter().any(|s| matches!(s, Shape::Text(t)
                    if t.galley.job.text == label && t.fallback_color == ink)), "{label}");
            }
            let badge = shapes.iter().find_map(|s| match s {
                Shape::Rect(r) if r.fill == Color32::from_rgb(35, 108, 57)
                    && (r.rect.height() - 31.24).abs() < 0.01 => Some(r.rect),
                _ => None,
            }).expect("idle friend badge");
            assert!(hits[1].contains_rect(badge));
            assert_eq!(shapes.iter().filter(|s| matches!(s, Shape::Circle(c)
                if c.fill == idle_ink && badge.contains(c.center))).count(), 2);
            assert_eq!(shapes.iter().filter(|s| matches!(s, Shape::Path(p)
                if p.fill == idle_ink && p.points.iter().all(|&point| badge.contains(point))))
                .count(), 2);
        }
    }

    #[test]
    fn w197_news_preview_paints_only_the_visible_art_with_real_nonempty_text() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let clip = Rect::from_min_max(pos2(0.0, 166.0), pos2(1920.0, 1004.0));
        let art = Rect::from_min_size(pos2(54.0, 135.0), vec2(570.0, 320.0));
        for (focus, odin, summary, offset, expected) in [
            (true, true, "Real entry", 0.0, true), (false, true, "Real entry", 0.0, false),
            (true, false, "Real entry", 0.0, false), (true, true, " ", 0.0, false),
            (true, true, "Real entry", -450.0, false),
        ] {
            let target = art.translate(vec2(0.0, offset));
            let rail = NewsRail::layout(54.0, 1812.0, 1.5, odin.then_some(screen), None);
            let ctx = egui::Context::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                rail.paint_reader(ui.painter(), target, clip, summary, focus, 1.5);
            });
            out.textures_delta.clear();
            let visible = target.intersect(clip);
            let labels = out.shapes.iter().filter(|c| matches!(&c.shape, Shape::Text(t)
                if t.galley.job.text == "Real entry" && c.clip_rect == visible)).count();
            let washes = out.shapes.iter().filter(|c| matches!(&c.shape, Shape::Rect(r)
                if r.fill == Color32::from_black_alpha(190) && r.rect == target && c.clip_rect == visible)).count();
            assert_eq!((labels, washes), (usize::from(expected), usize::from(expected)));
        }
    }

    #[test]
    fn w197_news_continuation_preserves_band_focus_and_routes_the_live_app() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        for (key, wide, owned) in [(NEWS_UPDATES, false, true), (NEWS_POPULAR, true, false),
            (NEWS_POPULAR, true, true)] {
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            let mut model = sample_home_model(HomeTab::WhatsNew);
            let card = HomeRecommendedCard { app_id: 42, title: "Library title".into(),
                subtitle: "Local metadata".into(), owned_play_next: owned };
            let id = Id::unique((key, card.app_id));
            assert!(!model.news_feed_focus(id));
            let items = if wide { &mut model.popular } else { &mut model.updates };
            items.push(card);
            assert!(model.news_feed_focus(id));
            let items = if wide { &model.popular } else { &model.updates };
            let rail = NewsRail::layout(54.0, 1812.0, 1.5, Some(view), gap16::NewsBands::fit(1920.0, 1.0));
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                bp.focus.current = Some(id);
                bp.focus.begin(ui, None, true);
                (_, result) = news_continuation(&mut bp, ui, rail, 100.0, view, key, "Section", items, wide, 1.5);
            });
            out.textures_delta.clear();
            assert_eq!(result, Some(if owned { HomeAction::OpenGame(42) } else { HomeAction::OpenStoreApp(42) }));
        }
    }

    #[test]
    fn w197_news_reader_uses_real_summary_preserves_date_band_and_post_id() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        for (focused, odin, banded, summary, expected) in [
            (true, true, true, "Live event summary", true), (true, true, false, "Live event summary", true),
            (false, true, true, "Live event summary", false), (true, false, false, "Live event summary", false),
            (true, true, true, " ", false),
        ] {
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            let mut model = sample_home_model(HomeTab::WhatsNew);
            model.news[0].summary = summary.into();
            model.news[0].post_index = 9;
            let post = &model.news[0];
            let id = Id::unique(("bp-news", post.app_id, post.post_index));
            let bands = banded.then(|| gap16::NewsBands::fit(1920.0, 1.0).unwrap());
            let rail = NewsRail::layout(54.0, 1812.0, 1.5, odin.then_some(view), bands);
            let mut action = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                bp.focus.current = focused.then_some(id);
                bp.focus.begin(ui, None, focused);
                (_, action) = draw_whats_new_panel(rail, &mut bp, ui, 100.0, view, &model, true, 1.5);
            });
            out.textures_delta.clear();
            assert_eq!(action, focused.then_some(HomeAction::OpenNews(post.app_id, 9)));
            let shapes = flatten_clipped_shapes(&out.shapes);
            assert_eq!(shapes.iter().any(|s| matches!(s, Shape::Text(t)
                if t.galley.job.text == "Live event summary")), expected);
            if banded {
                assert!(shapes.iter().any(|s| matches!(s, Shape::Text(t)
                    if t.galley.job.text == post.source_meta && (t.pos.y - 100.0).abs() < 1.0)));
            }
        }
    }

    #[test]
    fn w201_home_sticky_news_never_expands_an_existing_clip_or_moves_band_layout() {
        for unit in [1.0, 0.75, 0.5] {
            let view = Rect::from_min_size(pos2(32.0, 76.0), vec2(1920.0 * unit, 880.0 * unit));
            let g = gap16::NewsBands::fit(view.width(), unit).unwrap();
            let rail = NewsRail::layout(view.left() + g.side, g.width, 1.5 * unit, Some(view), Some(g));
            let parent = view.shrink2(vec2(60.0 * unit, 10.0 * unit));
            let flow = Rect::from_min_size(pos2(rail.left, view.top() - 200.0 * unit),
                vec2(rail.width, g.tab_h));
            let (tabs, feed) = rail.sticky_strip(flow, view, parent);
            assert_eq!(tabs, flow.translate(vec2(0.0, view.top() - flow.top())));
            assert_eq!(feed, Rect::from_min_max(pos2(parent.left(), tabs.bottom()), parent.max));
            assert_eq!((rail.card_w, rail.img_h, rail.date_h, rail.gap),
                (g.story_w, g.art_h, g.date_h, g.story_gap));
            // Scroll changes the flow coordinates, not the gap16 store anchor. The
            // two feed columns keep their gap1b roles without resizing this banner.
            let dy = 120.0 * unit;
            assert_eq!(gap16::anchor(flow.top(), flow.top() - 600.0 * unit, unit),
                gap16::anchor(flow.top() - dy, flow.top() - 600.0 * unit - dy, unit));
            let above = Rect::from_min_max(view.min, pos2(view.right(), tabs.bottom()));
            assert!(!rail.sticky_strip(flow, view, above).1.is_positive());
        }
    }

    #[test]
    fn w201_home_scrolled_feed_routes_live_rows_without_snapping_back_to_store() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 76.0), pos2(1920.0, 1004.0));
        let outer = Rect::from_min_max(pos2(20.0, 85.0), pos2(1800.0, 987.0));
        let input = HomeDrawInput {
            view, top: -1300.0, scale: 1.5, now: 0.0, lb: false, rb: false, start: false,
            glyph_family: GlyphFamily::Keyboard, reduced_motion: true, odin_recents: true,
        };
        let mut model = sample_home_model(HomeTab::WhatsNew);
        model.updates.push(HomeRecommendedCard { app_id: 42, title: "Updated".into(),
            subtitle: "Local update".into(), owned_play_next: true });
        model.popular.push(HomeRecommendedCard { app_id: 73, title: "Popular".into(),
            subtitle: String::new(), owned_play_next: false });
        for (id, action) in [
            (Id::unique((NEWS_UPDATES, 42_u32)), HomeAction::OpenGame(42)),
            (Id::unique((NEWS_POPULAR, 73_u32)), HomeAction::OpenStoreApp(73)),
        ] {
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_clip_rect(outer);
                let original = ui.clip_rect();
                bp.focus.current = Some(id);
                bp.focus.begin(ui, None, true);
                let (_, got) = draw_lower_tabs(&mut bp, ui, &input, &model, -500.0, 1400.0, None, Some(1.0));
                assert_eq!(ui.clip_rect(), original, "leaking the sticky body clip hides the page chrome");
                assert_eq!(got, Some(action));
                assert!(bp.focus.exists(news_store_id()));
                assert!(bp.focus.exists(id));
                assert!(bp.steam_home_navigation.news_anchor.is_some());
                assert_eq!(bp.steam_home_navigation.news_reveal(&bp.focus), None);
            });
            out.textures_delta.clear();
        }
        // Do not expose stale continuation cards when the user's What's New
        // preference is disabled, or when the model has no real news.
        for disabled in [false, true] {
            let mut filtered = model.clone();
            if disabled { filtered.show_whats_new = false; } else { filtered.news.clear(); }
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_clip_rect(outer);
                bp.focus.begin(ui, None, false);
                let (_, got) = draw_lower_tabs(&mut bp, ui, &input, &filtered, -500.0, 1400.0, None, Some(1.0));
                assert_eq!(got, None);
                assert!(!bp.focus.exists(news_store_id()));
                assert!(!bp.focus.exists(Id::unique((NEWS_UPDATES, 42_u32))));
                assert!(!bp.focus.exists(Id::unique((NEWS_POPULAR, 73_u32))));
            });
            out.textures_delta.clear();
        }
    }

    #[test]
    fn w196_gap16_real_egui_store_border_is_clipped_and_only_follows_focus() {
        let screen = Rect::from_min_size(Pos2::ZERO,vec2(1920.0,1080.0));
        let clip = Rect::from_min_max(pos2(0.0,76.0),pos2(1920.0,1004.0));
        let rect = Rect::from_min_size(pos2(54.0,201.0),vec2(1812.0,410.0));
        for (target,focused,expected) in [(rect,false,false),(rect,true,true),
            (rect.translate(vec2(0.0,1300.0)),true,false)] {
            let ctx = egui::Context::default();
            let mut out = ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()}, |ui| {
                assert_eq!(paint_news_entry_border(ui.painter(),target,clip,1.0,focused),expected);
            });
            out.textures_delta.clear();
            let rings = out.shapes.iter().filter(|c| matches!(&c.shape, egui::Shape::Rect(s)
                if s.stroke.width == 2.5 && s.stroke.color.a() == 190 && s.rect == target.expand(3.0)
                && c.clip_rect == clip));
            assert_eq!(rings.count(),usize::from(expected));
        }
    }

    #[test]
    fn w196_gap16_home_news_routes_real_items_and_never_invents_an_event() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0,76.0),pos2(1920.0,1004.0));
        let model = sample_home_model(HomeTab::WhatsNew);
        let first = &model.carousel[0];
        let post = &model.news[0];
        let post_id = Id::unique(("bp-news", post.app_id, post.post_index));
        for (id, expected, offset, anchor) in [
            (first.focus_id, HomeAction::OpenGame(first.app_id), 0.0, false),
            (HomeTab::WhatsNew.id(), HomeAction::SelectTab(HomeTab::WhatsNew), 820.0, true),
            (news_store_id(), HomeAction::OpenStore, 820.0, true),
            (post_id, HomeAction::OpenNews(post.app_id,post.post_index), 820.0, false),
        ] {
            let ctx=egui::Context::default();
            let mut bp=BigPicture::default();
            let mut action=None;
            let mut out=ctx.run_ui(egui::RawInput { screen_rect:Some(screen), ..Default::default() },|ui| {
                ui.set_clip_rect(view);
                bp.focus.current=Some(id);
                bp.focus.begin(ui,None,true);
                (_,action)=draw_inner_with_art(&mut bp,ui,HomeDrawInput {
                    view, top:view.top()-offset, scale:1.5, now:1.0, lb:false, rb:false, start:false,
                    glyph_family:GlyphFamily::Keyboard, reduced_motion:true, odin_recents:true,
                },&model,false,Some(1.0),None);
            });
            out.textures_delta.clear();
            assert_eq!(action,Some(expected));
            assert_eq!(bp.steam_home_navigation.news_reveal(&bp.focus).is_some(),anchor);
            if id == first.focus_id {
                assert!(flatten_clipped_shapes(&out.shapes).iter().any(|s| matches!(s,
                    Shape::Text(t) if t.galley.job.text == t!("Recent Games|home"))));
            }
        }
        let mut empty=model.clone();
        empty.news.clear();
        let ctx=egui::Context::default();
        let mut bp=BigPicture::default();
        let mut out=ctx.run_ui(egui::RawInput { screen_rect:Some(screen), ..Default::default() },|ui| {
            bp.focus.begin(ui,None,false);
            draw_inner_with_art(&mut bp,ui,HomeDrawInput { view,top:view.top(),scale:1.5,now:0.0,
                lb:false,rb:false,start:false,glyph_family:GlyphFamily::Keyboard,reduced_motion:true,
                odin_recents:true },&empty,false,Some(1.0),None);
        });
        out.textures_delta.clear();
        assert!(!bp.focus.exists(news_store_id()));
        assert!(!bp.focus.exists(post_id));
    }

    #[test]
    fn w11_home_populated_first_screen_has_hero_clearance_and_keeps_tabs_above_footer() {
        for scale in [1.0, 1.5] {
            let width = 1280.0 * scale;
            let view = Rect::from_min_size(pos2(17.0, 9.0 + 40.0 * scale), vec2(width, 640.0 * scale));
            let layout = compute_home_carousel_layout(view, view.top(), 6, 0.0, scale);
            let strip = layout.strip_rect;
            let portrait = layout.cards[1].rect;
            assert!((strip.top() - (view.top() + 296.0 * scale)).abs() < 0.01, "{strip:?}");
            assert!((portrait.width() - 144.0 * scale).abs() < 0.01);
            assert!((portrait.height() - 216.0 * scale).abs() < 0.01);
            assert!((layout.cards[0].rect.left() - (view.left() + width * 0.024)).abs() < 0.01);
            assert!(layout.header_rect.bottom() < strip.top());
            let tabs = Rect::from_min_size(
                pos2(strip.left(), layout.label_band_rect.bottom() + 8.0 * scale),
                vec2(strip.width(), 44.0 * scale),
            );
            assert!(view.contains_rect(tabs));
            assert!(home_lower_panel_top(tabs.bottom(), scale, true) > view.bottom());
            let scrolled = compute_home_carousel_layout(view, view.top() - 140.0, 6, 0.0, scale);
            assert_eq!(scrolled.strip_rect, strip.translate(vec2(0.0, -140.0)));
            assert!(home_lower_panel_top(tabs.bottom() - 140.0, scale, true) < view.bottom());
            let empty = compute_home_carousel_layout(view, view.top(), 0, 0.0, scale);
            assert!(empty.cards.is_empty() && empty.strip_rect.top() < strip.top());
        }
    }

    #[test]
    fn cropped_no_cover_caption_elides_chinese_within_the_visible_band() {
        let mut model=sample_home_model(HomeTab::WhatsNew);
        model.carousel[0].title="银河探险队的超长游戏名称".repeat(16);
        let card=&model.carousel[0];
        let clip=Rect::from_min_max(pos2(80.,40.),pos2(264.,122.));
        let full=Rect::from_min_max(pos2(-140.,40.),pos2(570.,122.));
        let ctx=egui::Context::default();
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(clip),..Default::default()},|ui|{
            paint_focused_carousel_label(&ui.painter().with_clip_rect(clip),full,full,card,1.,1.,HomeCaptionStyle::Legacy);
        });
        out.textures_delta.clear();
        let shapes=flatten_clipped_shapes(&out.shapes);
        let text=shapes.iter().find_map(|s| match s {
            Shape::Text(t) if t.galley.job.text==card.title => Some(t), _=>None
        }).expect("the visible title was painted");
        assert!(text.galley.elided && text.galley.rows.len()==1);
        assert!(clip.contains_rect(Rect::from_min_size(text.pos,text.galley.size())));
    }

    #[test]
    fn narrow_translated_home_tabs_keep_one_visible_confirm_target() {
        let ctx=egui::Context::default();
        let row=Rect::from_min_size(pos2(20.,32.),vec2(165.,48.));
        let labels=["最近更新的超长中文标签","正在一起玩的好友","为你推荐的超长中文标签"];
        let tabs=HomeTab::ALL.map(|t|SpTabItem{id:t.id(),label:labels[t.index()],count:None,unread_dot:false});
        for idx in [0,1,2,1,0] {
            let mut f=Focus::default();
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(row.expand(20.)),..Default::default()},|ui|{
                f.current=Some(tabs[idx].id);f.begin(ui,None,true);
                assert_eq!(overflow_home_tabs(ui,&mut f,row,row,&tabs,0,1.5,0.,None),Some(Some(idx)));
                assert!(tabs.iter().all(|tab|f.exists(tab.id)));
            });
            out.textures_delta.clear();
            let boxes=flatten_clipped_shapes(&out.shapes).into_iter().filter_map(|s|match s{
                Shape::Rect(r) if r.fill==SpPalette::FOCUS_BG => Some(r.rect),_=>None,
            }).collect::<Vec<_>>();
            assert_eq!(boxes.len(),1);assert!(row.expand(0.01).contains_rect(boxes[0]));
        }
    }

    #[test]
    fn home_placeholder_names_do_not_change_focus_label_band_or_card_bounds() {
        let model = sample_home_model(HomeTab::WhatsNew);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));

        // Options target only genuine game cards, not soundtracks.
        assert_eq!(
            model.focused_options_target(Some(model.carousel[0].focus_id)),
            Some((model.carousel[0].focus_id, model.carousel[0].app_id))
        );
        assert_eq!(
            model.focused_options_target(Some(model.carousel[2].focus_id)),
            None,
            "soundtracks must not expose game Options"
        );

        // Verify both when card 0 (460:215 featured) is focused and when card 1 (2:3 portrait) is focused.
        for focused_idx in [0usize, 1usize] {
            let ctx = egui::Context::default();
            ctx.data_mut(|d| {
                d.insert_temp(
                    Id::unique("aurora_active_skin"),
                    crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
                );
            });
            paint::set_reduced_motion_ctx(&ctx, true);

            let mut bp = BigPicture::default();
            bp.focus.current = Some(model.carousel[focused_idx].focus_id);

            let expected_layout =
                compute_home_carousel_layout(view, view.top(), model.carousel.len(), 0.0, 1.0);

            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    bp.focus.begin(ui, None, false);
                    let _ = draw_inner(
                        &mut bp,
                        ui,
                        HomeDrawInput {
                            view,
                            top: view.top(),
                            scale: 1.0,
                            now: 1.0,
                            lb: false,
                            rb: false,
                            start: false,
                            glyph_family: GlyphFamily::SteamDeck,
                            reduced_motion: true,
                            odin_recents: false,
                        },
                        &model,
                    );
                },
            );
            out.textures_delta.clear();

            let shapes = flatten_clipped_shapes(&out.shapes);
            let game_rects: Vec<Rect> = expected_layout.cards[..model.carousel.len()]
                .iter()
                .map(|c| c.rect)
                .collect();

            let mut saw_focused_title_in_label_band = false;
            let mut named_placeholders = vec![0; model.carousel.len()];
            let focused_title = &model.carousel[focused_idx].title;

            for shape in &shapes {
                let Shape::Text(ts) = shape else {
                    continue;
                };
                let text = ts.galley.job.text.as_str();
                let text_rect = Rect::from_min_size(ts.pos, ts.galley.size());

                let mut inside_placeholder = false;
                for (card_i, &card_rect) in game_rects.iter().enumerate() {
                    if text_rect.intersect(card_rect).is_positive() {
                        assert!(card_rect.shrink(9.0).contains_rect(text_rect));
                        assert_eq!(text, model.carousel[card_i].title);
                        named_placeholders[card_i] += 1;
                        inside_placeholder = true;
                    }
                }
                if inside_placeholder {
                    continue;
                }

                // Still no unfocused title or status beneath a game card.
                for (card_i, card) in model.carousel.iter().enumerate() {
                    if card_i == focused_idx {
                        continue;
                    }
                    assert!(
                        !text.contains(&card.title),
                        "unfocused card {card_i} title {:?} must not be rendered (found {text:?})",
                        card.title
                    );
                    if !card.status_label.is_empty() {
                        assert!(
                            !text.contains(&card.status_label),
                            "unfocused card {card_i} status {:?} must not be rendered (found {text:?})",
                            card.status_label
                        );
                    }
                }

                // Focused card title appears strictly inside `label_band_rect` beneath `strip_rect`.
                if text == focused_title {
                    assert!(
                        text_rect.top() >= expected_layout.strip_rect.bottom() - 0.5
                            && text_rect.top() >= expected_layout.label_band_rect.top() - 0.5
                            && text_rect.bottom() <= expected_layout.label_band_rect.bottom() + 2.0,
                        "focused title {text:?} ({text_rect:?}) must sit strictly inside label_band_rect ({:?})",
                        expected_layout.label_band_rect
                    );
                    saw_focused_title_in_label_band = true;
                }
            }

            assert!(named_placeholders.iter().all(|&count| count == 1), "{named_placeholders:?}");
            assert_eq!(bp.bg_want, Some(model.carousel[focused_idx].app_id));
            assert!(
                saw_focused_title_in_label_band,
                "focused card {focused_idx} title {focused_title:?} must be revealed inside label_band_rect"
            );
        }
    }


    #[test]
    fn home_capsule_drawn_texture_replaces_only_the_placeholder_name() {
        use egui::load::{LoadError, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};
        use std::sync::{
            Arc,
            atomic::{AtomicU8, Ordering},
        };

        const MISSING: u8 = 0;
        const PENDING: u8 = 1;
        const READY: u8 = 2;

        // Confined to this context, intercepting every request; no network,
        // accounts, filesystem image decode or real Steam image cache.
        struct FixtureLoader {
            phase: AtomicU8,
            texture: SizedTexture,
        }
        impl TextureLoader for FixtureLoader {
            fn id(&self) -> &str {
                "aurora::home-placeholder-test"
            }
            fn load(
                &self,
                _ctx: &egui::Context,
                _uri: &str,
                _options: egui::TextureOptions,
                _hint: egui::load::SizeHint,
            ) -> TextureLoadResult {
                match self.phase.load(Ordering::Relaxed) {
                    READY => Ok(TexturePoll::Ready {
                        texture: self.texture,
                    }),
                    PENDING => Ok(TexturePoll::Pending { size: None }),
                    _ => Err(LoadError::Loading("HTTP 404 synthetic fixture".into())),
                }
            }
            fn forget(&self, _uri: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize {
                0
            }
        }

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(840.0, 420.0));
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, true);
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts
            .families
            .insert(w::font_semibold(16.0).family, proportional);
        ctx.set_fonts(fonts);
        let texture = ctx.load_texture(
            "home-test-solid-cover",
            egui::ColorImage::filled([8, 11], Color32::from_rgb(34, 86, 120)),
            egui::TextureOptions::LINEAR,
        );
        let loader = Arc::new(FixtureLoader {
            phase: AtomicU8::new(MISSING),
            texture: SizedTexture::from_handle(&texture),
        });
        ctx.add_texture_loader(loader.clone());

        let mut card = sample_home_model(HomeTab::WhatsNew).carousel.remove(0);
        card.app_id = 4_080_000_751; // Synthetic URL namespace on this fake loader.
        card.title = "Synthetic long game name that cannot fit in a narrow capsule".into();
        for (featured, width, height) in [(false, 64.0, 96.0), (true, 552.0, 258.0)] {
            let rect = Rect::from_min_size(pos2(80.0, 70.0), vec2(width, height));
            let header = art::header(card.app_id);
            let hero = art::hero(card.app_id);
            let capsule = art::capsule(card.app_id);
            let urls: &[&str] = if featured {
                &[&header, &hero, &capsule]
            } else {
                &[&capsule]
            };
            for focused in [false, true] {
                let hit = Hit {
                    focused,
                    glow: if focused { 1.0 } else { 0.0 },
                    activated: false,
                    response: None,
                };
                let frame = |phase, home_path| {
                    loader.phase.store(phase, Ordering::Relaxed);
                    let mut out = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(screen),
                            ..Default::default()
                        },
                        |ui| {
                            let shown = if home_path {
                                paint_carousel_game_capsule(
                                    ui,
                                    rect,
                                    &card,
                                    home_capsule_art(featured, HomeAmbientTone::Legacy),
                                    &hit,
                                    SpCapsuleStyle::default(),
                                    1.0,
                                )
                            } else {
                                primitives::sp_capsule_card(
                                    ui,
                                    rect,
                                    urls,
                                    &hit,
                                    SpCapsuleStyle::default(),
                                    1.0,
                                )
                            };
                            assert_eq!(shown, rect);
                        },
                    );
                    out.textures_delta.clear();
                    out
                };
                for phase in [MISSING, PENDING] {
                    let frame_out = frame(phase, true);
                    let labels: Vec<_> = frame_out
                        .shapes
                        .iter()
                        .filter_map(|s| match &s.shape {
                            Shape::Text(text) => Some((s.clip_rect, text)),
                            _ => None,
                        })
                        .collect();
                    assert_eq!(labels.len(), 1);
                    let (clip, text) = labels[0];
                    assert_eq!(text.galley.job.text, card.title);
                    assert_eq!(
                        text.galley.elided, !featured,
                        "only the very narrow test card should elide"
                    );
                    assert_eq!(text.galley.rows.len(), 1);
                    assert_eq!(text.fallback_color, SpPalette::HIGH_EMPHASIS);
                    let actual = Rect::from_min_size(text.pos, text.galley.size());
                    assert!(clip.expand(0.5).contains_rect(actual));
                    assert!(rect.shrink(9.0).contains_rect(actual));

                    // Every non-text shape is identical to existing drawing,
                    // including the placeholder gradient, the focus shadow,
                    // and normal dimensions.
                    let remaining: Vec<_> = frame_out
                        .shapes
                        .into_iter()
                        .filter(|s| !matches!(s.shape, Shape::Text(_)))
                        .collect();
                    assert_eq!(remaining, frame(phase, false).shapes);
                }

                // Same context and same game, now with an actual drawn cover.
                // A title cannot remain, and the exact clipped paint output
                // (including tint, crop geometry and texture) is unchanged.
                let ready = frame(READY, true);
                assert_eq!(ready.shapes, frame(READY, false).shapes);
                assert!(
                    ready
                        .shapes
                        .iter()
                        .all(|s| !matches!(s.shape, Shape::Text(_)))
                );
                let mesh = ctx.tessellate(ready.shapes, ready.pixels_per_point);
                assert!(mesh.iter().any(|p| matches!(&p.primitive,
                    egui::epaint::Primitive::Mesh(m) if m.texture_id == texture.id() && !m.indices.is_empty()
                )));
            }
        }
    }


    #[derive(Clone, Copy)]
    struct CarouselTestDisplay {
        width: f32,
        height: f32,
        native_ppp: f32,
        user_scale: f32,
    }

    impl CarouselTestDisplay {
        fn new(width: f32, height: f32, native_ppp: f32, user_scale: f32) -> Self {
            Self {
                width,
                height,
                native_ppp,
                user_scale,
            }
        }
    }

    fn drive_tail_across_display_change(
        count: usize,
        initial: CarouselTestDisplay,
        changed: CarouselTestDisplay,
        reduced_motion: bool,
    ) {
        let ctx = egui::Context::default();
        ctx.data_mut(|data| {
            data.insert_temp(
                Id::unique("aurora_active_skin"),
                crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
            );
        });
        paint::set_reduced_motion_ctx(&ctx, reduced_motion);
        let mut bp = BigPicture::default();
        let mut model = sample_home_model(HomeTab::WhatsNew);
        let mut game = model.carousel[0].clone();
        model.carousel = (0..count)
            .map(|i| {
                game.app_id = 4_082_111_000 + i as u32;
                game.focus_id = Id::unique(("home-carousel-display-fixture", game.app_id));
                game.title = format!("Fixture game {i}");
                game.clone()
            })
            .collect();
        model.news.clear();
        bp.focus.current = Some(model.carousel[0].focus_id);
        let mut now = 0.0;
        let mut frame = |bp: &mut BigPicture, display: CarouselTestDisplay, dir, press| {
            now += 1.0 / 60.0;
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(display.width, display.height));
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(now),
                ..Default::default()
            };
            raw.viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .native_pixels_per_point = Some(display.native_ppp);
            let mut action = None;
            let mut clip = screen;
            let mut out = ctx.run_ui(raw, |ui| {
                assert!((ui.ctx().pixels_per_point() - display.native_ppp).abs() < 0.001);
                let scale = super::super::super::picture_scale(
                    screen,
                    ui.ctx().pixels_per_point(),
                    ui.ctx().zoom_factor(),
                    Some(125.0),
                    display.user_scale,
                    false,
                );
                let header = super::super::chrome::header_height(screen, scale);
                clip = Rect::from_min_max(
                    pos2(screen.left(), screen.top() + header),
                    pos2(screen.right(), screen.bottom() - header),
                );
                ui.set_clip_rect(clip);
                bp.focus.begin(ui, dir, press);
                (_, action) = draw_inner(
                    bp,
                    ui,
                    HomeDrawInput {
                        view: clip,
                        top: clip.top(),
                        scale,
                        now,
                        lb: false,
                        rb: false,
                        start: false,
                        glyph_family: GlyphFamily::SteamDeck,
                        reduced_motion,
                        odin_recents: false,
                    },
                    &model,
                );
            });
            out.textures_delta.clear();
            (out.shapes, clip, action)
        };

        let assert_visible_tail = |bp: &BigPicture,
                                   shapes: &[egui::epaint::ClippedShape],
                                   clip: Rect,
                                   stage: &str| {
            assert_eq!(bp.focus.current, Some(go_to_library_id()), "{stage}");
            let (cap, _) = bp.focus.focused().expect("tail remains registered");
            let label = t!("View more in your Library");
            let (paint_clip, text) = shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    Shape::Text(text) if text.galley.job.text == label => {
                        Some((shape.clip_rect, text))
                    }
                    _ => None,
                })
                .unwrap_or_else(|| {
                    panic!("{stage}: selected tail must paint its label; cap={cap:?} clip={clip:?}")
                });
            let text_rect = Rect::from_min_size(text.pos, text.galley.size());
            assert!(
                paint_clip
                    .intersect(clip)
                    .expand(0.5)
                    .contains_rect(text_rect),
                "{stage}: selected tail label is visibly cut off; cap={cap:?} label={text_rect:?} clip={paint_clip:?}"
            );
            assert!(
                clip.expand(0.5).contains_rect(cap),
                "{stage}: focused card {cap:?} outside the visible viewport {clip:?}"
            );
            assert_eq!(text.fallback_color, SpPalette::HIGH_EMPHASIS, "{stage}");
        };

        let _ = frame(&mut bp, initial, None, false);
        let expected = model
            .carousel
            .iter()
            .skip(1)
            .map(|card| card.focus_id)
            .chain([go_to_library_id()]);
        for id in expected {
            let (_, _, action) = frame(
                &mut bp,
                initial,
                Some(super::super::super::focus::Dir::Right),
                false,
            );
            assert!(action.is_none());
            assert_eq!(
                bp.focus.current,
                Some(id),
                "must walk through real carousel focus ids"
            );
        }
        let settle_count = if reduced_motion { 2 } else { 65 };
        for _ in 0..settle_count {
            let _ = frame(&mut bp, initial, None, false);
        }
        let (shapes, clip, _) = frame(&mut bp, initial, None, false);
        assert_visible_tail(&bp, &shapes, clip, "before display change");
        for _ in 0..settle_count {
            let _ = frame(&mut bp, changed, None, false);
        }
        let (shapes, clip, action) = frame(&mut bp, changed, None, false);
        assert!(action.is_none());
        assert!(
            !bp.focus.moved,
            "must reveal a selected tail without a new D-pad move"
        );
        assert_visible_tail(
            &bp,
            &shapes,
            clip,
            "after display change with no controller input",
        );

        let (_, _, action) = frame(&mut bp, changed, None, true);
        assert_eq!(action, Some(HomeAction::OpenLibrary));
        let (_, _, action) = frame(
            &mut bp,
            changed,
            Some(super::super::super::focus::Dir::Left),
            false,
        );
        assert!(action.is_none());
        assert_eq!(
            bp.focus.current,
            Some(model.carousel.last().unwrap().focus_id)
        );
        let (_, _, action) = frame(&mut bp, changed, None, true);
        assert_eq!(
            action,
            Some(HomeAction::OpenGame(model.carousel.last().unwrap().app_id))
        );
    }

    #[test]
    fn home_tail_focus_survives_host_viewport_shrink() {
        drive_tail_across_display_change(
            5,
            CarouselTestDisplay::new(960.0, 540.0, 1.0, 1.0),
            CarouselTestDisplay::new(640.0, 540.0, 1.0, 1.0),
            true,
        );
    }

    #[test]
    fn home_tail_focus_survives_host_density_change() {
        // Same physical 1440x810 window, now on a 150% display; logical size shrinks.
        drive_tail_across_display_change(
            7,
            CarouselTestDisplay::new(1440.0, 810.0, 1.0, 1.0),
            CarouselTestDisplay::new(960.0, 540.0, 1.5, 1.0),
            false,
        );
    }

    #[test]
    fn home_tail_focus_survives_host_user_scale_change() {
        drive_tail_across_display_change(
            7,
            CarouselTestDisplay::new(1280.0, 800.0, 1.25, 1.0),
            CarouselTestDisplay::new(1280.0, 800.0, 1.25, 1.5),
            true,
        );
    }

    #[test]
    fn home_short_carousel_stays_visible_when_all_cards_still_fit() {
        drive_tail_across_display_change(
            1,
            CarouselTestDisplay::new(1280.0, 720.0, 1.0, 1.0),
            CarouselTestDisplay::new(640.0, 540.0, 1.0, 1.0),
            true,
        );
    }

    #[test]
    fn lower_panels_activate_with_or_without_recent_games() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        for empty in [true, false] {
            for tab in HomeTab::ALL {
                let ctx = egui::Context::default();
                let mut model = sample_home_model(tab);
                if empty {
                    model.carousel.clear();
                }
                let (id, expected) = match tab {
                    HomeTab::WhatsNew => {
                        let n = &model.news[0];
                        (Id::unique(("bp-news", n.app_id, n.post_index)), HomeAction::OpenNews(n.app_id, n.post_index))
                    }
                    HomeTab::Friends => {
                        let f = &model.friends[0];
                        (Id::unique(("bp-steam-home-friend", f.steam_id)), HomeAction::OpenGame(f.game_app_id.unwrap()))
                    }
                    HomeTab::Recommended => {
                        let r = &model.recommended[0];
                        (Id::unique(("bp-steam-home-rec", r.app_id, r.owned_play_next)), HomeAction::OpenGame(r.app_id))
                    }
                };
                let mut bp = BigPicture::default();
                let mut action = None;
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        bp.focus.current = Some(id);
                        bp.focus.begin(ui, None, true);
                        (_, action) = draw_inner(&mut bp, ui, HomeDrawInput {
                            view: screen, top: 40.0, scale: 1.0, now: 0.0,
                            lb: false, rb: false, start: false, glyph_family: GlyphFamily::SteamDeck, reduced_motion: true,
                            odin_recents: false,
                        }, &model);
                    },
                );
                out.textures_delta.clear();
                assert_eq!(action, Some(expected), "carousel empty={empty}, tab={tab:?}");
            }
        }
    }

    #[test]
    fn steam_home_painter_calibrates_carousel_and_shares_options_and_lower_focus() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        paint::set_reduced_motion_ctx(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::AuroraDefault);
        assert_eq!(bp.launcher_page_scale(1.8), 1.8, "Aurora's Home scale is unchanged");
        assert!(!bp.consume_steam_home_back());
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.switch_tab(super::super::super::Tab::Library, 1.0, true);
        assert_eq!(bp.launcher_page_scale(1.8), 1.8, "other Steam pages are unchanged");
        bp.switch_tab(super::super::super::Tab::Home, 2.0, true);
        let s = bp.launcher_page_scale(1.8);
        assert!((s - 1.5).abs() < 0.001);
        let top_h = super::super::chrome::header_height(screen, s);
        let footer_h = super::super::chrome::footer_height(screen, s);
        assert!((footer_h - 60.0).abs() < 0.01);
        let view = Rect::from_min_max(pos2(0.0, top_h), pos2(screen.right(), screen.bottom() - footer_h));
        let model = sample_home_model(HomeTab::WhatsNew);
        let game = &model.carousel[1];
        let soundtrack = &model.carousel[2];
        let news = &model.news[0];
        let lower_card = Id::unique(("bp-news", news.app_id, news.post_index));
        let lower_tab = HomeTab::WhatsNew.id();

        for (id, confirm, want_action, want_footer) in [
            (game.focus_id, false, Some(HomeAction::OpenOptions(game.app_id)), HomeFooter::Carousel { options: true }),
            (game.focus_id, true, Some(HomeAction::OpenGame(game.app_id)), HomeFooter::Carousel { options: true }),
            (soundtrack.focus_id, false, None, HomeFooter::Carousel { options: false }),
            (go_to_library_id(), false, None, HomeFooter::Carousel { options: false }),
            (lower_tab, false, None, HomeFooter::LowerTabs),
            (lower_card, false, None, HomeFooter::LowerTabs),
        ] {
            let mut action = None;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    ui.set_clip_rect(view);
                    bp.focus.current = Some(id);
                    bp.focus.begin(ui, None, confirm);
                    (_, action) = draw_inner(
                        &mut bp, ui,
                        HomeDrawInput {
                            view, top: view.top(), scale: s, now: 3.0,
                            lb: false, rb: false, start: true,
                            glyph_family: GlyphFamily::SteamDeck, reduced_motion: true,
                            odin_recents: false,
                        },
                        &model,
                    );
                },
            );
            out.textures_delta.clear();
            assert_eq!(action, want_action, "focus {id:?}");
            assert_eq!(bp.steam_home_navigation.footer(&bp.focus), want_footer);
            let painted = flatten_clipped_shapes(&out.shapes);
            assert!(painted.iter().any(|shape| matches!(shape, Shape::Text(text)
                if text.galley.job.text == t!("Recent Games|home"))));
            assert!(!painted.iter().any(|shape| matches!(shape, Shape::Text(text)
                if text.galley.job.text == t!("Recently played"))));
            let portrait = ctx.read_response(game.focus_id).expect("portrait item").rect;
            let following = ctx.read_response(soundtrack.focus_id).expect("next portrait item").rect;
            assert!((portrait.width() - 216.0).abs() < 0.01);
            assert!((portrait.height() - 324.0).abs() < 0.01);
            assert!((portrait.top() - 504.0).abs() < 0.01);
            assert!((following.left() - portrait.right() - 18.0).abs() < 0.01);
        }

        bp.scroller("page").pos = 160.0;
        bp.scroller("page").target = 160.0;
        bp.scroller("steam-home-carousel").pos = 200.0;
        bp.scroller("steam-home-carousel").target = 200.0;
        assert!(bp.consume_steam_home_back());
        assert_eq!(bp.scroller("page").pos, 0.0);
        assert_eq!(bp.scroller("page").target, 0.0);
        assert_eq!(bp.scroller("steam-home-carousel").pos, 0.0);
        assert_eq!(bp.scroller("steam-home-carousel").target, 0.0);
        assert_eq!(bp.focus.current, Some(model.carousel[0].focus_id));
        assert!(bp.menu.is_none(), "Back from Home must not open the Guide menu");
    }

    #[test]
    fn lb_rb_cycles_lower_three_tabs_in_official_order() {
        assert_eq!(
            HomeTab::ALL,
            [HomeTab::WhatsNew, HomeTab::Friends, HomeTab::Recommended]
        );
        assert_eq!(HomeTab::WhatsNew.step(1), HomeTab::Friends);
        assert_eq!(HomeTab::Friends.step(1), HomeTab::Recommended);
        assert_eq!(HomeTab::Recommended.step(1), HomeTab::WhatsNew);
        assert_eq!(HomeTab::WhatsNew.step(-1), HomeTab::Recommended);
        assert_eq!(HomeTab::Recommended.step(-1), HomeTab::Friends);
        assert_eq!(HomeTab::Friends.step(-1), HomeTab::WhatsNew);

        for tab in HomeTab::ALL {
            assert_eq!(HomeTab::from_index(tab.index()), tab);
            assert!(!tab.label().is_empty());
        }
        assert_ne!(HomeTab::WhatsNew.id(), HomeTab::Friends.id());
        assert_ne!(HomeTab::Friends.id(), HomeTab::Recommended.id());
        assert_ne!(HomeTab::WhatsNew.id(), HomeTab::Recommended.id());

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let ctx = egui::Context::default();

        // RB steps WhatsNew -> Friends.
        let model = sample_home_model(HomeTab::WhatsNew);
        let mut bp = BigPicture::default();
        let mut rb_action = None;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                bp.focus.begin(ui, None, false);
                let (_, act) = draw_inner(
                    &mut bp,
                    ui,
                    HomeDrawInput {
                        view,
                        top: view.top(),
                        scale: 1.0,
                        now: 1.0,
                        lb: false,
                        rb: true,
                        start: false,
                        glyph_family: GlyphFamily::SteamDeck,
                        reduced_motion: true,
                        odin_recents: false,
                    },
                    &model,
                );
                rb_action = act;
            },
        );
        out.textures_delta.clear();
        assert_eq!(rb_action, Some(HomeAction::SelectTab(HomeTab::Friends)));

        // LB steps WhatsNew -> Recommended (cyclic wrap).
        let mut lb_action = None;
        let mut out2 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                bp.focus.begin(ui, None, false);
                let (_, act) = draw_inner(
                    &mut bp,
                    ui,
                    HomeDrawInput {
                        view,
                        top: view.top(),
                        scale: 1.0,
                        now: 2.0,
                        lb: true,
                        rb: false,
                        start: false,
                        glyph_family: GlyphFamily::SteamDeck,
                        reduced_motion: true,
                        odin_recents: false,
                    },
                    &model,
                );
                lb_action = act;
            },
        );
        out2.textures_delta.clear();
        assert_eq!(lb_action, Some(HomeAction::SelectTab(HomeTab::Recommended)));
    }

    #[test]
    fn header_bg_opacity_is_zero_at_top_and_fades_on_scroll() {
        assert_eq!(home_header_bg_opacity(0.0, 1.0), 0.0);
        assert_eq!(home_header_bg_opacity(-40.0, 1.0), 0.0);

        let samples = [0.0_f32, 35.0, 70.0, 105.0, 140.0, 280.0];
        let mut prev = -1.0_f32;
        for scroll in samples {
            let op = home_header_bg_opacity(scroll, 1.0);
            assert!(op.is_finite());
            assert!(op >= prev, "opacity must be monotonically non-decreasing");
            assert!((0.0..=DEFAULT_HEADER_BG_OPACITY).contains(&op));
            prev = op;
        }
        assert!((home_header_bg_opacity(70.0, 1.0) - DEFAULT_HEADER_BG_OPACITY * 0.5).abs() < 1e-4);
        assert!((home_header_bg_opacity(140.0, 1.0) - DEFAULT_HEADER_BG_OPACITY).abs() < 1e-5);
        assert!((home_header_bg_opacity(400.0, 1.0) - DEFAULT_HEADER_BG_OPACITY).abs() < 1e-5);

        // Scale-aware fade threshold (`140px * 1.5 = 210px`).
        assert!(home_header_bg_opacity(140.0, 1.5) < DEFAULT_HEADER_BG_OPACITY);
        assert!((home_header_bg_opacity(210.0, 1.5) - DEFAULT_HEADER_BG_OPACITY).abs() < 1e-5);

        // Non-finite guards.
        assert_eq!(home_header_bg_opacity(f32::NAN, 1.0), 0.0);
        assert_eq!(home_header_bg_opacity(f32::NEG_INFINITY, 1.0), 0.0);
        assert_eq!(home_header_bg_opacity(f32::INFINITY, 1.0), DEFAULT_HEADER_BG_OPACITY);
        assert!((home_header_bg_opacity(140.0, f32::NAN) - DEFAULT_HEADER_BG_OPACITY).abs() < 1e-5);
    }


    fn assert_visible_lower_panel_clicks(empty_recents: bool) {
        use egui::{Event, Modifiers, PointerButton};

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));

        for tab in HomeTab::ALL {
            let ctx = egui::Context::default();
            let mut model = sample_home_model(tab);
            if empty_recents {
                model.carousel.clear();
            }
            let (card, expected) = match tab {
                HomeTab::WhatsNew => {
                    let news = &model.news[0];
                    (
                        Id::unique(("bp-news", news.app_id, news.post_index)),
                        HomeAction::OpenNews(news.app_id, news.post_index),
                    )
                }
                HomeTab::Friends => {
                    // Exercise opening the friend, not the owned-game shortcut.
                    model.friends[0].owns_game = false;
                    let friend = &model.friends[0];
                    (
                        Id::unique(("bp-steam-home-friend", friend.steam_id)),
                        HomeAction::OpenFriend(friend.steam_id),
                    )
                }
                HomeTab::Recommended => {
                    let game = &model.recommended[0];
                    (
                        Id::unique(("bp-steam-home-rec", game.app_id, game.owned_play_next)),
                        HomeAction::OpenGame(game.app_id),
                    )
                }
            };
            let draw = |bp: &mut BigPicture, now, page_scroll, events| {
                let mut result = None;
                ctx.run_ui(
                    egui::RawInput {
                        events,
                        screen_rect: Some(screen),
                        time: Some(now),
                        ..Default::default()
                    },
                    |ui| {
                        result.get_or_insert_with(|| {
                            ui.set_clip_rect(ui.clip_rect().intersect(view));
                            bp.preferred = None;
                            bp.focus.begin(ui, None, false);
                            let (_, action) = draw_inner(
                                bp,
                                ui,
                                HomeDrawInput {
                                    view,
                                    top: view.top() - page_scroll,
                                    scale: 1.0,
                                    now,
                                    lb: false,
                                    rb: false,
                                    start: false,
                                    glyph_family: GlyphFamily::SteamDeck,
                                    reduced_motion: true,
                                    odin_recents: false,
                                },
                                &model,
                            );
                            let preferred = bp.preferred.into_iter().collect::<Vec<_>>();
                            bp.focus
                                .end(&preferred, super::super::chrome::top_search_id());
                            (action, ui.ctx().read_response(card))
                        });
                    },
                )
                .textures_delta
                .clear();
                result.expect("egui ran the HOME frame")
            };
            let mut bp = BigPicture::default();
            if !empty_recents {
                let (resting, hidden) = draw(&mut bp, 1.0, 0.0, Vec::new());
                assert!(resting.is_none() && hidden.is_none(), "no first-screen target for {tab:?}");
            }
            let page_scroll = if empty_recents { 0.0 } else { view.height() * 0.5 };
            let (idle, hit) = draw(&mut bp, 1.05, page_scroll, Vec::new());
            assert_eq!(idle, None);
            assert_ne!(bp.focus.current, Some(card), "do not pre-focus the card");
            let hit = hit.unwrap_or_else(|| {
                panic!(
                    "HOME did not register a visible card: empty_recents={empty_recents}, {tab:?}"
                )
            });
            let visible = hit.interact_rect.intersect(view);
            assert!(
                visible.is_positive(),
                "card must intersect clipped HOME: {tab:?}"
            );
            let pos = visible.center();

            let pointer = |pressed| {
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ]
            };
            let (pressed, hit) = draw(&mut bp, 1.1, page_scroll, pointer(true));
            assert_eq!(pressed, None, "pointer down alone cannot activate {tab:?}");
            assert!(
                hit.is_some_and(|r| r.is_pointer_button_down_on()),
                "pointer down did not hit {tab:?}"
            );
            let (released, hit) = draw(&mut bp, 1.2, page_scroll, pointer(false));
            assert!(
                hit.is_some_and(|r| r.clicked()),
                "pointer release did not click {tab:?}"
            );
            assert_eq!(
                released,
                Some(expected),
                "wrong HOME action: empty_recents={empty_recents}, {tab:?}"
            );
        }
    }

    #[test]
    fn empty_recents_lower_panels_click_visible_cards() {
        assert_visible_lower_panel_clicks(true);
    }

    #[test]
    fn populated_recents_lower_panels_click_visible_cards() {
        assert_visible_lower_panel_clicks(false);
    }
}
