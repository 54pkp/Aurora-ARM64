//! 1:1 SteamOS Game Mode Library (`sp.js` `mod 62645` / `mod 19390` / `mod 39287` / `@ 10834874`).
//!
//! Empirical Odin 3 / Steam Deck specifications enforced here:
//! - Radial `#060a0e -> #0e141b` viewport backdrop from top-left UV `(0.0, 0.0)`
//!   (`primitives::sp_radial_backdrop`; flat `#060a0e` in high-contrast mode).
//! - `58px` top category tab bar (`SpMetrics::LIBRARY_TAB_BAR_HEIGHT`) centered via
//!   `primitives::sp_tab_bar` flanked by vector `[LB]` / `[RB]` badges, with scrolled
//!   `rgba(0, 0, 0, 0.5)` backdrop + bottom drop shadow when `scroll_y > 4px`.
//!   Exact official order: `GreatOnDeck`, `AllGames`, `Installed`, `Favorites`,
//!   `RemotePlay` (read-only notice, zero dead streaming buttons), `Collections`
//!   (2×2 collage grid, zero VDF mutation), `NonSteam`, `Soundtracks`.
//! - **ZERO Aurora 3-button toolbar pills** (`[A-Z]`, `[Search games]`, `[Filter & Sort]`)
//!   above the grid — only the ultra-thin `.AppGridFilterHeader` hairline separator
//!   (`1px` `FILTER_LINE` rules + centered `12px bold uppercase` status) plus an inline
//!   SteamOS search bar strictly while `search_open || !search_query.is_empty()`.
//! - Gamepad shortcuts: `LB`/`RB` step visible tabs, `X` toggles the `348px` right
//!   Slide-Over Filter & Sort Drawer (`LibraryFilterDrawerState` / `draw_filter_drawer`),
//!   `Y` opens inline Search + OSK, `☰` (`f.start`) cycles `LibrarySortMode`.
//! - Two-pass `2:3` vertical cover grid (`5–6` cols @ `1280px` logical width, `2px` radius,
//!   `1.04x` focus zoom + 4-stage `.FocusRing` + sheen + minimal `16px` pure-vector
//!   bottom-right badges). No text over painted cover art; an empty poster shows its title.

use egui::epaint::Shadow;
use egui::text::{LayoutJob, TextFormat};
use egui::{
    Align2, Color32, CornerRadius, Id, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, Ui, pos2,
    vec2,
};
use i18n::t;
use model::{AppId, art};
use ui::{Theme, icons, widgets as w};

use super::super::focus::{Dir, Focus, Hit, Place, Scroller, ease};
use super::super::input::Press;
use super::super::menu;
use super::super::osk;
use super::super::paint::{self, GlyphFamily};
pub(crate) use super::super::screens::library_search::LibraryInstallScope as InstallScope;
use super::super::screens::library_search::LibrarySortMode;
use super::super::steam_skin::{SpMetrics, SpMotion, SpPalette, SpTypography};
use super::super::{BigPicture, DEFAULT_HEADER_BG_OPACITY, Frame};
use super::chrome;
use super::primitives::{self, SpButtonKind, SpCapsuleStyle, SpTabItem};

const TARGET_CARD_WIDTH_PX: f32 = 188.0;
const GRID_GAP_PX: f32 = 14.0;
const FILTER_HEADER_HEIGHT_PX: f32 = 28.0;
const INLINE_SEARCH_HEIGHT_PX: f32 = 48.0;
const MAX_VISIBLE_DRAWER_TAGS: usize = 12;

/// Steam Deck compatibility filter facet for the Slide-Over Filter Drawer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DeckFilter {
    #[default]
    Any,
    Verified,
    PlayableOrVerified,
}

/// Official SteamOS Library top category tabs in exact empirical order (`sp.js @ 10834874`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum LibraryTab {
    GreatOnDeck,
    #[default]
    AllGames,
    Installed,
    Favorites,
    RemotePlay,
    Collections,
    NonSteam,
    Soundtracks,
}

impl LibraryTab {
    pub(crate) const ALL: [Self; 8] = [
        Self::GreatOnDeck,
        Self::AllGames,
        Self::Installed,
        Self::Favorites,
        Self::RemotePlay,
        Self::Collections,
        Self::NonSteam,
        Self::Soundtracks,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::GreatOnDeck => t!("Great On Deck"),
            Self::AllGames => t!("All Games"),
            Self::Installed => t!("Installed"),
            Self::Favorites => t!("Favorites"),
            Self::RemotePlay => t!("Remote Play"),
            Self::Collections => t!("Collections"),
            Self::NonSteam => t!("Non-Steam"),
            Self::Soundtracks => t!("Soundtracks"),
        }
    }

    pub(crate) fn id(self) -> Id {
        match self {
            Self::GreatOnDeck => Id::unique("bp-steam-lib-tab-great-on-deck"),
            Self::AllGames => Id::unique("bp-steam-lib-tab-all-games"),
            Self::Installed => Id::unique("bp-steam-lib-tab-installed"),
            Self::Favorites => Id::unique("bp-steam-lib-tab-favorites"),
            Self::RemotePlay => Id::unique("bp-steam-lib-tab-remote-play"),
            Self::Collections => Id::unique("bp-steam-lib-tab-collections"),
            Self::NonSteam => Id::unique("bp-steam-lib-tab-non-steam"),
            Self::Soundtracks => Id::unique("bp-steam-lib-tab-soundtracks"),
        }
    }

    /// Step cleanly through the currently visible tab slice (`delta = -1` for `LB`, `+1` for `RB`).
    pub(crate) fn step_visible(self, visible: &[Self], delta: isize) -> Self {
        if visible.is_empty() {
            return self;
        }
        let pos = visible.iter().position(|&t| t == self).unwrap_or(0);
        let len = visible.len() as isize;
        let next = (pos as isize + delta).rem_euclid(len) as usize;
        visible[next]
    }
}

/// Minimal `16px` bottom-right capsule status badge (ZERO overlaid text inside cover art).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CapsuleDeckBadge {
    None,
    Verified,
    Playable,
    Unsupported,
}

/// Read-only view-model for one `2:3` Library game / soundtrack capsule.
#[derive(Clone, Debug)]
pub(crate) struct LibraryCapsuleItem {
    pub app_id: AppId,
    pub focus_id: Id,
    pub title: String,
    pub installed: bool,
    pub update_pending: bool,
    pub running: bool,
    pub soundtrack: bool,
    pub deck_badge: CapsuleDeckBadge,
}

/// Origin of a Library collection card (read-only Steam tag vs Aurora local Shelf vs ARM64 dynamic).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CollectionKey {
    SteamTag(String),
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    LocalGroup(u64),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    Dynamic(String),
}

/// Read-only 2×2 collage card in the `Collections` tab.
#[derive(Clone, Debug)]
pub(crate) struct LibraryCollectionCard {
    pub key: CollectionKey,
    pub name: String,
    pub count: usize,
    pub read_only_steam: bool,
    /// Up to 4 AppIds for the 2×2 cover collage thumbnail.
    pub collage_apps: Vec<AppId>,
}

/// Read-only `2:3` card for the `Non-Steam` tab.
#[derive(Clone, Debug)]
pub(crate) struct LibraryShortcutItem {
    pub index: usize,
    pub focus_id: Id,
    pub name: String,
    pub cover_path: Option<String>,
    pub has_custom_cover: bool,
}

/// Per-tab counts used to compute visible tabs (`Favorites`/`RemotePlay`/`Collections`/`Soundtracks`
/// appear only when `count > 0 || active`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LibraryTabCounts {
    pub great_on_deck: usize,
    pub all_games: usize,
    pub installed: usize,
    pub favorites: usize,
    pub remote_play: usize,
    pub collections: usize,
    pub non_steam: usize,
    pub soundtracks: usize,
}

impl LibraryTabCounts {
    pub(crate) fn count_for(self, tab: LibraryTab) -> usize {
        match tab {
            LibraryTab::GreatOnDeck => self.great_on_deck,
            LibraryTab::AllGames => self.all_games,
            LibraryTab::Installed => self.installed,
            LibraryTab::Favorites => self.favorites,
            LibraryTab::RemotePlay => self.remote_play,
            LibraryTab::Collections => self.collections,
            LibraryTab::NonSteam => self.non_steam,
            LibraryTab::Soundtracks => self.soundtracks,
        }
    }

    pub(crate) fn visible_tabs(self, active: LibraryTab) -> Vec<LibraryTab> {
        let mut out = Vec::with_capacity(LibraryTab::ALL.len());
        for tab in LibraryTab::ALL {
            let always_visible = matches!(
                tab,
                LibraryTab::GreatOnDeck
                    | LibraryTab::AllGames
                    | LibraryTab::Installed
                    | LibraryTab::NonSteam
            );
            if always_visible || tab == active || self.count_for(tab) > 0 {
                out.push(tab);
            }
        }
        out
    }
}

/// Complete read-only presentation model built by `screens::build_library_model`.
#[derive(Clone, Debug)]
pub(crate) struct LibraryModel {
    pub active_tab: LibraryTab,
    pub counts: LibraryTabCounts,
    pub sort_mode: LibrarySortMode,
    pub active_filter_count: usize,
    pub search_open: bool,
    pub search_query: String,
    pub deck_filter: DeckFilter,
    pub controller_full_only: bool,
    pub install_scope: InstallScope,
    pub selected_tag: Option<String>,
    pub available_tags: Vec<String>,
    /// Active drilled-in collection name when browsing inside a specific collection.
    pub drilled_collection: Option<(CollectionKey, String)>,
    pub games: Vec<LibraryCapsuleItem>,
    pub collections: Vec<LibraryCollectionCard>,
    pub shortcuts: Vec<LibraryShortcutItem>,
    /// True on ARM64 when `Page::DeviceCollections` management shortcut is available.
    pub can_manage_local_collections: bool,
    /// Non-empty read-only notice shown on `RemotePlay` tab (`remote_play::FILTER_NOTICE`).
    pub remote_play_notice: Option<&'static str>,
    pub loading_library: bool,
}

/// Pure user intent returned by [`draw`] and [`draw_filter_drawer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LibraryAction {
    SelectTab(LibraryTab),
    OpenGame(AppId),
    OpenCollection(CollectionKey, String),
    ExitCollection,
    OpenLocalCollectionsManager,
    LaunchShortcut(usize),
    SetShortcutCover(usize),
    ClearShortcutCover(usize),
    OpenImportShortcuts,
    ToggleFilterDrawer,
    OpenSearch,
    CloseSearch,
    UpdateSearchQuery(String),
    CycleSort,
    SetSort(LibrarySortMode),
    ToggleDeckFilter(DeckFilter),
    ToggleControllerFull,
    SetInstallScope(InstallScope),
    ToggleTag(Option<String>),
    ClearFilters,
}

/// Dedicated overlay state for the `X` SteamOS Slide-Over Filter & Sort Drawer
/// (owned by `BigPicture::library_filter_drawer`, synced with `FocusArbitratorState`).
pub(crate) struct LibraryFilterDrawerState {
    pub focus: Focus,
    pub scroll: Scroller,
    pub opened_at: f64,
    dir: Option<Dir>,
    press: bool,
}

impl LibraryFilterDrawerState {
    pub(crate) fn new(now: f64) -> Self {
        let mut focus = Focus::default();
        focus.current = Some(drawer_deck_verified_id());
        Self {
            focus,
            scroll: Scroller::default(),
            opened_at: if now.is_finite() { now } else { 0.0 },
            dir: None,
            press: false,
        }
    }

    /// Handle overlay-exclusive controller/keyboard presses (`B` or `X` returns `true` to close).
    pub(crate) fn handle_press(&mut self, press: Press, now: f64) -> bool {
        let _ = now;
        match press {
            Press::B | Press::X => true,
            Press::Move(dir) => {
                self.dir = Some(dir);
                false
            }
            Press::A => {
                self.press = true;
                false
            }
            Press::Scroll(ticks) => {
                self.scroll.target += f32::from(ticks) * 48.0;
                false
            }
            _ => false,
        }
    }
}

/// Pure `2:3` Library grid geometry calculator (headlessly unit-testable).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LibraryGridMetrics {
    pub gutter: f32,
    pub cols: usize,
    pub gap: f32,
    pub card_w: f32,
    pub card_h: f32,
}

/// Compute responsive SteamOS `2:3` Library cover grid geometry (`5–6` cols @ `1280px`, `12–16px` gap).
pub(crate) fn compute_library_grid_metrics(viewport: Rect, scale: f32) -> LibraryGridMetrics {
    let s = primitives::sanitize_scale(scale);
    let safe_vp = if primitives::rect_is_finite(viewport) {
        viewport
    } else {
        Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))
    };

    let gutter = (safe_vp.width() * SpMetrics::PAGE_GUTTER_VW)
        .clamp(12.0 * s, (safe_vp.width() * 0.08).max(12.0 * s));
    let avail_w = (safe_vp.width() - 2.0 * gutter).max(64.0 * s);
    let gap = GRID_GAP_PX * s;
    let target_w = TARGET_CARD_WIDTH_PX * s;

    let raw_cols = ((avail_w + gap) / (target_w + gap)).floor() as usize;
    let cols = raw_cols.clamp(1, 10);
    let total_gap = gap * (cols.saturating_sub(1) as f32);
    let card_w = ((avail_w - total_gap) / cols as f32).max(48.0 * s);
    let card_h = card_w / SpMetrics::CAPSULE_PORTRAIT_ASPECT;

    LibraryGridMetrics {
        gutter,
        cols,
        gap,
        card_w,
        card_h,
    }
}

/// Format the centered `.AppGridFilterHeader` uppercase status text (`SORTED BY NAME` / `SORTED BY NAME · N FILTERS`).
pub(crate) fn format_filter_header_status(
    sort_mode: LibrarySortMode,
    active_filters: usize,
) -> String {
    let sorted = t!("Sorted by {mode}", mode = sort_mode.localized_label());
    if active_filters > 0 {
        let filters = t!("Filters ({n})", n = active_filters);
        format!("{sorted} · {filters}").to_uppercase()
    } else {
        sorted.to_uppercase()
    }
}

// ---------- Canonical Focus IDs ----------

fn drawer_deck_verified_id() -> Id {
    Id::unique("bp-steam-lib-drawer-deck-verified")
}

