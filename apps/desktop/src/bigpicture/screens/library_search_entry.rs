//! Native results rail for the existing Page::Search. The parent owns the
//! input/OSK, while the native page stack owns Back and scroll/focus restoration.

#[path = "library_search_projection.rs"]
mod projection;
pub(super) use projection::LibraryVisibility;
use projection::{
    AppId, FocusAnchor, Owner, PartialStatus, Projection, Scope, Source, Visit,
    library_projection, store_projection, store_source,
};

use super::{
    BigPicture, ChatTarget, Frame, Page, global_library_hits_verified, library_search, shelf_hit,
    steam_views_scale, store_tile_discount, store_tile_price, with_library, with_store,
};
use crate::bigpicture::focus::Place;
use crate::bigpicture::input::Press;
use crate::bigpicture::paint;
use crate::bigpicture::steam_skin::SpPalette;
use crate::bigpicture::steam_skin_store_extra;
use crate::bigpicture::steam_skin_views as ssv;
use crate::bigpicture::steam_ui::chrome::top_search_id;
use crate::bigpicture::steam_ui::glyphs::{self, GlyphStyle, SteamGlyph};
use crate::bigpicture::steam_ui::primitives::{SpButtonKind, sp_button};
use crate::bigpicture::system::family_pin::RestrictedSurface;
use crate::builtin::store::Store;
use egui::{Align2, Color32, CornerRadius, Id, Rect, Ui, pos2, vec2};
use i18n::t;
use model::SteamId;
use ui::{icons, widgets as w};

type LibraryHits = std::sync::Arc<Vec<(AppId, String, bool)>>;

/// Official SteamOS `tb1d1.search.all` 5-tab category strip in exact order:
/// `All | Library | Friends | Store | Tools`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
enum SearchTab {
    #[default]
    All,
    Library,
    Friends,
    Store,
    Tools,
}

impl SearchTab {
    const ALL: [Self; 5] = [
        Self::All,
        Self::Library,
        Self::Friends,
        Self::Store,
        Self::Tools,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::All => t!("All"),
            Self::Library => t!("Library"),
            Self::Friends => t!("Friends"),
            Self::Store => t!("Store"),
            Self::Tools => t!("Tools"),
        }
    }

    fn projection_scope(self) -> Scope {
        match self {
            Self::All => Scope::All,
            Self::Library | Self::Tools => Scope::Library,
            Self::Friends => Scope::Friends,
            Self::Store => Scope::Store,
        }
    }

    fn shoulder(self, lb: bool, rb: bool) -> Option<Self> {
        let _ = self.projection_scope().shoulder(lb, rb)?;
        let delta = if lb { Self::ALL.len() - 1 } else { 1 };
        let at = Self::ALL.iter().position(|t| *t == self)?;
        Some(Self::ALL[(at + delta) % Self::ALL.len()])
    }
}

#[derive(Clone, Default)]
struct SearchTabExt {
    tab: SearchTab,
    library_games_count: Option<usize>,
    friends_count: Option<usize>,
    tools_count: Option<usize>,
}

impl SearchTabExt {
    fn clear_counts(&mut self) {
        self.library_games_count = None;
        self.friends_count = None;
        self.tools_count = None;
    }