fn drawer_deck_playable_id() -> Id {
    Id::unique("bp-steam-lib-drawer-deck-playable")
}

fn drawer_controller_full_id() -> Id {
    Id::unique("bp-steam-lib-drawer-controller-full")
}

fn drawer_scope_id(scope: InstallScope) -> Id {
    let tag = match scope {
        InstallScope::All => "all",
        InstallScope::InstalledLocal => "local",
        InstallScope::InstalledRemote => "remote",
        InstallScope::NotInstalled => "uninstalled",
    };
    Id::unique(("bp-steam-lib-drawer-scope", tag))
}

fn drawer_sort_id(mode: LibrarySortMode) -> Id {
    let tag = match mode {
        LibrarySortMode::Title => "title",
        LibrarySortMode::Recent => "recent",
        LibrarySortMode::Playtime => "playtime",
        LibrarySortMode::Size => "size",
        LibrarySortMode::ReleaseDate => "release-date",
        LibrarySortMode::ReviewScore => "review-score",
    };
    Id::unique(("bp-steam-lib-drawer-sort", tag))
}

fn drawer_tag_id(tag: &str) -> Id {
    Id::unique(("bp-steam-lib-drawer-tag", tag))
}

fn drawer_clear_filters_id() -> Id {
    Id::unique("bp-steam-lib-drawer-clear")
}

fn collection_card_id(key: &CollectionKey) -> Id {
    match key {
        CollectionKey::SteamTag(name) => Id::unique(("bp-steam-lib-col-steam", name.as_str())),
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        CollectionKey::LocalGroup(group_id) => Id::unique(("bp-steam-lib-col-local", *group_id)),
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        CollectionKey::Dynamic(name) => Id::unique(("bp-steam-lib-col-dynamic", name.as_str())),
    }
}

#[inline]
fn is_high_contrast_ctx(ctx: &egui::Context) -> bool {
    ctx.data(|d| {
        d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast"))
            .unwrap_or(false)
    })
}

// ---------- Authoritative SteamOS Library Renderer ----------

struct LibraryDrawInput<'a> {
    view: Rect,
    top: f32,
    scale: f32,
    now: f64,
    theme: &'a Theme,
    x: bool,
    y: bool,
    lb: bool,
    rb: bool,
    lt: bool,
    rt: bool,
    start: bool,
    stick_scroll: f32,
    glyph_family: GlyphFamily,
    reduced_motion: bool,
}

/// Authoritative SteamOS Game Mode Library renderer invoked from `screens::library_tab()`.
/// Returns `(total_content_height, Option<LibraryAction>)`.
pub(crate) fn draw(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame<'_>,
    top: f32,
    model: &LibraryModel,
) -> (f32, Option<LibraryAction>) {
    let pad_mode = bp.effective_pad_mode(f.app.prefs.bigpicture_hints);
    let glyph_family = bp.active_glyph_family(pad_mode);
    let reduced_motion =
        f.app.prefs.bigpicture_instant_menus || paint::is_reduced_motion_ctx(ui.ctx());
    draw_inner(
        bp,
        ui,
        LibraryDrawInput {
            view: f.view,
            top,
            scale: f.s,
            now: f.now,
            theme: &f.t,
            x: f.x,
            y: f.y,
            lb: f.lb,
            rb: f.rb,
            lt: f.lt,
            rt: f.rt,
            start: f.start,
            stick_scroll: f.stick_scroll,
            glyph_family,
            reduced_motion,
        },
        model,
    )
}

fn draw_inner(
    bp: &mut BigPicture,
    ui: &Ui,
    input: LibraryDrawInput<'_>,
    model: &LibraryModel,
) -> (f32, Option<LibraryAction>) {
    let s = primitives::sanitize_scale(input.scale);
    let view = if primitives::rect_is_finite(input.view) {
        input.view
    } else {
        Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))
    };
    let top = if input.top.is_finite() {
        input.top
    } else {
        view.top()
    };
    let high_contrast = is_high_contrast_ctx(ui.ctx());
    let scroll_y = (view.top() - top).max(0.0);

    // Keep global Top Bar opaque-translucent over the Library radial backdrop.
    bp.set_header_bg_opacity(DEFAULT_HEADER_BG_OPACITY);

    // 1. Verbatim `mod 19390 .GamepadLibrary` radial `#060a0e -> #0e141b` backdrop
    //    starting from top-left UV `(0.0, 0.0)`, extending seamlessly behind `40px` Top Bar.
    let header_h = chrome::header_height(view, s);
    let full_top = top - header_h;
    let backdrop_h = (view.height() + scroll_y + header_h + 120.0 * s).max(760.0 * s);
    let backdrop_rect = Rect::from_min_size(
        pos2(view.left(), full_top),
        vec2(view.width(), backdrop_h),
    );
    primitives::sp_radial_backdrop(
        ui.painter(),
        backdrop_rect,
        SpPalette::GREYNEUTRAL_1,
        SpPalette::GREYNEUTRAL_2,
        (0.0, 0.0),
        high_contrast,
    );

    let visible_tabs = model.counts.visible_tabs(model.active_tab);
    let active_tab_idx = visible_tabs
        .iter()
        .position(|&t| t == model.active_tab)
        .unwrap_or(0);

    // 2. Gamepad shortcuts (`LB`/`RB` step visible tabs, `X` Filter Drawer, `Y` Search, `☰` Sort).
    let mut action: Option<LibraryAction> = None;
    if !model.search_open {
        if input.lb && !input.rb {
            let next = model.active_tab.step_visible(&visible_tabs, -1);
            if next != model.active_tab {
                action = Some(LibraryAction::SelectTab(next));
            }
        } else if input.rb && !input.lb {
            let next = model.active_tab.step_visible(&visible_tabs, 1);
            if next != model.active_tab {
                action = Some(LibraryAction::SelectTab(next));
            }
        } else if input.x {
            action = Some(LibraryAction::ToggleFilterDrawer);
        } else if input.y {
            action = Some(LibraryAction::OpenSearch);
        } else if input.start {
            action = Some(LibraryAction::CycleSort);
        }
    }

    let metrics = compute_library_grid_metrics(view, s);
    let content_left = view.left() + metrics.gutter;
    let content_w = (view.width() - 2.0 * metrics.gutter).max(1.0);
    let clip = ui.clip_rect();

    // 3. `58px` Top Category Tab Bar flanked by `[LB]` / `[RB]` (`mod 62645`).
    let tab_bar_h = (SpMetrics::LIBRARY_TAB_BAR_HEIGHT * s).max(paint::MIN_HIT_TARGET_PX);
    let tab_bar_full = Rect::from_min_size(pos2(view.left(), top), vec2(view.width(), tab_bar_h));
    if scroll_y > 4.0 * s {
        let p = ui.painter();
        let drop = Shadow {
            offset: [0, (4.0 * s).clamp(0.0, 127.0) as i8],
            blur: (8.0 * s).clamp(1.0, 255.0) as u8,
            spread: 0,
            color: SpPalette::BAR_TRANSLUCENT_BG,
        };
        p.add(drop.as_shape(tab_bar_full, CornerRadius::ZERO));
        p.rect_filled(tab_bar_full, CornerRadius::ZERO, SpPalette::BAR_TRANSLUCENT_BG);
    }

    let tab_bar_inner = Rect::from_min_size(pos2(content_left, top), vec2(content_w, tab_bar_h));
    let tab_items: Vec<SpTabItem<'_>> = visible_tabs
        .iter()
        .map(|&tab| SpTabItem {
            id: tab.id(),
            label: tab.label(),
            count: Some(model.counts.count_for(tab)),
            unread_dot: false,
        })
        .collect();
    if let Some(clicked_idx) = primitives::sp_tab_bar(
        ui,
        &mut bp.focus,
        tab_bar_inner,
        clip,
        &tab_items,
        active_tab_idx,
        input.glyph_family,
        s,
    ) && let Some(&chosen) = visible_tabs.get(clicked_idx)
        && chosen != model.active_tab
        && action.is_none()
    {
        action = Some(LibraryAction::SelectTab(chosen));
    }

    let mut y = tab_bar_full.bottom() + 4.0 * s;

    // 4. Ultra-thin `.AppGridFilterHeader` hairline separator ONLY (ZERO Aurora 3-button toolbar pills!).
    let filter_header_h = FILTER_HEADER_HEIGHT_PX * s;
    let filter_header_rect = Rect::from_min_size(
        pos2(content_left, y),
        vec2(content_w, filter_header_h),
    );
    let status_text = format_filter_header_status(model.sort_mode, model.active_filter_count);
    paint_filter_header(
        ui.painter(),
        filter_header_rect,
        &status_text,
        model.active_filter_count > 0,
        s,
    );
    y = filter_header_rect.bottom() + 8.0 * s;

    // 5. Optional Inline SteamOS Search input ONLY while `search_open || !search_query.is_empty()`.
    if model.search_open || !model.search_query.is_empty() {
        let (next_y, search_action) = draw_inline_search_bar(
            bp,
            ui,
            content_left,
            y,
            content_w,
            clip,
            &input,
            model,
            s,
        );
        y = next_y;
        if action.is_none() {
            action = search_action;
        }
    }

    // 6. Tab-specific content (`RemotePlay` notice, `Collections`, `NonSteam`, or `2:3` game/soundtrack grid).
    if model.active_tab == LibraryTab::RemotePlay
        && let Some(notice) = model.remote_play_notice
        && !notice.trim().is_empty()
    {
        y = paint_remote_play_notice(ui.painter(), content_left, y, content_w, notice, s);
    }

    let (body_bottom, body_action) = match model.active_tab {
        LibraryTab::Collections => {
            if let Some((_, col_name)) = &model.drilled_collection {
                let (grid_top, crumb_action) = draw_collection_breadcrumb(
                    bp,
                    ui,
                    content_left,
                    y,
                    content_w,
                    clip,
                    col_name,
                    model.games.len(),
                    s,
                );
                let (bottom, grid_action) = draw_capsule_grid(
                    bp,
                    ui,
                    content_left,
                    grid_top,
                    content_w,
                    clip,
                    &input,
                    &metrics,
                    model,
                    s,
                );
                (bottom, crumb_action.or(grid_action))
            } else {
                draw_collections_grid(
                    bp,
                    ui,
                    content_left,
                    y,
                    content_w,
                    clip,
                    model,
                    input.reduced_motion,
                    s,
                )
            }
        }
        LibraryTab::NonSteam => draw_non_steam_grid(
            bp,
            ui,
            content_left,
            y,
            content_w,
            clip,
            &input,
            &metrics,
            model,
            s,
        ),
        LibraryTab::GreatOnDeck
        | LibraryTab::AllGames
        | LibraryTab::Installed
        | LibraryTab::Favorites
        | LibraryTab::RemotePlay
        | LibraryTab::Soundtracks => draw_capsule_grid(
            bp,
            ui,
            content_left,
            y,
            content_w,
            clip,
            &input,
            &metrics,
            model,
            s,
        ),
    };

    if action.is_none() {
        action = body_action;
    }

    let total_height = (body_bottom - top + 40.0 * s).max(view.height());
    (total_height, action)
}

// ---------- Filter Header & Inline Search ----------

fn paint_filter_header(p: &Painter, rect: Rect, text: &str, has_filters: bool, s: f32) {
    if !primitives::rect_is_finite(rect) {
        return;
    }
    let text_color = if has_filters {
        SpPalette::BLUE_8
    } else {
        SpPalette::GREYNEUTRAL_11
    };
    let mut job = LayoutJob::default();
    job.append(
        text,
        0.0,
        TextFormat {
            font_id: w::font_bold(SpTypography::FIELD_DESC * s),
            extra_letter_spacing: 0.6 * s,
            color: text_color,
            ..Default::default()
        },
    );
    let galley = p.layout_job(job);
    let label_w = galley.size().x.min(rect.width());
    let cy = rect.center().y;
    let g_pos = Align2::CENTER_CENTER
        .anchor_size(pos2(rect.center().x, cy), galley.size())
        .min;
    p.galley(g_pos, galley, text_color);

    let gap = 12.0 * s;
    let line_stroke = Stroke::new((1.0 * s).max(1.0), SpPalette::FILTER_LINE);
    let left_end = (rect.center().x - label_w * 0.5 - gap).max(rect.left());
    if left_end > rect.left() + 4.0 * s {
        p.line_segment([pos2(rect.left(), cy), pos2(left_end, cy)], line_stroke);
    }
    let right_start = (rect.center().x + label_w * 0.5 + gap).min(rect.right());
    if right_start < rect.right() - 4.0 * s {
        p.line_segment([pos2(right_start, cy), pos2(rect.right(), cy)], line_stroke);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_inline_search_bar(
    bp: &mut BigPicture,
    ui: &Ui,
    left: f32,
    top: f32,
    width: f32,
    clip: Rect,
    input: &LibraryDrawInput<'_>,
    model: &LibraryModel,
    s: f32,
) -> (f32, Option<LibraryAction>) {
    let h = paint::row_height(INLINE_SEARCH_HEIGHT_PX, s);
    let btn_gap = 8.0 * s;
    let show_clear = !model.search_query.is_empty();
    let show_close = model.search_open;

    let p = ui.painter();
    let btn_font = w::font_semibold(SpTypography::ACTIVITY_META * s);
    let clear_w = if show_clear {
        (paint::text_width(p, t!("Clear"), btn_font.clone()) + 36.0 * s).max(88.0 * s)
    } else {
        0.0
    };
    let close_w = if show_close {
        (paint::text_width(p, t!("Close"), btn_font) + 36.0 * s).max(88.0 * s)
    } else {
        0.0
    };

    let trailing_w = (if show_clear { clear_w + btn_gap } else { 0.0 })
        + (if show_close { close_w + btn_gap } else { 0.0 });
    let field_w = (width - trailing_w).clamp(160.0 * s, SpMetrics::CONTENT_MAX_WIDTH * s);
    let field_rect = Rect::from_min_size(pos2(left, top), vec2(field_w, h));
    if model.search_open {
        bp.osk.field_rect = Some(field_rect);
    }

    let field_id = Id::unique("bp-steam-lib-search-field");
    let hit = bp.focus.item(ui, field_id, field_rect, clip, Place::Page);
    let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    let border_col = if model.search_open || hit.focused {
        SpPalette::BLUE_8
    } else {
        SpPalette::GREYNEUTRAL_8
    };
    let p = ui.painter();
    p.rect_filled(field_rect, cr, SpPalette::GREYNEUTRAL_3);
    p.rect_stroke(
        field_rect,
        cr,
        Stroke::new((1.5 * s).max(1.0), border_col),
        StrokeKind::Inside,
    );
    p.text(
        pos2(field_rect.left() + 16.0 * s, field_rect.center().y),
        Align2::LEFT_CENTER,
        icons::SEARCH,
        w::font(18.0 * s),
        if model.search_open {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::GREYNEUTRAL_11
        },
    );
    let inner = Rect::from_min_max(
        pos2(field_rect.left() + 44.0 * s, field_rect.top() + 8.0 * s),
        pos2(field_rect.right() - 14.0 * s, field_rect.bottom() - 8.0 * s),
    );
    osk::paint_single_line_field(
        p,
        inner,
        &model.search_query,
        t!("Filter your library…"),
        w::font_medium(SpTypography::HEADER_SEARCH * s),
        input.theme,
        input.now,
        model.search_open,
        if model.search_open {
            bp.osk.caret
        } else {
            model.search_query.chars().count()
        },
        model.search_open && bp.osk.selected_all,
    );
    if hit.focused {
        bp.focus.ring_around(field_rect, SpMetrics::RADIUS_SM * s);
    }

    let mut action = None;
    if hit.activated && !model.search_open {
        action = Some(LibraryAction::OpenSearch);
    }

    let mut bx = field_rect.right() + btn_gap;
    if show_clear {
        let clear_rect = Rect::from_min_size(pos2(bx, top), vec2(clear_w, h));
        let clear_hit = primitives::sp_button(
            ui,
            &mut bp.focus,
            Id::unique("bp-steam-lib-search-clear"),
            clear_rect,
            clip,
            Some(icons::X),
            t!("Clear"),
            SpButtonKind::Neutral,
            None,
            s,
        );
        if clear_hit.activated && action.is_none() {
            action = Some(LibraryAction::UpdateSearchQuery(String::new()));
        }
        bx = clear_rect.right() + btn_gap;
    }

    if show_close {
        let close_rect = Rect::from_min_size(pos2(bx, top), vec2(close_w, h));
        let close_hit = primitives::sp_button(
            ui,
            &mut bp.focus,
            Id::unique("bp-steam-lib-search-close"),
            close_rect,
            clip,
            None,
            t!("Close"),
            SpButtonKind::Neutral,
            None,
            s,
        );
        if close_hit.activated && action.is_none() {
            action = Some(LibraryAction::CloseSearch);
        }
    }

    (field_rect.bottom() + 14.0 * s, action)
}

fn paint_remote_play_notice(
    p: &Painter,
    left: f32,
    top: f32,
    width: f32,
    notice: &str,
    s: f32,
) -> f32 {
    let pad_x = 14.0 * s;
    let pad_y = 10.0 * s;
    let icon_gap = 28.0 * s;
    let text_max_w = (width - pad_x * 2.0 - icon_gap).max(120.0 * s);
    let font = w::font(SpTypography::ACTIVITY_META * s);
    let mut job = LayoutJob::simple(notice.to_owned(), font, SpPalette::GREYNEUTRAL_12, text_max_w);
    job.wrap.max_rows = 3;
    job.wrap.overflow_character = Some('…');
    let galley = p.layout_job(job);
    let banner_h = (galley.size().y + pad_y * 2.0).max(40.0 * s);
    let rect = Rect::from_min_size(pos2(left, top), vec2(width, banner_h));
    let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);

    p.rect_filled(rect, cr, SpPalette::GREYNEUTRAL_6.gamma_multiply(0.85));
    p.rect_stroke(
        rect,
        cr,
        Stroke::new((1.0 * s).max(1.0), SpPalette::GREYNEUTRAL_8),
        StrokeKind::Inside,
    );
    p.text(
        pos2(rect.left() + pad_x + 8.0 * s, rect.center().y),
        Align2::CENTER_CENTER,
        icons::INFO,
        w::font(16.0 * s),
        SpPalette::BLUE_8,
    );
    let text_y = rect.center().y - galley.size().y * 0.5;
    p.galley(pos2(rect.left() + pad_x + icon_gap, text_y), galley, SpPalette::GREYNEUTRAL_12);

    rect.bottom() + 14.0 * s
}

// ---------- Two-Pass 2:3 Game & Soundtrack Cover Grid ----------

fn trigger_page_target(
    bp: &BigPicture,
    input: &LibraryDrawInput<'_>,
    search_open: bool,
    cols: usize,
    stride: f32,
    ids: &[Id],
) -> Option<Id> {
    if search_open || input.lt == input.rt || ids.is_empty() || cols == 0 || stride <= 0.0 {
        return None;
    }
    let rows = ((input.view.height() / stride).floor() as usize).max(1);
    let index = ids.iter().position(|&id| Some(id) == bp.focus.current);
    let next = match index {
        None => input.rt.then_some(0)?,
        Some(idx) => {
            let row = idx / cols;
            let target_row = if input.rt {
                row.saturating_add(rows).min((ids.len() - 1) / cols)
            } else {
                row.saturating_sub(rows)
            };
            (target_row * cols + idx % cols).min(ids.len() - 1)
        }
    };
    ids.get(next).copied()
}

#[derive(Clone)]
struct LibraryGridFocusObservation {
    tab: LibraryTab,
    collection: Option<CollectionKey>,
    focused: Option<(Id, usize)>,
    revealing: Option<Id>,
}

/// A facet/catalog repack can retain an AppId but move it out of the view.
/// Keep that focus and reveal it, rather than opening a virtual-only item.
/// Unchanged indices (including manual scrolling) retain their old policy.
#[allow(clippy::too_many_arguments)]
fn recover_repacked_game_focus(
    bp: &mut BigPicture, ui: &Ui, model: &LibraryModel,
    focus: Option<(Id, usize)>, card: impl Fn(usize) -> Rect, cols: usize,
    interact: Rect, defer_reveal: bool,
) -> Option<Id> {
    if !ui.is_enabled() || model.search_open || !interact.is_positive() || cols == 0 {
        // A drawer or text entry must not overwrite the last interactive layout.
        return None;
    }
    let key = Id::unique(("bp-steam-library-repacked-focus", bp.in_game()));
    let collection = model.drilled_collection.as_ref().map(|(key, _)| key.clone());
    let previous = ui.ctx().data(|data| data.get_temp::<LibraryGridFocusObservation>(key))
        .filter(|old| old.tab == model.active_tab && old.collection == collection);
    let revealing = focus.and_then(|(id, index)| {
        let previous = previous.as_ref()?;
        let rect = card(index);
        let hidden = !rect.intersect(interact).is_positive();
        let relocated = previous.focused.is_some_and(|(old_id, old_index)|
            old_id == id && old_index / cols != index / cols);
        if !hidden || (!relocated && previous.revealing != Some(id)) {
            return None;
        }
        if !defer_reveal {
            let sc = bp.scroller("page");
            let y = rect.top() - interact.top() + sc.pos;
            sc.reveal(y, y + rect.height(), interact.height(), interact.height() * 0.2);
            if (sc.target - sc.pos).abs() >= 0.5 { ui.ctx().request_repaint(); }
        }
        // A is still consumed by Focus::item itself; the action from this
        // hidden card cannot leave the library during automatic recovery.
        Some(id)
    });
    ui.ctx().data_mut(|data| data.insert_temp(key, LibraryGridFocusObservation {
        tab: model.active_tab, collection, focused: focus, revealing,
    }));
    revealing
}

#[allow(clippy::too_many_arguments)]
fn draw_capsule_grid(
    bp: &mut BigPicture,
    ui: &Ui,
    left: f32,
    top: f32,
    width: f32,
    clip: Rect,
    input: &LibraryDrawInput<'_>,
    metrics: &LibraryGridMetrics,
    model: &LibraryModel,
    s: f32,
) -> (f32, Option<LibraryAction>) {
    if model.games.is_empty() {
        if ui.is_enabled() && !model.search_open {
            let key = Id::unique(("bp-steam-library-repacked-focus", bp.in_game()));
            ui.ctx().data_mut(|data| data.remove::<LibraryGridFocusObservation>(key));
        }
        return draw_empty_state(bp, ui, left, top, width, clip, model, s);
    }

    let cols = metrics.cols;
    let gap = metrics.gap;
    let card_size = vec2(metrics.card_w, metrics.card_h);
    let row_h = card_size.y + gap;

    let ids: Vec<Id> = model.games.iter().map(|g| g.focus_id).collect();
    let jump = trigger_page_target(bp, input, model.search_open, cols, row_h, &ids);
    let focused = bp.focus.current
        .and_then(|id| ids.iter().position(|&item| item == id).map(|index| (id, index)));
    let focused_row = focused.map(|(_, index)| index / cols);
    let card = |index: usize| Rect::from_min_size(
        pos2(left + (index % cols) as f32 * (card_size.x + gap),
            top + (index / cols) as f32 * row_h), card_size,
    );
    // Exactly the inputs the host will consume after painting: never replace
    // its scroll target on the same frame as an active wheel/right-stick gesture.
    let manual_scroll = input.stick_scroll != 0.0
        || (ui.rect_contains_pointer(input.view) && ui.input(|i| i.smooth_scroll_delta.y != 0.0));
    let recovering = recover_repacked_game_focus(
        bp, ui, model, focused, card, cols, clip.intersect(input.view),
        manual_scroll || jump.is_some(),
    );
    if !model.search_open {
        bp.preferred = Some(model.games[0].focus_id);
    }

    // Registration pass (register visible rows + 1 neighbor row + row 0 + jump target for D-pad).
    let mut visible_cells: Vec<(usize, Rect, Hit)> = Vec::new();
    let mut action = None;

    for (idx, item) in model.games.iter().enumerate() {
        let row = idx / cols;
        let rect = card(idx);
        let cell_top = rect.top();
        let near = cell_top + card_size.y + row_h > clip.top() && cell_top - row_h < clip.bottom();
        if !near
            && row != 0
            && Some(item.focus_id) != jump
            && focused_row.is_none_or(|fr| row.abs_diff(fr) > 1)
        {
            continue;
        }
        let hit = bp.focus.item(ui, item.focus_id, rect, clip, Place::Page);
        if let Some(resp) = &hit.response {
            resp.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &item.title)
            });
        }
        if recovering == Some(item.focus_id) && manual_scroll && hit.focused {
            // A on a virtual card can set Focus::moved. Don't let the host's
            // generic focus reveal undo the manual-scroll priority either.
            bp.focus.moved = false;
        }
        if hit.activated && action.is_none() && recovering != Some(item.focus_id) {
            action = Some(LibraryAction::OpenGame(item.app_id));
        }
        if near {
            visible_cells.push((idx, rect, hit));
        }
    }

    if let Some(target_id) = jump
        && bp.focus.exists(target_id)
    {
        bp.focus.current = Some(target_id);
        bp.focus.by_pointer = false;
        bp.focus.moved = true;
    }

    // Pass 1: Paint ALL unfocused `2:3` capsules first.
    let mut focused_entry: Option<usize> = None;
    for (entry_idx, &(item_idx, rect, ref hit)) in visible_cells.iter().enumerate() {
        if hit.focused {
            focused_entry = Some(entry_idx);
            continue;
        }
        let item = &model.games[item_idx];
        let shown = paint_game_capsule(
            ui,
            rect,
            item,
            hit,
            SpCapsuleStyle {
                glow_alpha: 0.0,
                sheen_e: 0.0,
                ring_sample: None,
            },
            s,
        );
        paint_capsule_vector_badges(ui.painter(), shown, item, s);
    }

    // Pass 2: Paint FOCUSED `2:3` capsule LAST on top of neighbors (`1.04x` zoom + sheen + `.FocusRing`).
    if let Some(entry_idx) = focused_entry {
        let (item_idx, rect, ref hit) = visible_cells[entry_idx];
        let item = &model.games[item_idx];
        let sheen_e = if input.reduced_motion {
            1.0
        } else {
            ((input.now - bp.focus.changed_at) as f32 / 0.55).clamp(0.0, 1.0)
        };
        let shown = paint_game_capsule(
            ui,
            rect,
            item,
            hit,
            SpCapsuleStyle {
                glow_alpha: 0.35,
                sheen_e,
                ring_sample: None,
            },
            s,
        );
        paint_capsule_vector_badges(ui.painter(), shown, item, s);
        bp.focus.ring_around(shown, SpMetrics::RADIUS_SM * s);
        bp.bg_want = Some(item.app_id);
    }

    let rows = model.games.len().div_ceil(cols);
    let bottom = top + rows as f32 * row_h;
    (bottom, action)
}

fn paint_game_capsule(
    ui: &Ui,
    rect: Rect,
    item: &LibraryCapsuleItem,
    hit: &Hit,
    style: SpCapsuleStyle,
    s: f32,
) -> Rect {
    let cap_u = art::capsule(item.app_id);
    let header_u = art::header(item.app_id);
    let urls = [cap_u.as_str(), header_u.as_str()];
    primitives::sp_capsule_card_with_placeholder(ui, rect, &urls, hit, style, s, |p, shown| {
        paint_missing_game_title(p, shown, &item.title, s);
    })
}

fn paint_missing_game_title(p: &Painter, shown: Rect, title: &str, scale: f32) {
    if title.trim().is_empty() || !shown.is_positive() {
        return;
    }
    let s = primitives::sanitize_scale(scale);
    let inset = (12.0 * s).min(shown.width() * 0.12);
    let area = shown.shrink(inset);
    let clip = p.clip_rect().intersect(area);
    if !clip.is_positive() {
        return;
    }
    let ink = SpPalette::HIGH_EMPHASIS;
    let mut job = LayoutJob::simple(title.to_owned(), w::font_bold(18.0 * s), ink, area.width());
    job.wrap.max_rows = 2;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('\u{2026}');
    job.halign = egui::Align::Center;
    let galley = p.layout_job(job);
    let pos = pos2(area.center().x, area.center().y - 0.5 * galley.size().y);
    p.with_clip_rect(clip).galley(pos, galley, ink);
}