    fn filtered_counts(&self, visit: &Visit) -> SearchCounts {
        SearchCounts {
            library: self.library_games_count,
            friends: self.friends_count,
            store: visit.pill_count(Scope::Store),
            tools: self.tools_count,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct SearchCounts {
    library: Option<usize>,
    friends: Option<usize>,
    store: Option<usize>,
    tools: Option<usize>,
}

impl SearchCounts {
    fn pill_count(self, tab: SearchTab) -> Option<usize> {
        match tab {
            SearchTab::Library => self.library,
            SearchTab::Friends => self.friends,
            SearchTab::Store => self.store,
            SearchTab::Tools => self.tools,
            // Sum only known source counts, as for a typed query.
            SearchTab::All => [self.library, self.friends, self.store, self.tools]
                .into_iter()
                .flatten()
                .reduce(usize::saturating_add),
        }
    }
}

fn search_pill_counts(
    query_empty: bool,
    idle: impl FnOnce() -> SearchCounts,
    filtered: impl FnOnce() -> SearchCounts,
) -> [Option<usize>; 5] {
    let counts = if query_empty { idle() } else { filtered() };
    SearchTab::ALL.map(|tab| counts.pill_count(tab))
}

#[derive(Clone, Debug)]
struct FriendSearchHit {
    steam_id: SteamId,
    name: String,
    status: String,
    avatar_url: String,
    accent: Color32,
}

enum UnifiedCard<'a> {
    Library {
        id: AppId,
        title: &'a str,
        is_tool: bool,
    },
    Friend(&'a FriendSearchHit),
    Store(&'a store::Item),
}

fn key() -> Id {
    Id::unique("bp-native-search-sources")
}

fn ext_key() -> Id {
    Id::unique("bp-native-search-tab-ext")
}

fn tab_focus_id(tab: SearchTab) -> Id {
    Id::unique(("bp-search-tab", tab))
}

fn friend_focus_id(steam_id: SteamId) -> Id {
    Id::unique(("bp-search-friend-row", steam_id))
}

fn focus_id(anchor: FocusAnchor) -> Id {
    match anchor {
        FocusAnchor::Row(key) => Id::unique(("bp-search-row", key)),
        FocusAnchor::Retry(key) => Id::unique(("bp-search-store-retry", key)),
    }
}

fn is_tool_app_parts(kind: Option<&str>, title: &str) -> bool {
    if let Some(kind) = kind {
        if kind.eq_ignore_ascii_case("tool")
            || kind.eq_ignore_ascii_case("sdk")
            || kind.eq_ignore_ascii_case("driver")
            || kind.eq_ignore_ascii_case("config")
        {
            return true;
        }
        if kind.eq_ignore_ascii_case("game")
            || kind.eq_ignore_ascii_case("demo")
            || kind.eq_ignore_ascii_case("music")
        {
            return false;
        }
    }
    let lower = title.to_ascii_lowercase();
    lower.contains("proton")
        || lower.contains("steam linux runtime")
        || lower.contains("steamworks common redistributables")
        || lower.contains("dedicated server")
        || lower.contains(" sdk")
        || lower.ends_with("sdk")
}

fn is_tool_app(state: &client::State, app_id: AppId, title: &str) -> bool {
    let kind = state
        .apps
        .as_ref()
        .and_then(|apps| apps.get(&app_id))
        .map(|app| app.kind.as_str());
    is_tool_app_parts(kind, title)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct IdleLibraryCounts {
    games: usize,
    tools: usize,
}

#[derive(Clone)]
struct CachedIdleLibraryCounts {
    apps_revision: u64,
    local_revision: u64,
    visibility: LibraryVisibility,
    counts: IdleLibraryCounts,
}

fn library_visibility(owner: &Owner, f: &mut Frame) -> Option<LibraryVisibility> {
    with_library(f.app, f.actions, |lib, cx| {
        if owner.account != cx.state.steam_id {
            return None;
        }
        let hidden = if owner.demo {
            lib.hidden_set()
        } else {
            lib.managed_hidden(owner.account, cx.state.steam_id)?.clone()
        };
        Some(LibraryVisibility::new(cx.state.steam_id, lib.collections_rev(), hidden))
    })
    .flatten()
}

fn count_idle_library(
    state: &client::State,
    local: &local::LocalState,
    visibility: &LibraryVisibility,
) -> Option<IdleLibraryCounts> {
    if state.steam_id == 0 || state.steam_id != visibility.owner || state.apps.is_none() {
        return None;
    }
    let mut counts = IdleLibraryCounts::default();
    for row in crate::builtin::entries(state, local) {
        if row.app_id == 0 || visibility.hidden.contains(&row.app_id) {
            continue;
        }
        if is_tool_app(state, row.app_id, row.name) {
            counts.tools += 1;
        } else {
            counts.games += 1;
        }
    }
    Some(counts)
}

fn count_idle_friends(state: &client::State) -> Option<usize> {
    // The default empty map is indistinguishable from a not-yet-loaded list.
    (state.steam_id != 0
        && state.phase == client::state::Phase::LoggedIn
        && state.online()
        && !state.friends.is_empty())
        .then(|| state.friend_count())
}

fn idle_library_counts(owner: &Owner, ui: &Ui, f: &mut Frame) -> Option<IdleLibraryCounts> {
    f.app.state.apps.as_ref()?;
    let visibility = library_visibility(owner, f)?;
    let apps_revision = f.app.apps_rev;
    let local_revision = f.app.local_rev;
    let id = Id::unique("bp-native-search-idle-library-counts");
    if let Some(cached) = ui.ctx().data(|d| d.get_temp::<CachedIdleLibraryCounts>(id))
        && cached.apps_revision == apps_revision
        && cached.local_revision == local_revision
        && cached.visibility == visibility
    {
        return Some(cached.counts);
    }
    let counts = count_idle_library(&f.app.state, &f.app.local, &visibility)?;
    ui.ctx().data_mut(|d| d.insert_temp(id, CachedIdleLibraryCounts {
        apps_revision, local_revision, visibility, counts,
    }));
    Some(counts)
}

fn read_idle_counts(owner: &Owner, ui: &Ui, f: &mut Frame) -> SearchCounts {
    if owner.demo || owner.account == 0 || owner.account != f.app.state.steam_id {
        return SearchCounts::default();
    }
    let library = idle_library_counts(owner, ui, f);
    SearchCounts {
        library: library.map(|counts| counts.games),
        friends: count_idle_friends(&f.app.state),
        // There is no loaded idle Search Store projection. Never request
        // a blank query or reuse matches/recommendations from another view.
        store: None,
        tools: library.map(|counts| counts.tools),
    }
}

fn search_friends(state: &client::State, raw_query: &str) -> Vec<FriendSearchHit> {
    let q = library_search::Query::new(raw_query);
    if q.is_empty() {
        return Vec::new();
    }
    state
        .friend_list()
        .into_iter()
        .filter(|fr| {
            let display = fr.display_name();
            let game = fr.game_name.as_deref().unwrap_or("");
            q.matches(&display)
                || q.matches(&fr.name)
                || fr.nickname.as_deref().is_some_and(|n| q.matches(n))
                || (!game.is_empty() && q.matches(game))
        })
        .map(|fr| {
            let accent = if fr.in_game() {
                ssv::STEAM_FRIEND_IN_GAME
            } else if matches!(
                fr.state,
                model::PersonaState::Offline | model::PersonaState::Invisible
            ) {
                ssv::STEAM_FRIEND_OFFLINE
            } else {
                ssv::STEAM_FRIEND_ONLINE
            };
            FriendSearchHit {
                steam_id: fr.steam_id,
                name: fr.display_name(),
                status: crate::shell::status_text(state, &fr),
                avatar_url: model::art::avatar_full(fr.avatar_hash.as_deref()),
                accent,
            }
        })
        .collect()
}

fn owner(bp: &BigPicture, f: &Frame) -> Owner {
    let state = &f.app.state;
    Owner {
        account: state.steam_id,
        language: i18n::language().steam_name(),
        country: model::store_country(state.wallet.map(|w| w.1), state.country.trim()),
        online: state.online(),
        demo: f.app.demo,
        store_allowed: !bp.is_surface_pin_restricted(RestrictedSurface::Store),
    }
}

pub(in crate::bigpicture::screens) struct Entry {
    owner: Owner,
    visit: Visit,
    ext: SearchTabExt,
    transitioned: bool,
}

impl Entry {
    /// Called before the existing field: returning from a native result should
    /// not reopen the editor and replace the stack-restored result focus.
    pub(in crate::bigpicture::screens) fn prepare(bp: &mut BigPicture, ui: &Ui, f: &Frame) -> Self {
        let owner = owner(bp, f);
        let mut visit = ui.ctx().data(|d| d.get_temp::<Visit>(key())).unwrap_or_default();
        let mut ext = ui.ctx().data(|d| d.get_temp::<SearchTabExt>(ext_key())).unwrap_or_default();
        let (changed, return_from_result) = visit.sync(
            owner.clone(),
            bp.query.trim(),
            bp.query_changed.to_bits(),
            bp.page_since.to_bits(),
            bp.slide < 0.0,
        );
        if visit.scope != ext.tab.projection_scope() {
            ext.tab = SearchTab::All;
        }
        visit.scope = ext.tab.projection_scope();
        if changed {
            ext.clear_counts();
            *bp.scroller("global-library-hits") = Default::default();
            *bp.scroller("global-store-hits") = Default::default();
            *bp.scroller("page") = Default::default();
            bp.focus.current = Some(if bp.search_osk_open {
                top_search_id()
            } else {
                tab_focus_id(ext.tab)
            });
            bp.focus.moved = true;
        } else if return_from_result && bp.focus.current.is_some() {
            bp.search_osk_open = false;
            // Focus::begin_frame runs after arrive and clears moved. Reveal
            // the surviving semantic row in its *current* shelf ordering.
            if visit
                .focus_anchor()
                .is_some_and(|anchor| bp.focus.current == Some(focus_id(anchor)))
            {
                bp.focus.moved = true;
            }
        }
        Self {
            owner,
            visit,
            ext,
            transitioned: changed || return_from_result,
        }
    }

    /// A query/Back transition cannot consume stale A, X or click inputs.
    pub(in crate::bigpicture::screens) fn accepts_inputs(&self) -> bool {
        !self.transitioned
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::bigpicture::screens) fn draw(
        mut self,
        bp: &mut BigPicture,
        ui: &mut Ui,
        f: &mut Frame,
        top: f32,
        mut y: f32,
        browse: bool,
        search_store: impl FnOnce(&mut Store, &extensions::Ctx, &str, bool)
            -> Option<Result<Vec<store::Item>, String>>,
    ) -> f32 {
        let s = steam_views_scale(bp, ui, f);
        let pad = (ssv::SEARCH_GRID_PAD_X_CSS * s).min(f.view.width() * 0.12);
        let left = f.view.left() + pad;
        let content = (f.view.width() - 2.0 * pad).max(1.0);
        let query = bp.query.trim().to_owned();
        let query_empty = query.is_empty();
        let pill_counts = search_pill_counts(
            query_empty,
            || read_idle_counts(&self.owner, ui, f),
            || self.ext.filtered_counts(&self.visit),
        );
        let epoch = bp.query_changed.to_bits();
        let pill_font = w::font_bold(12.5 * s);
        let p = ui.painter().clone();
        let pill_widths: [f32; 5] = std::array::from_fn(|i| {
            let tab = SearchTab::ALL[i];
            let label = tab.label();
            let label_w = paint::text_width(&p, label, pill_font.clone());
            let count_w = pill_counts[i].map_or(0.0, |n| {
                6.0 * s + paint::text_width(&p, &n.to_string(), pill_font.clone())
            });
            (label_w + count_w + 28.0 * s).max(60.0 * s)
        });
        let pill_bounds = Rect::from_min_size(
            pos2(left, y),
            vec2(content, ssv::SEARCH_PILL_HEIGHT_CSS * s),
        );
        let pills_layout = ssv::layout_centered_search_pills(pill_bounds, &pill_widths, s);
        if !bp.search_osk_open {
            bp.preferred = Some(tab_focus_id(self.ext.tab));
        }

        let pad_mode = bp.effective_pad_mode(f.app.prefs.bigpicture_hints);
        let family = bp.active_glyph_family(pad_mode);
        if let Some(lb_rect) = pills_layout.lb_rect {
            glyphs::paint_glyph(
                &p,
                lb_rect,
                SteamGlyph::from_press(Press::Lb, family),
                family,
                GlyphStyle::TabFlank,
                s,
            );
        }
        if let Some(rb_rect) = pills_layout.rb_rect {
            glyphs::paint_glyph(
                &p,
                rb_rect,
                SteamGlyph::from_press(Press::Rb, family),
                family,
                GlyphStyle::TabFlank,
                s,
            );
        }

        let mut next_tab = if browse && self.accepts_inputs() {
            self.ext.tab.shoulder(f.lb, f.rb).unwrap_or(self.ext.tab)
        } else {
            self.ext.tab
        };
        // Paint-only under the OSK. Do not register a background focus item
        // (even a disabled egui widget still reaches Focus::item).
        for (i, tab) in SearchTab::ALL.into_iter().enumerate() {
            let pill_rect = pills_layout.pills[i];
            let hit = shelf_hit(browse, || {
                bp.focus.item(ui, tab_focus_id(tab), pill_rect, ui.clip_rect(), Place::Page)
            });
            if hit.focused {
                bp.focus.hide_ring();
            }
            ssv::paint_search_category_pill(
                &p,
                pill_rect,
                tab.label(),
                pill_counts[i],
                tab == self.ext.tab,
                hit.focused,
                s,
            );
            if browse && self.accepts_inputs() && hit.activated {
                next_tab = tab;
            }
        }
        let switched = next_tab != self.ext.tab;
        if switched {
            self.ext.tab = next_tab;
            self.visit.scope = next_tab.projection_scope();
            ui.ctx().request_repaint();
        }

        let browse = browse && !switched;
        let activate = browse && self.accepts_inputs();
        let previous_anchor = self.visit.focus_anchor();
        let mut focus_candidates: [Option<FocusAnchor>; 2] = [None, None];
        let mut counts_changed = false;
        y = pills_layout.bottom + 18.0 * s;

        if query_empty {
            notice(ui, left, s, &mut y, t!("Type a game's name"), false);
        } else {
            // 1. Evaluate verified Library & Tools partition (in-memory, fast).
            let visibility = library_visibility(&self.owner, f);
            let visibility_ready = visibility.is_some();
            let catalog_complete = f.app.state.apps.is_some();
            let lib_rows: Projection<LibraryHits> = library_projection(
                visibility_ready,
                catalog_complete,
                self.owner.online,
                || visibility.and_then(|proof| global_library_hits_verified(bp, ui, f, &query, proof)),
                |hits| hits.is_empty(),
            );
            let lib_partial = lib_rows.partial_status();
            let (lib_games, lib_tools): (Vec<(AppId, String)>, Vec<(AppId, String)>) = match &lib_rows {
                Projection::Ready(local) | Projection::Partial(local, _) => {
                    let mut games = Vec::new();
                    let mut tools = Vec::new();
                    for (id, title, _) in local.iter() {
                        if is_tool_app(&f.app.state, *id, title) {
                            tools.push((*id, title.clone()));
                        } else {
                            games.push((*id, title.clone()));
                        }
                    }
                    counts_changed |= self.visit.set_source_count(Source::Library, Some(local.len()));
                    if self.ext.library_games_count != Some(games.len()) {
                        self.ext.library_games_count = Some(games.len());
                        counts_changed = true;
                    }
                    if self.ext.tools_count != Some(tools.len()) {
                        self.ext.tools_count = Some(tools.len());
                        counts_changed = true;
                    }
                    (games, tools)
                }
                Projection::Empty => {
                    counts_changed |= self.visit.set_source_count(Source::Library, Some(0));
                    if self.ext.library_games_count != Some(0) {
                        self.ext.library_games_count = Some(0);
                        counts_changed = true;
                    }
                    if self.ext.tools_count != Some(0) {
                        self.ext.tools_count = Some(0);
                        counts_changed = true;
                    }
                    (Vec::new(), Vec::new())
                }
                _ => {
                    counts_changed |= self.visit.set_source_count(Source::Library, None);
                    if self.ext.library_games_count.is_some() || self.ext.tools_count.is_some() {
                        self.ext.library_games_count = None;
                        self.ext.tools_count = None;
                        counts_changed = true;
                    }
                    (Vec::new(), Vec::new())
                }
            };

            // 2. Evaluate real Friends matches from `f.app.state.friends` / `personas`.
            let friend_hits = search_friends(&f.app.state, &query);
            if self.ext.friends_count != Some(friend_hits.len()) {
                self.ext.friends_count = Some(friend_hits.len());
                counts_changed = true;
            }

            // 3. Poll Store when the active tab displays Store results (`All` or `Store`).
            let store_rows: Option<Projection<Vec<store::Item>>> =
                if matches!(self.ext.tab, SearchTab::All | SearchTab::Store) {
                    let fresh = self.visit.fresh_store_slot();
                    let submitted = bp.submitted == query;
                    let (polled, rows) = store_source(self.owner.can_read_store(), || {
                        with_store(f.app, f.actions, |st, cx| {
                            if !submitted {
                                return (false, Projection::Loading);
                            }
                            let result = search_store(st, cx, &query, fresh);
                            (true, store_projection(result, |item| item.app_id, |id| st.shown(id)))
                        })
                    });
                    self.visit.observe_store(polled, &rows);
                    match &rows {
                        Projection::Ready(items) | Projection::Partial(items, _) => {
                            counts_changed |= self.visit.set_source_count(Source::Store, Some(items.len()));
                        }
                        Projection::Empty => {
                            counts_changed |= self.visit.set_source_count(Source::Store, Some(0));
                        }
                        _ => {
                            counts_changed |= self.visit.set_source_count(Source::Store, None);
                        }
                    }
                    Some(rows)
                } else {
                    None
                };

            let store_items: &[store::Item] = match store_rows.as_ref() {
                Some(Projection::Ready(items) | Projection::Partial(items, _)) => items.as_slice(),
                _ => &[],
            };

            // 4. Build unified continuous card list for the active tab (zero stacked split sections in `All`).
            let mut cards: Vec<UnifiedCard<'_>> = Vec::new();
            match self.ext.tab {
                SearchTab::All => {
                    let mut seen_apps = std::collections::HashSet::with_capacity(lib_games.len() + lib_tools.len());
                    for (id, title) in &lib_games {
                        seen_apps.insert(*id);
                        cards.push(UnifiedCard::Library { id: *id, title, is_tool: false });
                    }
                    for fr in &friend_hits {
                        cards.push(UnifiedCard::Friend(fr));
                    }
                    for item in store_items {
                        if !seen_apps.contains(&item.app_id) {
                            cards.push(UnifiedCard::Store(item));
                        }
                    }
                    for (id, title) in &lib_tools {
                        if seen_apps.insert(*id) {
                            cards.push(UnifiedCard::Library { id: *id, title, is_tool: true });
                        }
                    }
                }
                SearchTab::Library => {
                    for (id, title) in &lib_games {
                        cards.push(UnifiedCard::Library { id: *id, title, is_tool: false });
                    }
                }
                SearchTab::Friends => {
                    for fr in &friend_hits {
                        cards.push(UnifiedCard::Friend(fr));
                    }
                }
                SearchTab::Store => {
                    for item in store_items {
                        cards.push(UnifiedCard::Store(item));
                    }
                }
                SearchTab::Tools => {
                    for (id, title) in &lib_tools {
                        cards.push(UnifiedCard::Library { id: *id, title, is_tool: true });
                    }
                }
            }

            // 5. Paint continuous 7-column `172×80.5` horizontal card grid.
            if !cards.is_empty() {
                let grid = ssv::layout_search_results_grid(left, y, content, cards.len(), s);
                let clip = ui.clip_rect();
                for (item, card) in cards.iter().zip(grid.cards.iter()) {
                    match *item {
                        UnifiedCard::Library { id, title, is_tool } => {
                            let identity = self.visit.key(Source::Library, id);
                            let anchor = FocusAnchor::Row(identity);
                            let hit = shelf_hit(browse, || {
                                bp.focus.item(ui, focus_id(anchor), card.container, clip, Place::Page)
                            });
                            if browse && bp.focus.current == Some(focus_id(anchor)) {
                                focus_candidates[0] = Some(anchor);
                            }
                            if hit.focused {
                                bp.focus.hide_ring();
                                bp.bg_want = Some(id);
                            }
                            if card.container.intersects(clip) {
                                p.rect_filled(card.art_rect, CornerRadius::ZERO, ssv::STEAM_BG_DEEP);
                                if !w::paint_cover(ui, card.art_rect, &model::art::header(id), CornerRadius::ZERO) {
                                    paint::skeleton(ui, &f.t, card.art_rect, CornerRadius::ZERO);
                                }
                                ssv::paint_search_landscape_card(
                                    &p,
                                    card,
                                    title,
                                    Some(if is_tool { icons::GEAR } else { icons::BOOKS }),
                                    if is_tool { t!("Tools") } else { t!("In library") },
                                    hit.focused,
                                    s,
                                );
                            }
                            if activate && hit.activated && self.allowed(bp, f, identity, epoch) {
                                self.visit.remember_focus(anchor);
                                bp.open(Page::Game(id), f.now);
                                self.save(ui);
                                return grid.bottom - top + 24.0 * s;
                            }
                        }
                        UnifiedCard::Friend(fr) => {
                            let fid = friend_focus_id(fr.steam_id);
                            let hit = shelf_hit(browse, || {
                                bp.focus.item(ui, fid, card.container, clip, Place::Page)
                            });
                            if hit.focused {
                                bp.focus.hide_ring();
                            }
                            if card.container.intersects(clip) {
                                p.rect_filled(card.art_rect, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_6);
                                let av_side = (card.art_rect.height() - 10.0 * s).max(24.0);
                                let av_rect = Rect::from_min_size(
                                    pos2(
                                        card.art_rect.left() + 8.0 * s,
                                        card.art_rect.center().y - av_side * 0.5,
                                    ),
                                    vec2(av_side, av_side),
                                );
                                p.rect_filled(av_rect, CornerRadius::ZERO, ssv::STEAM_BG_DEEP);
                                if !fr.avatar_url.is_empty() {
                                    let _ = w::paint_cover(ui, av_rect, &fr.avatar_url, CornerRadius::ZERO);
                                }
                                // Status accent strip along the left edge of the friend card art.
                                p.rect_filled(
                                    Rect::from_min_size(
                                        card.art_rect.min,
                                        vec2((3.0 * s).max(2.0), card.art_rect.height()),
                                    ),
                                    CornerRadius::ZERO,
                                    fr.accent,
                                );
                                let tx = av_rect.right() + 8.0 * s;
                                let tw = (card.art_rect.right() - 6.0 * s - tx).max(1.0);
                                paint::line(
                                    &p,
                                    pos2(tx, card.art_rect.center().y),
                                    Align2::LEFT_CENTER,
                                    &fr.name,
                                    w::font_semibold(12.5 * s),
                                    fr.accent,
                                    tw,
                                );
                                ssv::paint_search_landscape_card(
                                    &p,
                                    card,
                                    &fr.name,
                                    Some(icons::USER),
                                    &fr.status,
                                    hit.focused,
                                    s,
                                );
                            }
                            if activate && hit.activated {
                                bp.open(Page::Friend(fr.steam_id), f.now);
                                self.save(ui);
                                return grid.bottom - top + 24.0 * s;
                            }
                            if activate && hit.focused && f.y {
                                bp.open(Page::Chat(ChatTarget::Friend(fr.steam_id)), f.now);
                                self.save(ui);
                                return grid.bottom - top + 24.0 * s;
                            }
                        }
                        UnifiedCard::Store(store_item) => {
                            let identity = self.visit.key(Source::Store, store_item.app_id);
                            let anchor = FocusAnchor::Row(identity);
                            let mut hit = shelf_hit(browse, || {
                                bp.focus.item(ui, focus_id(anchor), card.container, clip, Place::Page)
                            });
                            if browse && bp.focus.current == Some(focus_id(anchor)) {
                                focus_candidates[1] = Some(anchor);
                            }
                            if hit.focused {
                                bp.focus.hide_ring();
                                bp.bg_want = Some(store_item.app_id);
                            }
                            if card.container.intersects(clip) {
                                let owned = f
                                    .app
                                    .state
                                    .apps
                                    .as_ref()
                                    .is_some_and(|a| a.contains_key(&store_item.app_id));
                                let price = store_tile_price(owned, &store_item.price);
                                p.rect_filled(card.art_rect, CornerRadius::ZERO, ssv::STEAM_BG_DEEP);
                                if !w::paint_cover(ui, card.art_rect, store_item.header.as_str(), CornerRadius::ZERO) {
                                    paint::skeleton(ui, &f.t, card.art_rect, CornerRadius::ZERO);
                                }
                                if let Some(discount) = store_tile_discount(owned, &store_item.price) {
                                    let badge = Rect::from_min_size(
                                        card.art_rect.right_bottom() - vec2(52.0 * s, 22.0 * s),
                                        vec2(48.0 * s, 18.0 * s),
                                    );
                                    p.rect_filled(
                                        badge,
                                        paint::radius(2.0 * s),
                                        steam_skin_store_extra::STEAM_STORE_PALETTE.discount_bg,
                                    );
                                    p.text(
                                        badge.center(),
                                        Align2::CENTER_CENTER,
                                        discount,
                                        w::font_bold(11.0 * s),
                                        steam_skin_store_extra::DISCOUNT_BADGE_TEXT,
                                    );
                                }
                                ssv::paint_search_landscape_card(
                                    &p,
                                    card,
                                    &store_item.name,
                                    owned.then_some(icons::BOOKS).or(Some(icons::STORE)),
                                    if owned { t!("In library") } else { price.as_str() },
                                    hit.focused,
                                    s,
                                );
                            }
                            hit.activated &= activate && self.allowed(bp, f, identity, epoch);
                            if hit.activated {
                                self.visit.remember_focus(anchor);
                                bp.open(Page::StoreApp(store_item.app_id), f.now);
                                self.save(ui);
                                return grid.bottom - top + 24.0 * s;
                            }
                        }
                    }
                }
                y = grid.bottom + 24.0 * s;
            } else {
                // Empty / status notices for the active tab when zero unified cards exist.
                match self.ext.tab {
                    SearchTab::Friends => {
                        notice(ui, left, s, &mut y, t!("No friends to show"), false);
                    }
                    SearchTab::Library => match lib_rows {
                        Projection::Ready(_) | Projection::Partial(_, _) | Projection::Empty => {
                            notice(ui, left, s, &mut y, t!("No matching games"), false);
                        }
                        status => status_notice(ui, left, s, &mut y, status, false),
                    },
                    SearchTab::Tools => match lib_rows {
                        Projection::Ready(_) | Projection::Partial(_, _) | Projection::Empty => {
                            notice(ui, left, s, &mut y, t!("No results"), false);
                        }
                        status => status_notice(ui, left, s, &mut y, status, false),
                    },
                    SearchTab::Store => {
                        if let Some(status) = store_rows.as_ref() {
                            match status {
                                Projection::Error(_) => {
                                    notice(ui, left, s, &mut y, t!("The store didn't load"), true);
                                }
                                other => status_notice_ref(ui, left, s, &mut y, other, true),
                            }
                        }
                    }
                    SearchTab::All => {
                        if matches!(store_rows.as_ref(), Some(Projection::Loading))
                            || matches!(lib_rows, Projection::Loading)
                        {
                            notice(ui, left, s, &mut y, t!("Loading…"), false);
                        } else if matches!(store_rows.as_ref(), Some(Projection::Error(_))) {
                            notice(ui, left, s, &mut y, t!("The store didn't load"), true);
                        } else {
                            notice(ui, left, s, &mut y, t!("No results"), false);
                        }
                    }
                }
            }

            if matches!(self.ext.tab, SearchTab::All | SearchTab::Library | SearchTab::Tools)
                && let Some(status) = lib_partial
            {
                partial_notice(ui, left, s, &mut y, status, false);
            }
            if let Some(store_ref) = store_rows.as_ref() {
                if let Some(status) = store_ref.partial_status() {
                    partial_notice(ui, left, s, &mut y, status, true);
                }
                if matches!(store_ref, Projection::Error(_))
                    && let Some(retry_key) = self.visit.store_retry_key()
                {
                    if !cards.is_empty() {
                        notice(ui, left, s, &mut y, t!("The store didn't load"), true);
                    }
                    let label = t!("Try again");
                    let retry_h = (44.0 * s).max(ssv::MIN_INTERACTIVE_HEIGHT);
                    let retry_w = (paint::text_width(&p, label, w::font_bold(16.0 * s)) + 36.0 * s)
                        .max(140.0 * s)
                        .min(content);
                    let rect = Rect::from_min_size(pos2(left, y), vec2(retry_w, retry_h));
                    let anchor = FocusAnchor::Retry(retry_key);
                    let hit = shelf_hit(browse, || {
                        sp_button(
                            ui,
                            &mut bp.focus,
                            focus_id(anchor),
                            rect,
                            ui.clip_rect(),
                            Some(icons::REFRESH),
                            label,
                            SpButtonKind::Neutral,
                            None,
                            s,
                        )
                    });
                    if !browse {
                        let r = paint::radius(2.0 * s);
                        p.rect_filled(rect, r, SpPalette::GREYNEUTRAL_7);
                        paint::line(
                            &p,
                            rect.center(),
                            Align2::CENTER_CENTER,
                            label,
                            w::font_bold(16.0 * s),
                            SpPalette::HIGH_EMPHASIS,
                            (rect.width() - 16.0 * s).max(1.0),
                        );
                    }
                    if browse && bp.focus.current == Some(focus_id(anchor)) {
                        focus_candidates[1] = Some(anchor);
                    }
                    if activate
                        && hit.activated
                        && bp.page() == Page::Search
                        && !bp.search_osk_open
                        && self.visit.retry_store(
                            retry_key,
                            &owner(bp, f),
                            bp.query.trim(),
                            bp.query_changed.to_bits(),
                            bp.submitted == bp.query.trim(),
                        )
                    {
                        *bp.scroller("global-store-hits") = Default::default();
                        bp.focus.current = Some(tab_focus_id(self.ext.tab));
                        bp.focus.moved = true;
                        ui.ctx().request_repaint();
                    }
                    y = rect.bottom() + 14.0 * s;
                }
            }
        }

        if counts_changed {
            ui.ctx().request_repaint();
        }
        if browse && bp.page() == Page::Search {
            let focused = bp.focus.current;
            let actual = focus_candidates
                .into_iter()
                .flatten()
                .find(|anchor| focused == Some(focus_id(*anchor)));
            let old_still_focused = previous_anchor
                .is_some_and(|anchor| focused == Some(focus_id(anchor)));
            if self.visit.reconcile_focus(actual, old_still_focused).is_some() {
                let _ = bp.focus.take_press();
                let fallback = tab_focus_id(self.ext.tab);
                bp.focus.redirect_direction(fallback);
                bp.preferred = Some(fallback);
                ui.ctx().request_repaint();
            }
        }
        self.save(ui);
        y - top + 20.0 * s
    }

    fn save(&self, ui: &Ui) {
        ui.ctx().data_mut(|d| {
            d.insert_temp(key(), self.visit.clone());
            d.insert_temp(ext_key(), self.ext.clone());
        });
    }

    fn allowed(&self, bp: &BigPicture, f: &Frame, key: projection::RowKey, epoch: u64) -> bool {
        bp.page() == Page::Search
            && !bp.search_osk_open
            && bp.query_changed.to_bits() == epoch
            && self.visit.current(key, &owner(bp, f), bp.query.trim(), epoch)
    }
}

fn notice(ui: &Ui, left: f32, s: f32, y: &mut f32, text: &str, error: bool) {
    ui.painter().text(
        pos2(left, *y),
        Align2::LEFT_TOP,
        text,
        w::font(16.0 * s),
        if error { SpPalette::DANGER } else { SpPalette::GREYNEUTRAL_11 },
    );
    *y += 34.0 * s;
}

fn partial_notice(ui: &Ui, left: f32, s: f32, y: &mut f32, status: PartialStatus, store: bool) {
    let label = match status {
        PartialStatus::Loading if !store => t!("Loading your library…"),
        PartialStatus::Loading => t!("Loading…"),
        PartialStatus::Offline => t!("Offline"),
    };
    notice(ui, left, s, y, label, false);
}

fn status_notice<T>(ui: &Ui, left: f32, s: f32, y: &mut f32, status: Projection<T>, store: bool) {
    status_notice_ref(ui, left, s, y, &status, store);
}

fn status_notice_ref<T>(ui: &Ui, left: f32, s: f32, y: &mut f32, status: &Projection<T>, store: bool) {
    match status {
        Projection::Unavailable => notice(
            ui,
            left,
            s,
            y,
            if store { t!("Store unavailable") } else { t!("Unavailable") },
            false,
        ),
        Projection::Loading => notice(ui, left, s, y, t!("Loading…"), false),
        Projection::Error(_) => notice(
            ui,
            left,
            s,
            y,
            if store { t!("The store didn't load") } else { t!("Could not load library") },
            true,
        ),
        Projection::Empty => notice(
            ui,
            left,
            s,
            y,
            if store { t!("No games found") } else { t!("No matching games") },
            false,
        ),
        Projection::Ready(_) | Projection::Partial(_, _) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn re3_search_tabs_match_official_5_tab_order_and_shoulder_wrap() {
        assert_eq!(
            SearchTab::ALL,
            [
                SearchTab::All,
                SearchTab::Library,
                SearchTab::Friends,
                SearchTab::Store,
                SearchTab::Tools,
            ]
        );
        assert_eq!(SearchTab::All.shoulder(false, true), Some(SearchTab::Library));
        assert_eq!(SearchTab::Library.shoulder(false, true), Some(SearchTab::Friends));
        assert_eq!(SearchTab::Friends.shoulder(false, true), Some(SearchTab::Store));
        assert_eq!(SearchTab::Store.shoulder(false, true), Some(SearchTab::Tools));
        assert_eq!(SearchTab::Tools.shoulder(false, true), Some(SearchTab::All));
        assert_eq!(SearchTab::All.shoulder(true, false), Some(SearchTab::Tools));
    }

    #[test]
    fn re3_tools_filter_matches_tool_sdk_and_proton_apps() {
        assert!(is_tool_app_parts(Some("tool"), "Steamworks Common Redistributables"));
        assert!(is_tool_app_parts(Some("sdk"), "Source SDK Base 2013"));
        assert!(is_tool_app_parts(None, "Proton Experimental (ARM64)"));
        assert!(is_tool_app_parts(None, "Steam Linux Runtime 3.0 (sniper)"));
        assert!(!is_tool_app_parts(Some("game"), "Portal 2"));
        assert!(!is_tool_app_parts(Some("music"), "Half-Life 2 Soundtrack"));
        assert!(!is_tool_app_parts(None, "Hades"));
    }

    #[test]
    fn re3_friends_search_matches_real_state_personas() {
        let mut state = client::State::default();
        state.friends.insert(101, model::Relationship::Friend);
        state.friends.insert(102, model::Relationship::Friend);
        state.friends.insert(103, model::Relationship::Blocked);
        state.personas.insert(
            101,
            model::Persona {
                steam_id: 101,
                name: "Gordon Freeman".into(),
                state: model::PersonaState::Online,
                game_app_id: Some(220),
                game_name: Some("Half-Life 2".into()),
                ..Default::default()
            },
        );
        state.personas.insert(
            102,
            model::Persona {
                steam_id: 102,
                name: "Alyx Vance".into(),
                state: model::PersonaState::Offline,
                ..Default::default()
            },
        );
        state.personas.insert(
            103,
            model::Persona {
                steam_id: 103,
                name: "Gordon Blocked".into(),
                state: model::PersonaState::Online,
                ..Default::default()
            },
        );

        let hits = search_friends(&state, "gordon");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].steam_id, 101);
        assert_eq!(hits[0].accent, ssv::STEAM_FRIEND_IN_GAME);

        let by_game = search_friends(&state, "half-life");
        assert_eq!(by_game.len(), 1);
        assert_eq!(by_game[0].steam_id, 101);

        assert!(search_friends(&state, "   ").is_empty());
    }
}

#[cfg(test)]
mod search_idle_count_tests {
    use super::*;

    #[test]
    fn idle_library_and_tools_use_owned_visible_loaded_rows() {
        let mut state = client::State::default();
        state.steam_id = 7;
        let local = local::LocalState::default();
        let proof = LibraryVisibility::new(7, 1, [22].into_iter().collect());
        assert_eq!(count_idle_library(&state, &local, &proof), None);

        state.apps = Some(
            [(11, "game"), (22, "tool"), (33, "dlc"), (44, "tool")]
                .into_iter()
                .map(|(app_id, kind)| {
                    let mut app = model::OwnedApp::default();
                    app.app_id = app_id;
                    app.kind = kind.into();
                    (app_id, app)
                })
                .collect(),
        );
        assert_eq!(
            count_idle_library(&state, &local, &proof),
            Some(IdleLibraryCounts { games: 1, tools: 1 }),
        );
        state.steam_id = 8;
        assert_eq!(count_idle_library(&state, &local, &proof), None);
        state.apps = Some(Default::default());
        assert_eq!(
            count_idle_library(&state, &local, &LibraryVisibility::new(8, 2, Default::default())),
            Some(IdleLibraryCounts::default()),
        );
    }

    #[test]
    fn idle_friends_count_only_loaded_accepted_current_account_relationships() {
        let mut state = client::State::default();
        state.apply(&client::Event::Link(client::Link::Online));
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        assert_eq!(count_idle_friends(&state), None);
        state.apply(&client::Event::Friends(vec![
            (11, model::Relationship::Friend),
            (22, model::Relationship::Blocked),
        ]));
        assert_eq!(count_idle_friends(&state), Some(1));
        state.apply(&client::Event::LoggedIn { steam_id: 8, account: "fixture2".into() });
        assert_eq!(count_idle_friends(&state), None);
    }

    #[test]
    fn idle_search_pills_do_not_reuse_filtered_counts_or_invent_store_counts() {
        let idle = || SearchCounts { library: Some(5), friends: Some(2), store: None, tools: Some(1) };
        let filtered = || SearchCounts { library: Some(1), friends: None, store: Some(2), tools: Some(0) };
        assert_eq!(search_pill_counts(true, idle, || panic!("stale filtered results")),
            [Some(8), Some(5), Some(2), None, Some(1)]);
        assert_eq!(search_pill_counts(false, || panic!("idle scan during typing"), filtered),
            [Some(3), Some(1), None, Some(2), Some(0)]);
        assert_eq!(search_pill_counts(true, SearchCounts::default, filtered), [None; 5]);
    }
}