/// Paint minimal `16px` bottom-right status badges using 100% pure vector geometry.
fn paint_capsule_vector_badges(p: &Painter, shown: Rect, item: &LibraryCapsuleItem, s: f32) {
    if !primitives::rect_is_finite(shown) {
        return;
    }
    let badge_d = (16.0 * s).min(shown.width() * 0.22).max(10.0);
    let badge_r = badge_d * 0.5;
    let margin = 8.0 * s;
    let badge_gap = 5.0 * s;
    let cy = shown.bottom() - margin - badge_r;
    let mut cx = shown.right() - margin - badge_r;
    let pill_bg = Color32::from_rgba_unmultiplied(6, 10, 14, 215);
    let stroke_w = (1.5 * s).clamp(1.2, 2.5);

    // 1. Rightmost badge: Steam Deck compatibility vector badge (games only).
    if !item.soundtrack && item.deck_badge != CapsuleDeckBadge::None {
        match item.deck_badge {
            CapsuleDeckBadge::Verified => {
                p.circle_filled(pos2(cx, cy), badge_r, SpPalette::PLAY_GREEN);
                let c = pos2(cx, cy);
                let p1 = pos2(c.x - badge_r * 0.44, c.y + badge_r * 0.04);
                let p2 = pos2(c.x - badge_r * 0.12, c.y + badge_r * 0.36);
                let p3 = pos2(c.x + badge_r * 0.46, c.y - badge_r * 0.32);
                let st = Stroke::new(stroke_w, SpPalette::FOCUS_INK);
                p.line_segment([p1, p2], st);
                p.line_segment([p2, p3], st);
            }
            CapsuleDeckBadge::Playable => {
                p.circle_filled(pos2(cx, cy), badge_r, SpPalette::AMBER);
                p.circle_filled(
                    pos2(cx, cy - badge_r * 0.34),
                    (badge_r * 0.15).max(1.1),
                    SpPalette::FOCUS_INK,
                );
                p.line_segment(
                    [
                        pos2(cx, cy - badge_r * 0.04),
                        pos2(cx, cy + badge_r * 0.42),
                    ],
                    Stroke::new(stroke_w, SpPalette::FOCUS_INK),
                );
            }
            CapsuleDeckBadge::Unsupported => {
                p.circle_filled(pos2(cx, cy), badge_r, SpPalette::GREYNEUTRAL_10);
                p.circle_stroke(
                    pos2(cx, cy),
                    badge_r * 0.52,
                    Stroke::new(stroke_w, SpPalette::FOCUS_INK),
                );
                p.line_segment(
                    [
                        pos2(cx - badge_r * 0.36, cy + badge_r * 0.36),
                        pos2(cx + badge_r * 0.36, cy - badge_r * 0.36),
                    ],
                    Stroke::new(stroke_w, SpPalette::FOCUS_INK),
                );
            }
            CapsuleDeckBadge::None => {}
        }
        cx -= badge_d + badge_gap;
    }

    // 2. Status indicator: Running > Update Pending > Installed > Soundtrack note (all pure vectors).
    if item.running {
        p.circle_filled(pos2(cx, cy), badge_r, pill_bg);
        let tri = vec![
            pos2(cx - badge_r * 0.28, cy - badge_r * 0.42),
            pos2(cx - badge_r * 0.28, cy + badge_r * 0.42),
            pos2(cx + badge_r * 0.44, cy),
        ];
        p.add(Shape::convex_polygon(tri, SpPalette::PLAY_GREEN, Stroke::NONE));
    } else if item.update_pending {
        p.circle_filled(pos2(cx, cy), badge_r, pill_bg);
        let st = Stroke::new(stroke_w, SpPalette::BLUE_8);
        p.line_segment([pos2(cx, cy - badge_r * 0.44), pos2(cx, cy + badge_r * 0.34)], st);
        p.line_segment(
            [pos2(cx - badge_r * 0.32, cy + badge_r * 0.08), pos2(cx, cy + badge_r * 0.40)],
            st,
        );
        p.line_segment(
            [pos2(cx + badge_r * 0.32, cy + badge_r * 0.08), pos2(cx, cy + badge_r * 0.40)],
            st,
        );
    } else if item.soundtrack {
        p.circle_filled(pos2(cx, cy), badge_r, pill_bg);
        let note_col = if item.installed {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::GREYNEUTRAL_11
        };
        let st = Stroke::new(stroke_w, note_col);
        p.circle_filled(
            pos2(cx - badge_r * 0.16, cy + badge_r * 0.28),
            (badge_r * 0.22).max(1.4),
            note_col,
        );
        p.line_segment(
            [pos2(cx + badge_r * 0.02, cy + badge_r * 0.24), pos2(cx + badge_r * 0.02, cy - badge_r * 0.40)],
            st,
        );
        p.line_segment(
            [pos2(cx + badge_r * 0.02, cy - badge_r * 0.40), pos2(cx + badge_r * 0.40, cy - badge_r * 0.22)],
            st,
        );
    } else if item.installed {
        p.circle_filled(pos2(cx, cy), badge_r, pill_bg);
        p.circle_filled(pos2(cx, cy), badge_r * 0.36, SpPalette::HIGH_EMPHASIS);
    }
}

// ---------- Collections 2×2 Collage Grid & Drilled-In Breadcrumb ----------

#[allow(clippy::too_many_arguments)]
fn draw_collection_breadcrumb(
    bp: &mut BigPicture,
    ui: &Ui,
    left: f32,
    top: f32,
    width: f32,
    clip: Rect,
    name: &str,
    count: usize,
    s: f32,
) -> (f32, Option<LibraryAction>) {
    let row_h = paint::row_height(44.0, s);
    let back_label = t!("Back");
    let back_w = (paint::text_width(ui.painter(), back_label, w::font_semibold(14.0 * s)) + 52.0 * s)
        .max(96.0 * s);
    let back_rect = Rect::from_min_size(pos2(left, top), vec2(back_w, row_h));
    let hit = primitives::sp_button(
        ui,
        &mut bp.focus,
        Id::unique("bp-steam-lib-collection-back"),
        back_rect,
        clip,
        Some(icons::CARET_LEFT),
        back_label,
        SpButtonKind::Neutral,
        None,
        s,
    );

    let title_x = back_rect.right() + 16.0 * s;
    let title_max_w = (left + width - title_x).max(1.0);
    let heading = format!("{}  ({count})", name.to_uppercase());
    paint::line(
        ui.painter(),
        pos2(title_x, back_rect.center().y),
        Align2::LEFT_CENTER,
        &heading,
        w::font_bold(SpTypography::PAGE_TITLE * s),
        SpPalette::HIGH_EMPHASIS,
        title_max_w,
    );

    let action = hit.activated.then_some(LibraryAction::ExitCollection);
    (back_rect.bottom() + 16.0 * s, action)
}

#[allow(clippy::too_many_arguments)]
fn draw_collections_grid(
    bp: &mut BigPicture,
    ui: &Ui,
    left: f32,
    mut y: f32,
    width: f32,
    clip: Rect,
    model: &LibraryModel,
    reduced_motion: bool,
    s: f32,
) -> (f32, Option<LibraryAction>) {
    let mut action = None;

    if model.can_manage_local_collections {
        let label = t!("Local collections");
        let btn_w = (paint::text_width(ui.painter(), label, w::font_semibold(14.0 * s)) + 56.0 * s)
            .max(180.0 * s)
            .min(width);
        let btn_h = paint::row_height(44.0, s);
        let btn_rect = Rect::from_min_size(pos2(left, y), vec2(btn_w, btn_h));
        let hit = primitives::sp_button(
            ui,
            &mut bp.focus,
            Id::unique("bp-steam-lib-manage-local-collections"),
            btn_rect,
            clip,
            Some(icons::TAG),
            label,
            SpButtonKind::Neutral,
            None,
            s,
        );
        if hit.activated {
            action = Some(LibraryAction::OpenLocalCollectionsManager);
        }
        y = btn_rect.bottom() + 14.0 * s;
    }

    if model.collections.is_empty() {
        let (bottom, empty_action) = draw_empty_state(bp, ui, left, y, width, clip, model, s);
        return (bottom, action.or(empty_action));
    }

    let gap = 16.0 * s;
    let target_w = 280.0 * s;
    let cols = (((width + gap) / (target_w + gap)).floor() as usize).clamp(1, 5);
    let card_w = ((width - gap * (cols.saturating_sub(1) as f32)) / cols as f32).max(160.0 * s);
    let collage_h = (card_w * 0.68).max(120.0 * s);
    let meta_h = 56.0 * s;
    let card_h = collage_h + meta_h;
    let row_h = card_h + gap;
    let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);

    if !model.search_open {
        bp.preferred = Some(collection_card_id(&model.collections[0].key));
    }

    let mut cells: Vec<(usize, Rect, Hit)> = Vec::with_capacity(model.collections.len());
    for (idx, col_card) in model.collections.iter().enumerate() {
        let row = idx / cols;
        let col = idx % cols;
        let rect = Rect::from_min_size(
            pos2(left + col as f32 * (card_w + gap), y + row as f32 * row_h),
            vec2(card_w, card_h),
        );
        let id = collection_card_id(&col_card.key);
        let hit = bp.focus.item(ui, id, rect, clip, Place::Page);
        if hit.activated && action.is_none() {
            action = Some(LibraryAction::OpenCollection(
                col_card.key.clone(),
                col_card.name.clone(),
            ));
        }
        if rect.bottom() + row_h > clip.top() && rect.top() - row_h < clip.bottom() {
            cells.push((idx, rect, hit));
        }
    }

    // Two-pass collage paint so the focused collection card elevates cleanly above neighbors.
    let mut focused_idx = None;
    for (entry_idx, &(col_idx, rect, ref hit)) in cells.iter().enumerate() {
        if hit.focused {
            focused_idx = Some(entry_idx);
            continue;
        }
        let card = &model.collections[col_idx];
        paint_collection_collage_card(ui, rect, card, hit, collage_h / card_h, cr, reduced_motion, s);
    }
    if let Some(entry_idx) = focused_idx {
        let (col_idx, rect, ref hit) = cells[entry_idx];
        let card = &model.collections[col_idx];
        let shown = paint_collection_collage_card(
            ui,
            rect,
            card,
            hit,
            collage_h / card_h,
            cr,
            reduced_motion,
            s,
        );
        bp.focus.ring_around(shown, SpMetrics::RADIUS_SM * s);
    }

    let rows = model.collections.len().div_ceil(cols);
    (y + rows as f32 * row_h, action)
}

#[allow(clippy::too_many_arguments)]
fn paint_collection_collage_card(
    ui: &Ui,
    rect: Rect,
    card: &LibraryCollectionCard,
    hit: &Hit,
    collage_ratio: f32,
    cr: CornerRadius,
    reduced_motion: bool,
    s: f32,
) -> Rect {
    let shown = primitives::sp_capsule_card_rect(rect, hit.glow, reduced_motion);
    if !primitives::rect_is_finite(shown) {
        return shown;
    }

    let surface = if hit.focused {
        SpPalette::GREYNEUTRAL_7
    } else {
        SpPalette::GREYNEUTRAL_6
    };
    ui.painter().rect_filled(shown, cr, surface);

    // Top 2×2 cover collage mosaic (up to 4 apps).
    let mosaic_h = (shown.height() * collage_ratio).max(1.0);
    let mosaic_rect = Rect::from_min_size(shown.min, vec2(shown.width(), mosaic_h));
    let cell_gap = (2.0 * s).max(1.0);
    let cell_w = ((mosaic_rect.width() - cell_gap) * 0.5).max(1.0);
    let cell_h = ((mosaic_rect.height() - cell_gap) * 0.5).max(1.0);
    for slot in 0..4usize {
        let sr = slot / 2;
        let sc = slot % 2;
        let cell = Rect::from_min_size(
            pos2(
                mosaic_rect.left() + sc as f32 * (cell_w + cell_gap),
                mosaic_rect.top() + sr as f32 * (cell_h + cell_gap),
            ),
            vec2(cell_w, cell_h),
        );
        let painted = if let Some(&app_id) = card.collage_apps.get(slot)
            && app_id != 0
        {
            let header_u = art::header(app_id);
            let cap_u = art::capsule(app_id);
            w::paint_cover_first(ui, cell, &[header_u.as_str(), cap_u.as_str()], CornerRadius::ZERO)
        } else {
            false
        };
        if !painted {
            let p = ui.painter();
            p.rect_filled(cell, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_3);
            w::gradient(p, cell, SpPalette::GREYNEUTRAL_5, SpPalette::GREYNEUTRAL_2, false);
        }
    }

    // Bottom collection metadata band (strictly outside any game capsule).
    let p = ui.painter();
    let pad_x = 12.0 * s;
    let count_str = card.count.to_string();
    let count_font = w::font_bold(SpTypography::ACTIVITY_META * s);
    let count_w = paint::text_width(p, &count_str, count_font.clone());

    let title_y = mosaic_rect.bottom() + 10.0 * s;
    let title_max_w = (shown.width() - pad_x * 2.0 - count_w - 8.0 * s).max(1.0);
    paint::line(
        p,
        pos2(shown.left() + pad_x, title_y),
        Align2::LEFT_TOP,
        &card.name,
        w::font_semibold(SpTypography::FIELD_LABEL * s),
        SpPalette::HIGH_EMPHASIS,
        title_max_w,
    );
    paint::line(
        p,
        pos2(shown.right() - pad_x, title_y + 1.0 * s),
        Align2::RIGHT_TOP,
        &count_str,
        count_font,
        SpPalette::GREYNEUTRAL_11,
        count_w + 4.0 * s,
    );

    let origin_label = if card.read_only_steam {
        t!("Read-only")
    } else {
        match &card.key {
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            CollectionKey::LocalGroup(_) => t!("Local"),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            CollectionKey::Dynamic(_) => t!("Read-only"),
            CollectionKey::SteamTag(_) => t!("Read-only"),
        }
    };
    paint::line(
        p,
        pos2(shown.left() + pad_x, mosaic_rect.bottom() + 33.0 * s),
        Align2::LEFT_TOP,
        origin_label,
        w::font(SpTypography::FIELD_DESC * s),
        SpPalette::LABEL_SUBTEXT,
        (shown.width() - pad_x * 2.0).max(1.0),
    );

    p.rect_stroke(
        shown,
        cr,
        Stroke::new((1.0 * s).max(1.0), SpPalette::GREYNEUTRAL_8.gamma_multiply(0.75)),
        StrokeKind::Inside,
    );
    shown
}

// ---------- Non-Steam 2:3 Custom-Cover Grid ----------

fn resolve_shortcut_cover_url(raw: Option<&str>) -> Option<String> {
    let path = raw?.trim();
    if path.is_empty() {
        return None;
    }
    if path.starts_with("file://") || path.starts_with("http://") || path.starts_with("https://") {
        Some(path.to_owned())
    } else {
        local::shortcuts::resolve_cover_url(Some(path))
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_non_steam_grid(
    bp: &mut BigPicture,
    ui: &Ui,
    left: f32,
    mut y: f32,
    width: f32,
    clip: Rect,
    input: &LibraryDrawInput<'_>,
    metrics: &LibraryGridMetrics,
    model: &LibraryModel,
    s: f32,
) -> (f32, Option<LibraryAction>) {
    let mut action = None;

    // Clean SteamOS `Import from Steam` CTA.
    let import_label = t!("Import from Steam");
    let import_w = (paint::text_width(ui.painter(), import_label, w::font_semibold(14.0 * s)) + 56.0 * s)
        .max(180.0 * s)
        .min(width);
    let import_h = paint::row_height(44.0, s);
    let import_rect = Rect::from_min_size(pos2(left, y), vec2(import_w, import_h));
    let import_hit = primitives::sp_button(
        ui,
        &mut bp.focus,
        Id::unique("bp-steam-lib-import-shortcuts"),
        import_rect,
        clip,
        Some(icons::DOWNLOAD),
        import_label,
        SpButtonKind::Neutral,
        None,
        s,
    );
    if import_hit.activated {
        action = Some(LibraryAction::OpenImportShortcuts);
    }
    y = import_rect.bottom() + 16.0 * s;

    if model.shortcuts.is_empty() {
        let (bottom, empty_action) = draw_empty_state(bp, ui, left, y, width, clip, model, s);
        return (bottom, action.or(empty_action));
    }

    let cols = metrics.cols;
    let gap = metrics.gap;
    let card_w = metrics.card_w;
    let card_h = metrics.card_h;
    let footer_h = 74.0 * s;
    let row_h = card_h + footer_h + gap;

    if !model.search_open {
        bp.preferred = Some(model.shortcuts[0].focus_id);
    }

    let mut visible_cards: Vec<(usize, Rect, Hit)> = Vec::new();
    for (idx, sc) in model.shortcuts.iter().enumerate() {
        let row = idx / cols;
        let col = idx % cols;
        let cell_x = left + col as f32 * (card_w + gap);
        let cell_y = y + row as f32 * row_h;
        let cover_rect = Rect::from_min_size(pos2(cell_x, cell_y), vec2(card_w, card_h));
        let hit = bp.focus.item(ui, sc.focus_id, cover_rect, clip, Place::Page);
        if let Some(resp) = &hit.response {
            resp.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &sc.name)
            });
        }
        if hit.activated && action.is_none() {
            action = Some(LibraryAction::LaunchShortcut(sc.index));
        }

        if cell_y + row_h > clip.top() && cell_y - row_h < clip.bottom() {
            visible_cards.push((idx, cover_rect, hit));

            // Strictly BELOW the 2:3 cover rect: shortcut title + compact cover actions.
            let label_y = cover_rect.bottom() + 8.0 * s;
            paint::line(
                ui.painter(),
                pos2(cover_rect.left(), label_y),
                Align2::LEFT_TOP,
                &sc.name,
                w::font_semibold(SpTypography::ACTIVITY_META * s),
                SpPalette::HIGH_EMPHASIS,
                card_w,
            );

            let btn_y = label_y + 22.0 * s;
            let btn_h = paint::row_height(44.0, s).min(44.0 * s);
            let cover_label = if sc.has_custom_cover {
                t!("Change cover")
            } else {
                t!("Custom cover")
            };
            let clear_w = if sc.has_custom_cover {
                (card_w * 0.36).max(52.0 * s)
            } else {
                0.0
            };
            let cover_w = if sc.has_custom_cover {
                (card_w - clear_w - 6.0 * s).max(48.0 * s)
            } else {
                card_w
            };
            let cover_btn_rect = Rect::from_min_size(pos2(cell_x, btn_y), vec2(cover_w, btn_h));
            let cover_hit = primitives::sp_button(
                ui,
                &mut bp.focus,
                Id::unique(("bp-steam-lib-shortcut-cover", sc.index)),
                cover_btn_rect,
                clip,
                None,
                cover_label,
                SpButtonKind::Neutral,
                None,
                s,
            );
            if cover_hit.activated && action.is_none() {
                action = Some(LibraryAction::SetShortcutCover(sc.index));
            }

            if sc.has_custom_cover {
                let clear_rect = Rect::from_min_size(
                    pos2(cover_btn_rect.right() + 6.0 * s, btn_y),
                    vec2(clear_w, btn_h),
                );
                let clear_hit = primitives::sp_button(
                    ui,
                    &mut bp.focus,
                    Id::unique(("bp-steam-lib-shortcut-clear", sc.index)),
                    clear_rect,
                    clip,
                    None,
                    t!("Clear"),
                    SpButtonKind::Neutral,
                    None,
                    s,
                );
                if clear_hit.activated && action.is_none() {
                    action = Some(LibraryAction::ClearShortcutCover(sc.index));
                }
            }
        }
    }

    // Two-pass 2:3 cover card paint (ZERO Shape::Text inside any cover rect!).
    let mut focused_entry = None;
    for (entry_idx, &(sc_idx, cover_rect, ref hit)) in visible_cards.iter().enumerate() {
        if hit.focused {
            focused_entry = Some(entry_idx);
            continue;
        }
        let sc = &model.shortcuts[sc_idx];
        let resolved = resolve_shortcut_cover_url(sc.cover_path.as_deref());
        let urls: Vec<&str> = resolved.as_deref().into_iter().collect();
        let _ = primitives::sp_capsule_card(
            ui,
            cover_rect,
            &urls,
            hit,
            SpCapsuleStyle {
                glow_alpha: 0.0,
                sheen_e: 0.0,
                ring_sample: None,
            },
            s,
        );
    }

    if let Some(entry_idx) = focused_entry {
        let (sc_idx, cover_rect, ref hit) = visible_cards[entry_idx];
        let sc = &model.shortcuts[sc_idx];
        let resolved = resolve_shortcut_cover_url(sc.cover_path.as_deref());
        let urls: Vec<&str> = resolved.as_deref().into_iter().collect();
        let sheen_e = if input.reduced_motion {
            1.0
        } else {
            ((input.now - bp.focus.changed_at) as f32 / 0.55).clamp(0.0, 1.0)
        };
        let shown = primitives::sp_capsule_card(
            ui,
            cover_rect,
            &urls,
            hit,
            SpCapsuleStyle {
                glow_alpha: 0.35,
                sheen_e,
                ring_sample: None,
            },
            s,
        );
        bp.focus.ring_around(shown, SpMetrics::RADIUS_SM * s);
    }

    let rows = model.shortcuts.len().div_ceil(cols);
    (y + rows as f32 * row_h, action)
}

// ---------- Empty State ----------

#[allow(clippy::too_many_arguments)]
fn draw_empty_state(
    bp: &mut BigPicture,
    ui: &Ui,
    left: f32,
    top: f32,
    width: f32,
    clip: Rect,
    model: &LibraryModel,
    s: f32,
) -> (f32, Option<LibraryAction>) {
    let cx = left + width * 0.5;
    let icon_y = top + 96.0 * s;
    let p = ui.painter();
    p.text(
        pos2(cx, icon_y),
        Align2::CENTER_CENTER,
        icons::BOOKS,
        w::font(48.0 * s),
        SpPalette::GREYNEUTRAL_11,
    );

    let (title, subtitle) = if model.loading_library {
        (t!("Loading your library…"), "")
    } else if !model.search_query.trim().is_empty() {
        (t!("No matching games"), t!("Try clearing the search filter."))
    } else if model.active_filter_count > 0 {
        (t!("No matching games"), t!("Clear filters"))
    } else {
        (t!("No games here"), t!("Switch to All games to see everything you own."))
    };

    paint::line(
        p,
        pos2(cx, icon_y + 48.0 * s),
        Align2::CENTER_CENTER,
        title,
        w::font_bold(SpTypography::PAGE_TITLE * s),
        SpPalette::HIGH_EMPHASIS,
        (width - 48.0 * s).max(1.0),
    );
    if !subtitle.is_empty() {
        paint::line(
            p,
            pos2(cx, icon_y + 80.0 * s),
            Align2::CENTER_CENTER,
            subtitle,
            w::font(SpTypography::FIELD_LABEL * s),
            SpPalette::GREYNEUTRAL_11,
            (width - 64.0 * s).max(1.0),
        );
    }

    let mut action = None;
    let mut bottom = icon_y + 132.0 * s;
    if model.active_filter_count > 0 {
        let label = t!("Clear filters");
        let btn_w = (paint::text_width(p, label, w::font_semibold(15.0 * s)) + 52.0 * s)
            .max(168.0 * s)
            .min(width);
        let btn_h = paint::row_height(44.0, s);
        let btn_rect = Rect::from_center_size(pos2(cx, icon_y + 132.0 * s), vec2(btn_w, btn_h));
        let hit = primitives::sp_button(
            ui,
            &mut bp.focus,
            Id::unique("bp-steam-lib-empty-clear-filters"),
            btn_rect,
            clip,
            Some(icons::X),
            label,
            SpButtonKind::Neutral,
            None,
            s,
        );
        if hit.activated {
            action = Some(LibraryAction::ClearFilters);
        }
        bottom = btn_rect.bottom() + 24.0 * s;
    }

    (bottom, action)
}

// ---------- 348px Right Slide-Over Library Filter & Sort Drawer ----------

/// Authoritative SteamOS `348px` Right Slide-Over Library Filter & Sort Drawer renderer
/// (drawn inside `drawer_screen` above Library when `bp.library_filter_drawer.is_some()`).
/// Returns `(Option<LibraryAction>, close_drawer)`.
pub(crate) fn draw_filter_drawer(
    state: &mut LibraryFilterDrawerState,
    ui: &mut Ui,
    screen: Rect,
    scale: f32,
    now: f64,
    stick_delta: f32,
    model: &LibraryModel,
) -> (Option<LibraryAction>, bool) {
    if !primitives::rect_is_finite(screen) {
        return (None, false);
    }
    let s = primitives::sanitize_scale(scale);
    let header_h = chrome::header_height(screen, s);
    let bounds = Rect::from_min_max(
        pos2(screen.left(), (screen.top() + header_h).min(screen.bottom())),
        screen.max,
    );
    if !primitives::rect_is_finite(bounds) {
        return (None, false);
    }

    let drawer_w = (SpMetrics::LIBRARY_DRAWER_WIDTH * s).min(bounds.width() * 0.92);
    let reduced_motion = paint::is_reduced_motion_ctx(ui.ctx());
    let extent = if reduced_motion {
        1.0
    } else {
        let safe_now = if now.is_finite() { now } else { state.opened_at };
        let elapsed = (safe_now - state.opened_at).max(0.0) as f32;
        let dur = SpMotion::MAIN_MENU_SLIDE_SECS;
        if dur > 0.0 && elapsed < dur {
            ui.ctx().request_repaint();
            ease(elapsed / dur)
        } else {
            1.0
        }
    };

    let (panel, dismissed_outside) = primitives::sp_slide_drawer(
        ui,
        bounds,
        true,
        drawer_w,
        extent,
        SpPalette::GREYNEUTRAL_2,
        "bp-lib-filter-drawer",
        s,
    );

    let dir = state.dir.take();
    let press = std::mem::take(&mut state.press);
    state.focus.begin_drawer(ui, dir, press, |_| false, false);

    // Drawer header (`Library Filters` — zero `×` close button per SteamOS QAM/drawer spec).
    let drawer_header_h = 54.0 * s;
    let header_rect = Rect::from_min_size(panel.min, vec2(panel.width(), drawer_header_h));
    {
        let hp = ui.painter().with_clip_rect(panel.intersect(bounds));
        let pad_x = 16.0 * s;
        let title_str = t!("Library Filters").to_uppercase();
        paint::line(
            &hp,
            pos2(header_rect.left() + pad_x, header_rect.center().y),
            Align2::LEFT_CENTER,
            &title_str,
            w::font_bold(SpTypography::FIELD_LABEL * s),
            SpPalette::HIGH_EMPHASIS,
            (header_rect.width() - pad_x * 2.0 - 44.0 * s).max(1.0),
        );
        if model.active_filter_count > 0 {
            let count_txt = model.active_filter_count.to_string();
            paint::line(
                &hp,
                pos2(header_rect.right() - pad_x, header_rect.center().y),
                Align2::RIGHT_CENTER,
                &count_txt,
                w::font_bold(SpTypography::ACTIVITY_META * s),
                SpPalette::BLUE_8,
                36.0 * s,
            );
        }
        hp.hline(
            header_rect.x_range(),
            header_rect.bottom(),
            Stroke::new((1.0 * s).max(1.0), SpPalette::GREYNEUTRAL_8),
        );
    }

    let viewport = Rect::from_min_max(pos2(panel.left(), header_rect.bottom()), panel.max);
    let body_clip = viewport.intersect(bounds);
    let body_ui = menu::clipped_child(ui, viewport, body_clip);

    let scroll_pos = if state.scroll.pos.is_finite() {
        state.scroll.pos
    } else {
        0.0
    };
    let row_h = paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, s);
    let sec_h = 34.0 * s;
    let sec_gap = 12.0 * s;
    let start_y = viewport.top() - scroll_pos + 8.0 * s;
    let mut y = start_y;
    let mut action: Option<LibraryAction> = None;

    // 1. Compatibility & Controller section (`Field.Classic` flat toggles).
    let compat_hdr = Rect::from_min_size(pos2(viewport.left(), y), vec2(viewport.width(), sec_h));
    primitives::sp_section_header(body_ui.painter(), compat_hdr, t!("Compatibility"), s);
    y = compat_hdr.bottom();

    let verified_enabled = matches!(model.deck_filter, DeckFilter::Verified);
    let playable_enabled = matches!(model.deck_filter, DeckFilter::PlayableOrVerified);

    let r_verified = Rect::from_min_size(pos2(viewport.left(), y), vec2(viewport.width(), row_h));
    if primitives::sp_row_toggle(
        &body_ui,
        &mut state.focus,
        drawer_deck_verified_id(),
        r_verified,
        body_clip,
        t!("Deck Verified"),
        None,
        verified_enabled,
        s,
    )
    .activated
    {
        action = Some(LibraryAction::ToggleDeckFilter(DeckFilter::Verified));
    }
    y = r_verified.bottom();

    let r_playable = Rect::from_min_size(pos2(viewport.left(), y), vec2(viewport.width(), row_h));
    if primitives::sp_row_toggle(
        &body_ui,
        &mut state.focus,
        drawer_deck_playable_id(),
        r_playable,
        body_clip,
        t!("Deck Playable"),
        None,
        playable_enabled,
        s,
    )
    .activated
        && action.is_none()
    {
        action = Some(LibraryAction::ToggleDeckFilter(DeckFilter::PlayableOrVerified));
    }
    y = r_playable.bottom();

    let r_ctrl = Rect::from_min_size(pos2(viewport.left(), y), vec2(viewport.width(), row_h));
    if primitives::sp_row_toggle(
        &body_ui,
        &mut state.focus,
        drawer_controller_full_id(),
        r_ctrl,
        body_clip,
        t!("Full controller support"),
        None,
        model.controller_full_only,
        s,
    )
    .activated
        && action.is_none()
    {
        action = Some(LibraryAction::ToggleControllerFull);
    }
    y = r_ctrl.bottom() + sec_gap;

    // 2. Install Scope section (`All` / `Installed locally` / `Not installed`).
    let scope_hdr = Rect::from_min_size(pos2(viewport.left(), y), vec2(viewport.width(), sec_h));
    primitives::sp_section_header(body_ui.painter(), scope_hdr, t!("Install location"), s);
    y = scope_hdr.bottom();

    for scope in InstallScope::ALL {
        if scope == InstallScope::InstalledRemote && model.install_scope != scope {
            continue;
        }
        let row_rect = Rect::from_min_size(pos2(viewport.left(), y), vec2(viewport.width(), row_h));
        let selected = model.install_scope == scope;
        if primitives::sp_row_action(
            &body_ui,
            &mut state.focus,
            drawer_scope_id(scope),
            row_rect,
            body_clip,
            scope.localized_label(),
            None,
            selected.then_some(icons::CHECK),
            false,
            s,
        )
        .activated
            && action.is_none()
        {
            action = Some(LibraryAction::SetInstallScope(scope));
        }
        y = row_rect.bottom();
    }
    y += sec_gap;

    // 3. Sort By section (all 6 `LibrarySortMode` variants).
    let sort_hdr = Rect::from_min_size(pos2(viewport.left(), y), vec2(viewport.width(), sec_h));
    primitives::sp_section_header(body_ui.painter(), sort_hdr, t!("Sort by"), s);
    y = sort_hdr.bottom();

    for mode in LibrarySortMode::ALL {
        let row_rect = Rect::from_min_size(pos2(viewport.left(), y), vec2(viewport.width(), row_h));
        let selected = model.sort_mode == mode;
        if primitives::sp_row_action(
            &body_ui,
            &mut state.focus,
            drawer_sort_id(mode),
            row_rect,
            body_clip,
            mode.localized_label(),
            None,
            selected.then_some(icons::CHECK),
            false,
            s,
        )
        .activated
            && action.is_none()
        {
            action = Some(LibraryAction::SetSort(mode));
        }
        y = row_rect.bottom();
    }
    y += sec_gap;

    // 4. Optional Tags section (top available tags).
    if !model.available_tags.is_empty() {
        let tags_hdr = Rect::from_min_size(pos2(viewport.left(), y), vec2(viewport.width(), sec_h));
        primitives::sp_section_header(body_ui.painter(), tags_hdr, t!("Tags"), s);
        y = tags_hdr.bottom();

        for tag in model.available_tags.iter().take(MAX_VISIBLE_DRAWER_TAGS) {
            let row_rect = Rect::from_min_size(pos2(viewport.left(), y), vec2(viewport.width(), row_h));
            let selected = model
                .selected_tag
                .as_deref()
                .is_some_and(|sel| sel.eq_ignore_ascii_case(tag));
            if primitives::sp_row_action(
                &body_ui,
                &mut state.focus,
                drawer_tag_id(tag),
                row_rect,
                body_clip,
                tag,
                None,
                selected.then_some(icons::CHECK),
                false,
                s,
            )
            .activated
                && action.is_none()
            {
                action = Some(LibraryAction::ToggleTag(if selected {
                    None
                } else {
                    Some(tag.clone())
                }));
            }
            y = row_rect.bottom();
        }
        y += sec_gap;
    }

    // 5. Clear Filters action row.
    let clear_rect = Rect::from_min_size(pos2(viewport.left(), y), vec2(viewport.width(), row_h));
    let clear_badge = (model.active_filter_count > 0).then(|| model.active_filter_count.to_string());
    if primitives::sp_row_action(
        &body_ui,
        &mut state.focus,
        drawer_clear_filters_id(),
        clear_rect,
        body_clip,
        t!("Clear filters"),
        None,
        clear_badge.as_deref(),
        false,
        s,
    )
    .activated
        && action.is_none()
    {
        action = Some(LibraryAction::ClearFilters);
    }
    y = clear_rect.bottom() + 16.0 * s;

    let content_h = (y - start_y).max(0.0);
    primitives::sp_scroll_fades(
        body_ui.painter(),
        viewport,
        scroll_pos,
        content_h,
        SpPalette::GREYNEUTRAL_2,
        s,
    );

    let first = drawer_deck_verified_id();
    state.focus.end(&[first], first);
    let safe_stick = if stick_delta.is_finite() {
        stick_delta
    } else {
        0.0
    };
    menu::scroll_body(
        &body_ui,
        &state.focus,
        &mut state.scroll,
        viewport,
        content_h,
        safe_stick,
        true,
    );

    (action, dismissed_outside)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::super::remote_play;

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


    #[derive(Clone, Copy)]
    enum FixtureArt { Ready, Missing, PendingThenReady }

    struct LibraryFixtureCovers {
        textures: std::collections::HashMap<String, FixtureArt>,
        texture: egui::load::SizedTexture,
        waiting_ready: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl egui::load::TextureLoader for LibraryFixtureCovers {
        fn id(&self) -> &str { "aurora_library_cover_fixture" }

        fn load(
            &self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: egui::load::SizeHint,
        ) -> egui::load::TextureLoadResult {
            use egui::load::{LoadError, TexturePoll};
            use std::sync::atomic::Ordering;
            let url = w::parse_sized(uri).map_or(uri, |(url, ..)| url);
            match self.textures.get(url).copied() {
                Some(FixtureArt::PendingThenReady) if !self.waiting_ready.load(Ordering::Relaxed) => {
                    Ok(TexturePoll::Pending { size: None })
                }
                Some(FixtureArt::Ready | FixtureArt::PendingThenReady) => {
                    Ok(TexturePoll::Ready { texture: self.texture.clone() })
                }
                Some(FixtureArt::Missing) => Err(LoadError::Loading("HTTP 404 fixture".into())),
                None => Err(LoadError::NotSupported),
            }
        }

        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }

    fn install_fixture_covers(
        ctx: &egui::Context, cards: &[(AppId, FixtureArt, FixtureArt)],
    ) -> (egui::TextureHandle, std::sync::Arc<std::sync::atomic::AtomicBool>) {
        let texture = ctx.load_texture(
            "Library anonymous cover fixture",
            egui::ColorImage::filled([2, 3], Color32::from_rgb(115, 82, 42)),
            egui::TextureOptions::LINEAR,
        );
        let waiting_ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let textures = cards.iter().flat_map(|&(app, cover, alternate)| [
            (art::capsule(app), cover), (art::header(app), alternate),
        ]).collect();
        ctx.add_texture_loader(std::sync::Arc::new(LibraryFixtureCovers {
            textures, texture: egui::load::SizedTexture::from_handle(&texture), waiting_ready: waiting_ready.clone(),
        }));
        (texture, waiting_ready)
    }

    #[test]
    fn steam_library_missing_cover_names_disappear_when_art_paints_and_second_card_refocuses() {
        use super::super::super::{Page, Tab};
        use std::sync::atomic::Ordering;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = screen;
        let theme = Theme::default();
        let mut model = sample_model(LibraryTab::AllGames);
        let alpha = 4_171_231;
        let beta = 4_171_232;
        let ready = 4_171_233;
        let alternate = 4_171_234;
        let long = 4_171_235;
        let titles = ["First Anonymous Game", "Second Anonymous Game", "Visible Cover", "Header Cover"];
        let long_title = format!("Long title: {}", "WWWW".repeat(48));
        model.games = [alpha, beta, ready, alternate, long].into_iter().enumerate().map(|(idx, app_id)| {
            LibraryCapsuleItem {
                app_id, focus_id: Id::unique(("bp-lib", app_id)),
                title: titles.get(idx).map_or_else(|| long_title.clone(), |title| (*title).to_owned()),
                installed: false, update_pending: false, running: false, soundtrack: false,
                deck_badge: CapsuleDeckBadge::None,
            }
        }).collect();
        let (texture, waiting) = install_fixture_covers(&ctx, &[
            (alpha, FixtureArt::Missing, FixtureArt::Missing),
            (beta, FixtureArt::PendingThenReady, FixtureArt::Ready),
            (ready, FixtureArt::Ready, FixtureArt::Missing),
            (alternate, FixtureArt::Missing, FixtureArt::Ready),
            (long, FixtureArt::Missing, FixtureArt::Missing),
        ]);
        let metrics = compute_library_grid_metrics(view, 1.0);
        let left = view.left() + metrics.gutter;
        let top = 128.0;
        let width = view.width() - 2.0 * metrics.gutter;
        let card = |idx: usize| Rect::from_min_size(
            pos2(left + (idx % metrics.cols) as f32 * (metrics.card_w + metrics.gap),
                top + (idx / metrics.cols) as f32 * (metrics.card_h + metrics.gap)),
            vec2(metrics.card_w, metrics.card_h),
        );
        let frame = |bp: &mut BigPicture, dir: Option<Dir>, activate: bool| {
            let mut action = None;
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.begin(ui, dir, activate);
                let (_, next) = draw_capsule_grid(bp, ui, left, top, width, view,
                    &base_draw_input(view, &theme), &metrics, &model, 1.0);
                action = next;
            });
            output.textures_delta.clear();
            (flatten_clipped_shapes(&output.shapes), action)
        };
        let named = |shapes: &[Shape], title: &str, idx| {
            shapes.iter().any(|shape| matches!(shape, Shape::Text(t)
                if t.galley.text() == title && card(idx).contains(t.pos)
                    && (t.pos.x - card(idx).center().x).abs() < 0.01))
        };
        let covered = |shapes: &[Shape], idx| {
            shapes.iter().any(|shape| shape.texture_id() == texture.id()
                && shape.visual_bounding_rect().intersects(card(idx)))
        };

        let mut bp = BigPicture::default();
        bp.tab = Tab::Library;
        bp.stack.clear();
        bp.focus.current = Some(model.games[0].focus_id);
        let (initial, _) = frame(&mut bp, None, false);
        assert!(named(&initial, titles[0], 0) && named(&initial, titles[1], 1));
        assert!(!covered(&initial, 0) && !covered(&initial, 1), "pending must not fetch the header early");
        assert!(covered(&initial, 2) && covered(&initial, 3));
        assert!(!named(&initial, titles[2], 2) && !named(&initial, titles[3], 3));
        assert!(initial.iter().any(|shape| matches!(shape, Shape::Text(t)
            if card(4).contains(t.pos) && t.galley.elided && t.galley.rows.len() <= 2
                && card(4).contains(t.galley.rect.translate(t.pos.to_vec2()).min)
                && card(4).contains(t.galley.rect.translate(t.pos.to_vec2()).max))));

        let (second_frame, _) = frame(&mut bp, Some(Dir::Right), false);
        assert_eq!(bp.focus.current, Some(model.games[1].focus_id));
        assert!(named(&second_frame, titles[1], 1));
        let (_, action) = frame(&mut bp, None, true);
        assert!(matches!(action, Some(LibraryAction::OpenGame(id)) if id == beta));
        // The existing host maps that typed action to this navigation entry.
        bp.open(Page::Game(beta), 2.0);
        assert_eq!(bp.page(), Page::Game(beta));
        bp.back(3.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Library));
        assert_eq!(bp.focus.current, Some(model.games[1].focus_id));
        let (returned, _) = frame(&mut bp, None, false);
        assert!(named(&returned, titles[1], 1));

        waiting.store(true, Ordering::Relaxed);
        let (loaded, _) = frame(&mut bp, None, false);
        assert!(covered(&loaded, 1));
        assert!(!named(&loaded, titles[1], 1) && named(&loaded, titles[0], 0));
        assert_eq!(bp.focus.current, Some(model.games[1].focus_id));
    }

    fn multirow_fixture(view: Rect) -> (LibraryModel, usize, f32) {
        let mut model = sample_model(LibraryTab::AllGames);
        let m = compute_library_grid_metrics(view, 1.0);
        model.games = (0..m.cols * 11).map(|idx| {
            let app_id = 4_182_000 + idx as AppId;
            LibraryCapsuleItem {
                app_id, focus_id: Id::unique(("bp-lib", app_id)),
                title: format!("Anonymous multirow game {idx}"),
                installed: false, update_pending: false, running: false, soundtrack: false,
                deck_badge: CapsuleDeckBadge::None,
            }
        }).collect();
        model.counts.all_games = model.games.len();
        (model, m.cols, m.card_h + m.gap)
    }

    fn multirow_frame(
        ctx: &egui::Context, bp: &mut BigPicture, screen: Rect, view: Rect,
        model: &LibraryModel, activate: bool,
    ) -> (f32, f32, Option<LibraryAction>) {
        let (pos, height, action, _) = multirow_frame_with_scroll(ctx, bp, screen, view, model, activate, 0.0, None);
        (pos, height, action)
    }

    #[allow(clippy::too_many_arguments)]
    fn multirow_frame_with_scroll(
        ctx: &egui::Context, bp: &mut BigPicture, screen: Rect, view: Rect,
        model: &LibraryModel, activate: bool, stick: f32, inject_wheel: Option<f32>,
    ) -> (f32, f32, Option<LibraryAction>, f32) {
        let theme = Theme::default();
        let saved = bp.scroller("page").pos;
        let mut result = (saved, 0.0, None, 0.0);
        let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        if let Some(delta) = inject_wheel {
            raw.events.push(egui::Event::PointerMoved(view.center()));
            raw.events.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, delta),
                modifiers: egui::Modifiers::NONE, phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
            });
        }
        let mut output = ctx.run_ui(raw, |ui| {
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(view));
            child.set_clip_rect(view);
            bp.preferred = None;
            bp.focus.begin(&child, None, activate);
            let mut input = base_draw_input(view, &theme);
            input.top -= saved;
            input.stick_scroll = stick;
            let (height, action) = draw_inner(bp, &child, input, model);
            // Same pure Scroller/Focus boundaries as BigPicture::frame.
            // Egui supplies deterministic predicted time; no compositor is involved.
            let wheel = if child.rect_contains_pointer(view) { child.input(|i| i.smooth_scroll_delta.y) } else { 0.0 };
            let moved = bp.focus.moved;
            let focused = bp.focus.focused();
            let sc = bp.scroller("page");
            sc.target += stick - wheel;
            if let (true, Some((rect, Place::Page))) = (moved, focused) {
                let y = rect.top() - view.top() + sc.pos;
                sc.reveal(y, y + rect.height(), view.height(), view.height() * 0.2);
                if sc.target < view.height() * 0.35 { sc.target = 0.0; }
            }
            sc.clamp(height, view.height());
            sc.step(&child);
            let first: Vec<Id> = bp.preferred.into_iter().collect();
            bp.focus.end(&first, LibraryTab::AllGames.id());
            result = (saved, height, action, wheel);
        });
        output.textures_delta.clear();
        result
    }

    #[test]
    fn steam_library_multirow_settled_return_starts_at_saved_offset_and_app_focus() {
        use super::super::super::{Page, Tab};
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let (model, cols, stride) = multirow_fixture(view);
        let cards = model.games.iter().map(|item| (item.app_id, FixtureArt::Missing, FixtureArt::Missing))
            .collect::<Vec<_>>();
        let (_cover, _) = install_fixture_covers(&ctx, &cards);
        let picked = &model.games[cols * 6 + 1];
        let mut bp = BigPicture::default();
        bp.tab = Tab::Library;
        bp.stack.clear();
        bp.focus.current = Some(picked.focus_id);
        let offset = stride * 6.0 + 18.0;
        {
            let sc = bp.scroller("page");
            sc.pos = offset;
            sc.target = offset;
        }
        let (before_pos, _, _) = multirow_frame(&ctx, &mut bp, screen, view, &model, false);
        let before_rect = bp.focus.focused().unwrap().0;
        assert!(before_rect.intersect(view).is_positive());
        let (_, _, action) = multirow_frame(&ctx, &mut bp, screen, view, &model, true);
        assert!(matches!(action, Some(LibraryAction::OpenGame(id)) if id == picked.app_id));
        // This is the live OpenGame dispatch's page transition.
        bp.open(Page::Game(picked.app_id), 2.0);
        assert_eq!(bp.page(), Page::Game(picked.app_id));
        bp.back(3.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Library));
        let (first_return_pos, _, _) = multirow_frame(&ctx, &mut bp, screen, view, &model, false);
        assert_eq!(first_return_pos, before_pos);
        assert_eq!(bp.focus.current, Some(picked.focus_id));
        assert_eq!(bp.focus.focused().unwrap().0, before_rect);
    }

    #[test]
    fn steam_library_multirow_empty_filter_drops_old_card_after_scroll_clamps() {
        use super::super::super::Tab;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let (mut model, cols, stride) = multirow_fixture(view);
        let old = model.games[cols * 6 + 1].focus_id;
        model.games.clear();
        model.active_filter_count = 1;
        let mut bp = BigPicture::default();
        bp.tab = Tab::Library;
        bp.stack.clear();
        bp.focus.current = Some(old);
        {
            let sc = bp.scroller("page");
            sc.pos = stride * 6.0;
            sc.target = sc.pos;
        }
        let (_, _, action) = multirow_frame(&ctx, &mut bp, screen, view, &model, false);
        assert!(action.is_none());
        assert_eq!(bp.scroller("page").pos, 0.0);
        assert!(!bp.focus.exists(old));
        let (after, _, action) = multirow_frame(&ctx, &mut bp, screen, view, &model, false);
        assert_eq!(after, 0.0);
        assert!(action.is_none());
        assert_ne!(bp.focus.current, Some(old));
        assert!(bp.focus.focused().is_some_and(|(rect, _)| rect.intersect(view).is_positive()));
    }

    #[test]
    fn steam_library_multirow_filter_never_leaves_retained_app_active_while_hidden() {
        use super::super::super::Tab;
        let ctx = egui::Context::default();
        paint::set_reduced_motion_ctx(&ctx, false);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let (mut model, cols, stride) = multirow_fixture(view);
        let cards = model.games.iter().map(|item| (item.app_id, FixtureArt::Missing, FixtureArt::Missing))
            .collect::<Vec<_>>();
        let (_cover, _) = install_fixture_covers(&ctx, &cards);
        let old_index = cols * 6 + 1;
        let retained_id = model.games[old_index].focus_id;
        let retained_app = model.games[old_index].app_id;
        let mut bp = BigPicture::default();
        bp.tab = Tab::Library;
        bp.stack.clear();
        bp.focus.current = Some(retained_id);
        {
            let sc = bp.scroller("page");
            sc.pos = stride * 6.0 + 18.0;
            sc.target = sc.pos;
        }
        let _ = multirow_frame(&ctx, &mut bp, screen, view, &model, false);
        assert!(bp.focus.focused().unwrap().0.intersect(view).is_positive());

        // A real facet result can keep the same AppId while removing all of
        // the earlier entries. Four-plus rows remain; clamp needn't reach 0.
        model.games.drain(..old_index);
        model.active_filter_count = 1;
        assert_eq!(model.games[0].focus_id, retained_id);
        let (_, _, stale_activation) = multirow_frame(&ctx, &mut bp, screen, view, &model, true);
        assert!(!matches!(stale_activation, Some(LibraryAction::OpenGame(_))),
            "first update must not replay A on the hidden game");
        // Run the real Scroller until it settles without replaying the A
        // captured by the structural update. Only a new A may activate.
        let mut settled = false;
        for _ in 0..90 {
            let (_, _, idle_action) = multirow_frame(&ctx, &mut bp, screen, view, &model, false);
            assert!(idle_action.is_none());
            let sc = bp.scroller("page");
            if (sc.target - sc.pos).abs() < 0.01 { settled = true; break; }
        }
        assert!(settled, "the retained card must not wait forever for a repaint");
        let (stable_offset, _, _) = multirow_frame(&ctx, &mut bp, screen, view, &model, false);
        assert_eq!(bp.focus.current, Some(retained_id));
        assert!(bp.focus.focused().unwrap().0.intersect(view).is_positive(),
            "retained game must scroll into view, offset={stable_offset}");
        let (_, _, visible_activation) = multirow_frame(&ctx, &mut bp, screen, view, &model, true);
        assert!(matches!(visible_activation, Some(LibraryAction::OpenGame(id)) if id == retained_app));

        // Intentionally scroll away from the selected item in the unchanged
        // model. A relocation repair cannot fight normal manual scrolling.
        let manual_offset = stride * 2.0;
        {
            let sc = bp.scroller("page");
            sc.pos = manual_offset;
            sc.target = manual_offset;
        }
        let _ = multirow_frame(&ctx, &mut bp, screen, view, &model, false);
        assert_eq!(bp.focus.current, Some(retained_id));
        assert!(!bp.focus.focused().unwrap().0.intersect(view).is_positive());
        assert!((bp.scroller("page").target - manual_offset).abs() < 0.01);
    }

    #[test]
    fn steam_library_multirow_filter_yields_to_real_wheel_and_right_stick_then_recovers() {
        use super::super::super::Tab;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let (mut model, cols, stride) = multirow_fixture(view);
        let cards = model.games.iter().map(|item| (item.app_id, FixtureArt::Missing, FixtureArt::Missing))
            .collect::<Vec<_>>();
        let (_cover, _) = install_fixture_covers(&ctx, &cards);
        let old_index = cols * 6 + 1;
        let retained = model.games[old_index].focus_id;
        let mut bp = BigPicture::default();
        bp.tab = Tab::Library;
        bp.stack.clear();
        bp.focus.current = Some(retained);
        {
            let sc = bp.scroller("page");
            sc.pos = stride * 6.0 + 18.0;
            sc.target = sc.pos;
        }
        let _ = multirow_frame(&ctx, &mut bp, screen, view, &model, false);
        assert!(bp.focus.focused().unwrap().0.intersect(view).is_positive());
        model.games.drain(..old_index);
        model.active_filter_count = 1;

        // Genuine egui pointer+scroll-wheel while the new grid repacks.
        // An A from that same frame must not open the invisible old target.
        let prior = bp.scroller("page").target;
        let (_, height, old_a, wheel) = multirow_frame_with_scroll(
            &ctx, &mut bp, screen, view, &model, true, 0.0, Some(110.0),
        );
        assert!(wheel > 0.0, "fixture must exercise the visible view's real wheel path");
        assert!(old_a.is_none(), "hidden game cannot consume the input as OpenGame");
        let max_scroll = (height - view.height()).max(0.0);
        assert!(max_scroll > stride * 2.0);
        assert!((bp.scroller("page").target - (prior - wheel).clamp(0.0, max_scroll)).abs() < 0.01);

        // Sustained explicit right-stick scroll gets the unchanged host rule
        // as well, including any residual egui wheel animation in these frames.
        for _ in 0..2 {
            let prior = bp.scroller("page").target;
            let (_, _, blocked, wheel) = multirow_frame_with_scroll(
                &ctx, &mut bp, screen, view, &model, true, -30.0, None,
            );
            assert!(blocked.is_none());
            assert!((bp.scroller("page").target - (prior - wheel - 30.0).clamp(0.0, max_scroll)).abs() < 0.01);
            assert_eq!(bp.focus.current, Some(retained));
        }

        // Once manual input drains, the pending structural recovery can run.
        let mut visible = false;
        for _ in 0..120 {
            let (_, _, idle_action) = multirow_frame(&ctx, &mut bp, screen, view, &model, false);
            assert!(idle_action.is_none());
            if bp.focus.focused().is_some_and(|(r, _)| r.intersect(view).is_positive()) {
                visible = true;
                break;
            }
        }
        assert!(visible, "manual input must defer, not permanently drop, structural recovery");
        assert_eq!(bp.focus.current, Some(retained));
    }

    fn sample_games() -> Vec<LibraryCapsuleItem> {
        vec![
            LibraryCapsuleItem {
                app_id: 1091500,
                focus_id: Id::unique(("bp-lib", 1091500_u32)),
                title: "Cyberpunk 2077".into(),
                installed: true,
                update_pending: false,
                running: true,
                soundtrack: false,
                deck_badge: CapsuleDeckBadge::Verified,
            },
            LibraryCapsuleItem {
                app_id: 1145360,
                focus_id: Id::unique(("bp-lib", 1145360_u32)),
                title: "Hades".into(),
                installed: true,
                update_pending: true,
                running: false,
                soundtrack: false,
                deck_badge: CapsuleDeckBadge::Playable,
            },
            LibraryCapsuleItem {
                app_id: 367520,
                focus_id: Id::unique(("bp-lib", 367520_u32)),
                title: "Hollow Knight".into(),
                installed: false,
                update_pending: false,
                running: false,
                soundtrack: false,
                deck_badge: CapsuleDeckBadge::Unsupported,
            },
            LibraryCapsuleItem {
                app_id: 1245620,
                focus_id: Id::unique(("bp-lib", 1245620_u32)),
                title: "Elden Ring".into(),
                installed: true,
                update_pending: false,
                running: false,
                soundtrack: false,
                deck_badge: CapsuleDeckBadge::None,
            },
        ]
    }

    fn sample_model(active_tab: LibraryTab) -> LibraryModel {
        LibraryModel {
            active_tab,
            counts: LibraryTabCounts {
                great_on_deck: 2,
                all_games: 4,
                installed: 3,
                favorites: 1,
                remote_play: 1,
                collections: 2,
                non_steam: 1,
                soundtracks: 1,
            },
            sort_mode: LibrarySortMode::Title,
            active_filter_count: 0,
            search_open: false,
            search_query: String::new(),
            deck_filter: DeckFilter::Any,
            controller_full_only: false,
            install_scope: InstallScope::All,
            selected_tag: None,
            available_tags: vec!["Action".into(), "RPG".into(), "Indie".into()],
            drilled_collection: None,
            games: sample_games(),
            collections: vec![
                LibraryCollectionCard {
                    key: CollectionKey::SteamTag("Favorites".into()),
                    name: "Steam RPGs".into(),
                    count: 12,
                    read_only_steam: true,
                    collage_apps: vec![1091500, 1145360, 367520, 1245620],
                },
                LibraryCollectionCard {
                    key: CollectionKey::LocalGroup(42),
                    name: "Handheld Picks".into(),
                    count: 5,
                    read_only_steam: false,
                    collage_apps: vec![1145360, 367520],
                },
            ],
            shortcuts: vec![LibraryShortcutItem {
                index: 0,
                focus_id: Id::unique(("bp-shortcut", 0_usize)),
                name: "RetroArch".into(),
                cover_path: Some("file:///tmp/retroarch.png".into()),
                has_custom_cover: true,
            }],
            can_manage_local_collections: true,
            remote_play_notice: None,
            loading_library: false,
        }
    }

    fn base_draw_input(view: Rect, theme: &Theme) -> LibraryDrawInput<'_> {
        LibraryDrawInput {
            view,
            top: view.top(),
            scale: 1.0,
            now: 2.0,
            theme,
            x: false,
            y: false,
            lb: false,
            rb: false,
            lt: false,
            rt: false,
            start: false,
            stick_scroll: 0.0,
            glyph_family: GlyphFamily::Xbox,
            reduced_motion: true,
        }
    }

    #[test]
    fn tab_order_matches_official_steamos_and_hides_empty_optional_tabs() {
        assert_eq!(
            LibraryTab::ALL,
            [
                LibraryTab::GreatOnDeck,
                LibraryTab::AllGames,
                LibraryTab::Installed,
                LibraryTab::Favorites,
                LibraryTab::RemotePlay,
                LibraryTab::Collections,
                LibraryTab::NonSteam,
                LibraryTab::Soundtracks,
            ]
        );

        let empty = LibraryTabCounts::default();
        assert_eq!(
            empty.visible_tabs(LibraryTab::AllGames),
            vec![
                LibraryTab::GreatOnDeck,
                LibraryTab::AllGames,
                LibraryTab::Installed,
                LibraryTab::NonSteam,
            ],
            "empty optional tabs (Favorites/RemotePlay/Collections/Soundtracks) must hide"
        );

        // An empty optional tab remains visible while active.
        assert_eq!(
            empty.visible_tabs(LibraryTab::RemotePlay),
            vec![
                LibraryTab::GreatOnDeck,
                LibraryTab::AllGames,
                LibraryTab::Installed,
                LibraryTab::RemotePlay,
                LibraryTab::NonSteam,
            ]
        );

        // When all counts are non-zero, all 8 tabs appear in exact official order.
        let full = LibraryTabCounts {
            great_on_deck: 1,
            all_games: 10,
            installed: 4,
            favorites: 2,
            remote_play: 1,
            collections: 3,
            non_steam: 2,
            soundtracks: 1,
        };
        assert_eq!(full.visible_tabs(LibraryTab::AllGames), LibraryTab::ALL.to_vec());

        // LB/RB cyclic stepping wraps cleanly across visible tabs.
        let vis = empty.visible_tabs(LibraryTab::AllGames);
        assert_eq!(LibraryTab::GreatOnDeck.step_visible(&vis, -1), LibraryTab::NonSteam);
        assert_eq!(LibraryTab::NonSteam.step_visible(&vis, 1), LibraryTab::GreatOnDeck);
    }

    #[test]
    fn grid_is_strictly_2_3_five_to_six_cols_and_emits_zero_aurora_toolbar_pills() {
        let vp_720 = Rect::from_min_size(pos2(0.0, 40.0), vec2(1280.0, 640.0));
        let m_720 = compute_library_grid_metrics(vp_720, 1.0);
        assert!(
            (5..=6).contains(&m_720.cols),
            "expected 5..=6 columns at 1280px logical width, got {}",
            m_720.cols
        );
        let ratio_720 = m_720.card_w / m_720.card_h;
        assert!(
            (ratio_720 - (2.0 / 3.0)).abs() < 1e-4,
            "expected strict 2:3 ratio, got {ratio_720}"
        );
        assert!((12.0..=16.0).contains(&m_720.gap));

        let vp_1080 = Rect::from_min_size(pos2(0.0, 60.0), vec2(1920.0, 960.0));
        let m_1080 = compute_library_grid_metrics(vp_1080, 1.5);
        assert!((5..=6).contains(&m_1080.cols));
        assert!(((m_1080.card_w / m_1080.card_h) - (2.0 / 3.0)).abs() < 1e-4);

        // Render full Library screen in headless egui::Context.
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let theme = Theme::default();
        let model = sample_model(LibraryTab::AllGames);
        let cards = model.games.iter().map(|item| (item.app_id, FixtureArt::Ready, FixtureArt::Missing))
            .collect::<Vec<_>>();
        let (_covers, _) = install_fixture_covers(&ctx, &cards);
        let mut bp = BigPicture::default();
        bp.focus.current = Some(model.games[0].focus_id);

        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(vp_720));
                child.set_clip_rect(vp_720);
                let _ = draw_inner(&mut bp, &child, base_draw_input(vp_720, &theme), &model);
            },
        );
        out.textures_delta.clear();
        let shapes = flatten_clipped_shapes(&out.shapes);

        // Collect all painted text strings and positions.
        let text_shapes: Vec<(Pos2, String)> = shapes
            .iter()
            .filter_map(|sh| match sh {
                Shape::Text(t) => Some((t.pos, t.galley.text().to_owned())),
                _ => None,
            })
            .collect();

        // INSTANT-FAIL REDLINE 1: ZERO Aurora 3-button toolbar pills above the grid.
        for forbidden in ["A-Z", "A–Z", "Search games", "Filter & Sort"] {
            assert!(
                !text_shapes.iter().any(|(_, txt)| txt.contains(forbidden)),
                "forbidden Aurora toolbar pill text `{forbidden}` leaked into SteamOS Library"
            );
        }

        // Verify .AppGridFilterHeader status is painted cleanly.
        let expected_status = format_filter_header_status(LibrarySortMode::Title, 0);
        assert!(
            text_shapes.iter().any(|(_, txt)| txt == &expected_status),
            "expected filter header status `{expected_status}` to be rendered"
        );

        // INSTANT-FAIL REDLINE 2: ZERO Shape::Text inside ANY game capsule rect.
        let grid_top = vp_720.top()
            + SpMetrics::LIBRARY_TAB_BAR_HEIGHT
            + 4.0
            + FILTER_HEADER_HEIGHT_PX
            + 8.0;
        let left = vp_720.left() + m_720.gutter;
        for (idx, _) in model.games.iter().enumerate() {
            let col = idx % m_720.cols;
            let row = idx / m_720.cols;
            let cap_rect = Rect::from_min_size(
                pos2(
                    left + col as f32 * (m_720.card_w + m_720.gap),
                    grid_top + row as f32 * (m_720.card_h + m_720.gap),
                ),
                vec2(m_720.card_w, m_720.card_h),
            );
            for (pos, txt) in &text_shapes {
                assert!(
                    !cap_rect.contains(*pos),
                    "ZERO Shape::Text allowed inside game capsule {idx} ({cap_rect:?}), found `{txt}` at {pos:?}"
                );
            }
        }
    }

    #[test]
    fn lb_rb_x_y_start_shortcuts_and_filter_drawer_lifecycle() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let vp = Rect::from_min_size(pos2(0.0, 40.0), vec2(1280.0, 640.0));
        let theme = Theme::default();
        let model = sample_model(LibraryTab::AllGames);

        let run_shortcut = |mut modify: Box<dyn FnMut(&mut LibraryDrawInput<'_>)>| -> Option<LibraryAction> {
            let mut bp = BigPicture::default();
            let mut emitted = None;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    let mut input = base_draw_input(vp, &theme);
                    modify(&mut input);
                    let (_, act) = draw_inner(&mut bp, ui, input, &model);
                    emitted = act;
                },
            );
            out.textures_delta.clear();
            emitted
        };

        assert_eq!(
            run_shortcut(Box::new(|i| i.lb = true)),
            Some(LibraryAction::SelectTab(LibraryTab::GreatOnDeck))
        );
        assert_eq!(
            run_shortcut(Box::new(|i| i.rb = true)),
            Some(LibraryAction::SelectTab(LibraryTab::Installed))
        );
        assert_eq!(
            run_shortcut(Box::new(|i| i.x = true)),
            Some(LibraryAction::ToggleFilterDrawer)
        );
        assert_eq!(
            run_shortcut(Box::new(|i| i.y = true)),
            Some(LibraryAction::OpenSearch)
        );
        assert_eq!(
            run_shortcut(Box::new(|i| i.start = true)),
            Some(LibraryAction::CycleSort)
        );

        // Slide-over 348px Filter Drawer lifecycle: B & X close, A toggles focused Deck Verified.
        let mut drawer = LibraryFilterDrawerState::new(0.0);
        assert!(!drawer.handle_press(Press::Move(Dir::Down), 0.1));
        assert!(drawer.handle_press(Press::B, 0.2));
        assert!(drawer.handle_press(Press::X, 0.3));

        let mut drawer = LibraryFilterDrawerState::new(0.0);
        assert!(!drawer.handle_press(Press::A, 0.5));
        let drawer_screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 680.0));
        let mut drawer_action = None;
        let mut drawer_closed = false;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                let (act, closed) =
                    draw_filter_drawer(&mut drawer, ui, drawer_screen, 1.0, 1.0, 0.0, &model);
                drawer_action = act;
                drawer_closed = closed;
            },
        );
        out.textures_delta.clear();
        assert!(!drawer_closed);
        assert_eq!(
            drawer_action,
            Some(LibraryAction::ToggleDeckFilter(DeckFilter::Verified))
        );

        // Verify the 348px right panel rect was painted strictly on the right edge (`x = 932..1280`).
        let shapes = flatten_clipped_shapes(&out.shapes);
        let has_348_panel = shapes.iter().any(|sh| match sh {
            Shape::Rect(r) => {
                r.fill == SpPalette::GREYNEUTRAL_2
                    && (r.rect.width() - SpMetrics::LIBRARY_DRAWER_WIDTH).abs() < 1e-3
                    && (r.rect.right() - drawer_screen.right()).abs() < 1e-3
                    && (r.rect.top() - 40.0).abs() < 1e-3
            }
            _ => false,
        });
        assert!(has_348_panel, "expected 348px right slide-over Filter Drawer panel");
    }

    #[test]
    fn collections_2x2_and_remote_play_readonly_and_soundtracks_safe() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let vp = Rect::from_min_size(pos2(0.0, 40.0), vec2(1280.0, 640.0));
        let theme = Theme::default();

        // 1. Collections 2×2 collage grid renders cleanly with zero VDF mutation UI.
        let col_model = sample_model(LibraryTab::Collections);
        let mut bp = BigPicture::default();
        let mut out_col = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                let (h, act) = draw_inner(&mut bp, ui, base_draw_input(vp, &theme), &col_model);
                assert!(h >= vp.height());
                assert_eq!(act, None);
            },
        );
        out_col.textures_delta.clear();
        let col_texts: Vec<String> = flatten_clipped_shapes(&out_col.shapes)
            .iter()
            .filter_map(|sh| match sh {
                Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        assert!(col_texts.iter().any(|t| t == "Steam RPGs"));
        assert!(col_texts.iter().any(|t| t == "Handheld Picks"));

        // 1b. Drilled-in collection renders compact back breadcrumb + 2:3 game grid.
        let mut drilled_model = sample_model(LibraryTab::Collections);
        drilled_model.drilled_collection =
            Some((CollectionKey::LocalGroup(42), "Handheld Picks".into()));
        let mut bp_drilled = BigPicture::default();
        let mut out_drilled = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                let _ = draw_inner(&mut bp_drilled, ui, base_draw_input(vp, &theme), &drilled_model);
            },
        );
        out_drilled.textures_delta.clear();
        let drilled_texts: Vec<String> = flatten_clipped_shapes(&out_drilled.shapes)
            .iter()
            .filter_map(|sh| match sh {
                Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        assert!(drilled_texts.iter().any(|t| t.contains("HANDHELD PICKS")));
        assert!(drilled_texts.iter().any(|t| t == t!("Back")));

        // 2. RemotePlay displays read-only notice with ZERO dead streaming CTA buttons.
        let mut rp_model = sample_model(LibraryTab::RemotePlay);
        rp_model.remote_play_notice = Some(remote_play::FILTER_NOTICE);
        let mut bp_rp = BigPicture::default();
        let mut out_rp = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                let _ = draw_inner(&mut bp_rp, ui, base_draw_input(vp, &theme), &rp_model);
            },
        );
        out_rp.textures_delta.clear();
        let rp_texts: Vec<String> = flatten_clipped_shapes(&out_rp.shapes)
            .iter()
            .filter_map(|sh| match sh {
                Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        assert!(
            rp_texts.iter().any(|t| t.contains("独立版 Aurora")),
            "RemotePlay tab must display explicit read-only remote_play::FILTER_NOTICE"
        );
        assert!(
            !rp_texts.iter().any(|t| t.eq_ignore_ascii_case("Stream")),
            "RemotePlay tab must never render dead streaming CTA buttons"
        );

        // 3. NonSteam renders 2:3 custom cover card with ZERO Shape::Text inside cover rect.
        let ns_model = sample_model(LibraryTab::NonSteam);
        let mut bp_ns = BigPicture::default();
        let mut out_ns = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                let _ = draw_inner(&mut bp_ns, ui, base_draw_input(vp, &theme), &ns_model);
            },
        );
        out_ns.textures_delta.clear();
        let ns_texts: Vec<String> = flatten_clipped_shapes(&out_ns.shapes)
            .iter()
            .filter_map(|sh| match sh {
                Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        assert!(ns_texts.iter().any(|t| t == "RetroArch"));
        assert!(ns_texts.iter().any(|t| t == t!("Import from Steam")));

        // 4. Soundtracks renders read-only 2:3 soundtrack cards (zero Play/Install/Uninstall/Compat controls).
        let mut ost_model = sample_model(LibraryTab::Soundtracks);
        ost_model.games = vec![LibraryCapsuleItem {
            app_id: 990001,
            focus_id: Id::unique(("bp-lib", 990001_u32)),
            title: "Hollow Knight Original Soundtrack".into(),
            installed: true,
            update_pending: false,
            running: false,
            soundtrack: true,
            deck_badge: CapsuleDeckBadge::None,
        }];
        let (_ost_cover, _) = install_fixture_covers(&ctx, &[(990001, FixtureArt::Ready, FixtureArt::Missing)]);
        let mut bp_ost = BigPicture::default();
        let mut out_ost = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                let _ = draw_inner(&mut bp_ost, ui, base_draw_input(vp, &theme), &ost_model);
            },
        );
        out_ost.textures_delta.clear();
        let ost_shapes = flatten_clipped_shapes(&out_ost.shapes);
        let m = compute_library_grid_metrics(vp, 1.0);
        let ost_top = vp.top()
            + SpMetrics::LIBRARY_TAB_BAR_HEIGHT
            + 4.0
            + FILTER_HEADER_HEIGHT_PX
            + 8.0;
        let ost_rect = Rect::from_min_size(
            pos2(vp.left() + m.gutter, ost_top),
            vec2(m.card_w, m.card_h),
        );
        for sh in &ost_shapes {
            if let Shape::Text(t) = sh {
                assert!(
                    !ost_rect.contains(t.pos),
                    "Soundtrack capsule must contain ZERO Shape::Text"
                );
                let txt = t.galley.text();
                assert!(!txt.eq_ignore_ascii_case("Play"));
                assert!(!txt.eq_ignore_ascii_case("Uninstall"));
            }
        }
    }
}
